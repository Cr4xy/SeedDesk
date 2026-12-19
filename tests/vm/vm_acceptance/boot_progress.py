"""
Reads console length and QEMU/child /proc schedstat outside the guest because clock-only waits
cannot tell host load from a guest stall; blind to <1s D states, waits <10% of the window, and
non-QEMU load.
Window is intentionally unpadded (10x would match the 1,800s bound); wedged console writers hold
resources until 1,800s, and info lapic/registers exit the guest and can hang QEMU's loop (100s
guard).
"""

from __future__ import annotations

from dataclasses import dataclass
import json
import os
from pathlib import Path
import re
from typing import Any, Callable, Iterable, Sequence

import atomic_file

#: Where processes are read; a test points it at a tree of its own.
PROC = Path("/proc")

#: Max silent/idle boot window before calling a stall: quiet boots take ~11s and kernel
#: hung-task/udev-settle timeouts log by 120s; intentionally unpadded.
STALL_WINDOW_SECONDS = 180.0

#: QEMU's threads together waiting for a processor for this share of the window means the host is holding the
#: guest. A guest held by load waits most of the time (its wakeups wait for a processor one after another); a
#: stalled one is woken a few times a second by QEMU's own timers, and those waits add up to a few per cent.
HELD_SHARE = 0.1

WORKING_SHARE = 0.1

#: How often the guest is read: often enough that a thread waiting on the disk is seen in that state, rarely
#: enough that a window holds a few hundred readings.
READING_INTERVAL_SECONDS = 1.0

#: How much earlier than a whole interval a look may still read: the wait looks every 0.2 s, and five looks may
#: add up to a hair under one second, which would otherwise put off the reading to the sixth.
READING_SLACK_SECONDS = 0.01

#: Thread states that mean the host holds the thread: D waits on the disk or memory, T and t are stopped.
#: A runnable thread (R) holds the guest when two readings in a row find it so with no processor time between.
HELD_STATES = frozenset("DTt")
RUNNABLE = "R"

PROGRESS = "progress"
HELD = "held"
WORKING = "working"
YOUNG = "young"
UNREAD = "unread"
STALL = "stall"

KEPT_READINGS = 240

#: The x86-64 system calls a QEMU thread is usually found in, by number (`/proc/<pid>/task/<tid>/syscall`).
SYSTEM_CALLS = {
    0: "read", 1: "write", 7: "poll", 16: "ioctl", 17: "pread64", 18: "pwrite64", 35: "nanosleep",
    202: "futex", 230: "clock_nanosleep", 232: "epoll_wait", 270: "pselect6", 271: "ppoll", 281: "epoll_pwait",
    295: "preadv", 296: "pwritev", 426: "io_uring_enter", 441: "epoll_pwait2",
}

HOST_FACTS = (
    "/sys/module/kvm_amd/parameters/avic",
    "/sys/module/kvm_intel/parameters/enable_apicv",
    "/sys/module/kvm_intel/parameters/enable_ipiv",
    "/sys/module/kvm/parameters/halt_poll_ns",
    "/proc/loadavg",
    "/proc/pressure/cpu",
    "/proc/pressure/io",
    "/proc/pressure/memory",
)


@dataclass(frozen=True)
class ThreadReading:

    tid: int
    state: str
    ran_ns: int
    waited_ns: int


@dataclass(frozen=True)
class Reading:

    at: float
    console_bytes: int
    threads: tuple[ThreadReading, ...]


@dataclass(frozen=True)
class Judgement:

    verdict: str
    seconds: float
    console_bytes: int
    ran_seconds: float
    waited_seconds: float
    held_states: tuple[str, ...]

    def describe(self) -> str:
        spent = (f"QEMU's threads ran {self.ran_seconds:.2f} s and waited {self.waited_seconds:.2f} s "
                 "for a processor")
        if self.verdict == PROGRESS:
            return f"kept writing its console ({self.console_bytes} bytes in {self.seconds:.0f} s; {spent})"
        if self.verdict == HELD:
            states = (f"; QEMU threads were seen {' and '.join(_STATE_WORDS[state] for state in self.held_states)}"
                      if self.held_states else "")
            return f"was held by its host ({spent} in {self.seconds:.0f} s{states})"
        if self.verdict == WORKING:
            return f"kept its processors busy without writing its console ({spent} in {self.seconds:.0f} s)"
        if self.verdict == YOUNG:
            return f"had been watched for {self.seconds:.0f} s, less than a whole window ({spent})"
        if self.verdict == UNREAD:
            return (f"could not be read: a reading in {self.seconds:.0f} s found no QEMU thread, or none with "
                    "processor time")
        return (f"stood silent and asleep for {self.seconds:.0f} s with nothing read on the host holding it "
                f"({spent}; none was seen waiting on the disk, stopped, or runnable without a processor)")


_STATE_WORDS = {"D": "waiting on the disk or memory (D)", "T": "stopped (T)", "t": "stopped by a tracer (t)",
                RUNNABLE: "runnable without a processor between two readings (R)"}


def judge(readings: Sequence[Reading], window: float = STALL_WINDOW_SECONDS) -> Judgement:
    """
    Spans from newest reading >= window before latest (else YOUNG); sums per-step deltas so exited
    threads count, and empty or all-zero-runtime readings yield UNREAD (no kernel accounting).
    Two consecutive R readings with zero ran_ns delta count as held because schedstat only counts
    run delay once the thread runs again.
    """
    if not readings:
        raise ValueError("a judgement needs at least one reading")
    latest = readings[-1]
    start = 0
    for index in range(len(readings) - 1, -1, -1):
        if readings[index].at <= latest.at - window:
            start = index
            break
    else:
        start = -1
    span = readings[max(start, 0):]
    first = span[0]
    seconds = latest.at - first.at
    ran = waited = 0
    starved = False
    previous = {thread.tid: thread for thread in first.threads}
    for reading in span[1:]:
        for thread in reading.threads:
            before = previous.get(thread.tid)
            if before is None or thread.ran_ns < before.ran_ns or thread.waited_ns < before.waited_ns:
                # A thread born inside the span (or a reused number): all it counts happened since.
                ran += thread.ran_ns
                waited += thread.waited_ns
            else:
                ran += thread.ran_ns - before.ran_ns
                waited += thread.waited_ns - before.waited_ns
                starved = starved or (thread.state == before.state == RUNNABLE and thread.ran_ns == before.ran_ns)
        previous = {thread.tid: thread for thread in reading.threads}
    held = tuple(sorted({thread.state for reading in span for thread in reading.threads
                         if thread.state in HELD_STATES} | ({RUNNABLE} if starved else set())))
    grown = latest.console_bytes - first.console_bytes
    ran_seconds, waited_seconds = ran / 1e9, waited / 1e9
    if grown > 0:
        verdict = PROGRESS
    elif held or waited_seconds >= HELD_SHARE * seconds and waited_seconds > 0:
        verdict = HELD
    elif ran_seconds >= WORKING_SHARE * seconds and ran_seconds > 0:
        verdict = WORKING
    elif start < 0:
        verdict = YOUNG
    elif any(not any(thread.ran_ns for thread in reading.threads) for reading in span):
        verdict = UNREAD
    else:
        verdict = STALL
    return Judgement(verdict, seconds, grown, ran_seconds, waited_seconds, held)


def _tasks(pid: int) -> list[tuple[int, Path]]:
    found: list[tuple[int, Path]] = []
    processes, seen = [pid], set()
    while processes:
        process = processes.pop()
        if process in seen:
            continue
        seen.add(process)
        task = PROC / str(process) / "task"
        try:
            names = os.listdir(task)
        except OSError:
            continue
        for name in sorted(names, key=int):
            found.append((int(name), task / name))
            try:
                processes.extend(int(child) for child in (task / name / "children").read_text().split())
            except OSError:
                # Ended meanwhile, or a kernel without the file: its own threads are still read.
                pass
    return found


def _schedstat(text: str) -> tuple[int, int] | None:
    fields = text.split()
    if len(fields) < 2 or not (fields[0].isdigit() and fields[1].isdigit()):
        return None
    return int(fields[0]), int(fields[1])


def read_qemu(pid: int, console: Path, at: float) -> Reading:
    threads = []
    for tid, folder in _tasks(pid):
        try:
            stat = (folder / "stat").read_text()
            times = _schedstat((folder / "schedstat").read_text())
        except (FileNotFoundError, ProcessLookupError):
            continue
        if times is not None and ")" in stat:
            threads.append(ThreadReading(tid, stat[stat.rindex(")") + 2], *times))
    try:
        size = console.stat().st_size
    except FileNotFoundError:
        size = 0
    return Reading(at, size, tuple(sorted(threads, key=lambda thread: thread.tid)))


class BootProgress:
    """Retains only readings needed for the trailing window; looks sooner than
    READING_INTERVAL_SECONDS return the cached judgement without re-reading /proc.
    """

    def __init__(self, pid: int, console: Path, *, window: float = STALL_WINDOW_SECONDS) -> None:
        self.pid = pid
        self.console = console
        self.window = window
        self.readings: list[Reading] = []
        self.judgement: Judgement | None = None

    def observe(self, at: float) -> Judgement:
        if self.judgement is not None and at - self.readings[-1].at < READING_INTERVAL_SECONDS - READING_SLACK_SECONDS:
            return self.judgement
        return self.read(at)

    def read(self, at: float) -> Judgement:
        """Read now, whatever the interval: the last look before a capture."""
        self.readings.append(read_qemu(self.pid, self.console, at))
        oldest = 0
        for index, reading in enumerate(self.readings):
            if reading.at <= at - self.window:
                oldest = index
        del self.readings[:oldest]
        self.judgement = judge(self.readings, self.window)
        return self.judgement


@dataclass(frozen=True)
class BootWatch:
    """QMP accepts one client at a time: pass an existing session (with execute/close) if the
    harness holds one, else capture's connection queues behind it.
    """

    console: Path
    evidence: Path
    qmp: Path | None = None
    session: Any = None


def _read(path: Path) -> str | None:
    try:
        return path.read_text(errors="replace").strip()
    except OSError as error:
        return f"unreadable: {error}"


def thread_details(pid: int) -> list[dict[str, object]]:
    details = []
    for tid, folder in _tasks(pid):
        stat = _read(folder / "stat") or ""
        times = _schedstat(_read(folder / "schedstat") or "")
        call = _read(folder / "syscall")
        number = call.split()[0] if call and not call.startswith("unreadable") else None
        details.append({
            "tid": tid,
            "process": int(folder.parent.parent.name),
            "name": _read(folder / "comm"),
            "state": stat[stat.rindex(")") + 2] if ")" in stat and not stat.startswith("unreadable") else None,
            "ran_seconds": times[0] / 1e9 if times is not None else None,
            "waited_seconds": times[1] / 1e9 if times is not None else None,
            "waits_in": _read(folder / "wchan"),
            "system_call": (SYSTEM_CALLS.get(int(number), number) if number and number.isdigit() else number),
            "system_call_record": call,
        })
    return details or [{"unreadable": f"no thread of process {pid} could be listed"}]


def _monitor_requests(cpus: Iterable[int]) -> list[tuple[str, dict[str, object] | None]]:
    """The requests that make every virtual processor give up its state (`cpu_synchronize_state`), which a
    wedged one may never do: asked last, after everything that cannot hang."""
    return [
        *(("human-monitor-command", {"command-line": "info lapic", "cpu-index": index}) for index in cpus),
        ("human-monitor-command", {"command-line": "info registers -a"}),
    ]


def monitor_state(watch: BootWatch, session_factory: Callable[[Path], Any] | None = None) -> list[dict[str, object]]:
    """Ask QEMU's monitor what it knows; a request it does not answer ends the asking and is itself recorded."""
    if watch.session is None and watch.qmp is None:
        return [{"unavailable": "this guest has no QMP socket"}]
    session, owned = watch.session, False
    if session is None:
        if session_factory is None:
            from vm_transport import QmpSession, TransportMetrics

            def session_factory(path):
                return QmpSession(path, TransportMetrics())
        session, owned = session_factory(watch.qmp), True
    answers: list[dict[str, object]] = []

    def ask(execute: str, arguments: dict[str, object] | None) -> dict[str, object] | None:
        try:
            reply = session.execute(execute, arguments)
        except Exception as error:
            answers.append({"execute": execute, "arguments": arguments, "unanswered": str(error)})
            return None
        answers.append({"execute": execute, "arguments": arguments, "reply": reply})
        return reply

    try:
        for execute in ("query-status", "query-cpus-fast"):
            if ask(execute, None) is None:
                return answers
        if ask("human-monitor-command", {"command-line": "info pic"}) is None:
            return answers
        cpus = [entry.get("cpu-index") for entry in _returned(answers, "query-cpus-fast") or []
                if isinstance(entry, dict) and isinstance(entry.get("cpu-index"), int)]
        for execute, arguments in _monitor_requests(cpus):
            if ask(execute, arguments) is None:
                return answers
        return answers
    finally:
        if owned:
            try:
                session.close()
            except Exception as error:
                answers.append({"close": str(error)})


def _returned(answers: Sequence[dict[str, object]], execute: str, command_line: str | None = None) -> Any:
    for answer in answers:
        arguments = answer.get("arguments") or {}
        if answer.get("execute") == execute and (command_line is None or arguments.get("command-line") == command_line):
            reply = answer.get("reply")
            return reply.get("return") if isinstance(reply, dict) else None
    return None


def console_line(console: Path) -> dict[str, object]:
    """Returns the guest's last console line from the file tail, skipping QEMU's mixed stderr
    messages, terminal control sequences, and CR-overwritten text.
    """
    try:
        with console.open("rb") as stream:
            size = os.fstat(stream.fileno()).st_size
            tail_start = max(0, size - 65536)
            newlines = 0
            while stream.tell() < tail_start:
                newlines += stream.read(min(1 << 20, tail_start - stream.tell())).count(b"\n")
            tail = stream.read().decode("utf-8", errors="replace")
    except OSError as error:
        return {"unreadable": str(error)}
    lines = tail.split("\n")
    for index in range(len(lines) - 1, -1, -1):
        text = re.sub(r"\x1b\[[0-9;?]*[A-Za-z]", "", lines[index]).split("\r")[-1].strip()
        if text and not text.startswith("qemu-system-"):
            return {"bytes": size, "line": newlines + index + 1, "text": text[:240]}
    return {"bytes": size, "line": None, "text": None}


def halted_processors(answers: Sequence[dict[str, object]]) -> dict[int, bool]:
    text = _returned(answers, "human-monitor-command", "info registers -a")
    if not isinstance(text, str):
        return {}
    flags = {}
    for match in re.finditer(r"CPU#(\d+)(.*?)(?=CPU#\d+|\Z)", text, re.S):
        halt = re.search(r"\bHLT=(\d)", match.group(2))
        if halt is not None:
            flags[int(match.group(1))] = halt.group(1) == "1"
    return flags


def _kept(readings: Sequence[Reading]) -> list[list[object]]:
    step = max(1, -(-len(readings) // KEPT_READINGS))
    chosen = list(readings[::step])
    if chosen[-1] is not readings[-1]:
        chosen.append(readings[-1])
    return [[round(reading.at, 3), reading.console_bytes,
             [[thread.tid, thread.state, thread.ran_ns, thread.waited_ns] for thread in reading.threads]]
            for reading in chosen]


def capture(pid: int, watch: BootWatch, progress: BootProgress, judgement: Judgement, *,
            session_factory: Callable[[Path], Any] | None = None) -> tuple[Path | None, dict[str, object]]:
    """Captures hypervisor evidence while QEMU runs; reads /proc threads before QMP monitor requests
    so vCPU synchronization does not stir thread state.
    """
    document: dict[str, object] = {
        "schema": 1,
        "kind": "guest-boot-evidence",
        "qemu_pid": pid,
        "window_seconds": progress.window,
        "judgement": {
            "verdict": judgement.verdict, "seconds": judgement.seconds, "console_bytes": judgement.console_bytes,
            "ran_seconds": judgement.ran_seconds, "waited_seconds": judgement.waited_seconds,
            "held_states": list(judgement.held_states),
        },
        "threads": thread_details(pid),
    }
    document["monitor"] = monitor_state(watch, session_factory)
    document["console"] = console_line(watch.console)
    document["host"] = {"kernel": os.uname().release, **{path: _read(Path(path)) for path in HOST_FACTS
                                                         if Path(path).exists()}}
    document["readings"] = _kept(progress.readings) if progress.readings else []
    destination = watch.evidence / f"boot-evidence-{pid}.json"
    try:
        atomic_file.write_text(destination, json.dumps(document, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    except OSError as error:
        document["unwritten"] = str(error)
        return None, document
    return destination, document


def _processors(document: dict[str, object]) -> str:
    answers = document.get("monitor") or []
    halted = halted_processors(answers)
    if halted:
        if all(halted.values()):
            listed = " and ".join(str(index) for index in sorted(halted))
            return f"virtual processors halted (HLT=1 on CPU {listed})"
        return "virtual processors " + ", ".join(
            f"{index} {'halted' if flag else 'running'}" for index, flag in sorted(halted.items()))
    threads = {entry.get("thread-id"): entry.get("cpu-index")
               for entry in _returned(answers, "query-cpus-fast") or [] if isinstance(entry, dict)}
    seen = [f"{threads[detail['tid']]} {detail.get('state')} in {detail.get('waits_in')}"
            for detail in document.get("threads") or [] if isinstance(detail, dict) and detail.get("tid") in threads]
    if seen:
        return "virtual processor threads " + ", ".join(seen)
    return "virtual processors not read"


def _monitor_words(document: dict[str, object]) -> str:
    answers = document.get("monitor") or []
    for answer in answers:
        if "unanswered" in answer:
            command = (answer.get("arguments") or {}).get("command-line") or answer.get("execute")
            return f"QEMU's monitor did not answer {command}: {answer['unanswered']}"
        if "unavailable" in answer:
            return f"QEMU's monitor was not asked: {answer['unavailable']}"
    status = _returned(answers, "query-status")
    if isinstance(status, dict):
        return f"QEMU status {status.get('status')!r}"
    return "QEMU status unknown"


def _console_words(document: dict[str, object]) -> str:
    console = document.get("console")
    if not isinstance(console, dict) or "unreadable" in console:
        return "with its console unread"
    if console.get("line") is None:
        return "before its console wrote a line"
    return f"at console line {console['line']} ({console['text']!r})"


def _where(evidence: Path | None, document: dict[str, object]) -> str:
    if evidence is not None:
        return f"evidence: {evidence}"
    return f"its evidence could not be written: {document.get('unwritten')}"


def stall_cause(judgement: Judgement, evidence: Path | None, document: dict[str, object]) -> str:
    status = _returned(document.get("monitor") or [], "query-status")
    state = status.get("status") if isinstance(status, dict) else None
    if state not in (None, "running"):
        head = f"QEMU held the guest {state!r} (it was not running)"
    else:
        head = "the guest stalled while booting"
    return (f"{head} {_console_words(document)}: for {judgement.seconds:.0f} s its console did not grow and "
            f"nothing read on the host held it (QEMU's threads ran {judgement.ran_seconds:.2f} s and waited "
            f"{judgement.waited_seconds:.2f} s for a processor; none was seen waiting on the disk, stopped, or "
            "runnable without a processor); "
            f"{_processors(document)}; {_monitor_words(document)}; {_where(evidence, document)}")


def unready_detail(judgement: Judgement, evidence: Path | None, document: dict[str, object]) -> str:
    return (f"in its last {judgement.seconds:.0f} s the guest {judgement.describe()}; {_console_words(document)}; "
            f"{_processors(document)}; {_monitor_words(document)}; {_where(evidence, document)}")
