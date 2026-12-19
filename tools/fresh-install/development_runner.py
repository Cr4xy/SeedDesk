"""Observe one in-guest development command without an overall time limit.

This manual diagnostic preserves the command's exit status. Silence is a stall
only when its owned processes also stop accumulating CPU and I/O. Samples and
the final process evidence survive a failure; no observation accepts source.
"""

import argparse
from contextlib import suppress
import json
import os
from pathlib import Path
import re
import select
import signal
import stat
import subprocess
import sys
import time

sys.path.insert(0, str(Path.cwd() / "scripts"))
import atomic_file

SERIAL_TAIL_BYTES = 32768
SERIAL_FILES = 3
ARTIFACT_SCAN_LIMIT = 256


def builder_summary(root):
    # Reuse the harness's validated, bounded reader. This reads published
    # debugging records only: no lock acquisition, planning or network.
    vm_path = str(root / "tests/vm")
    if vm_path not in sys.path:
        sys.path.insert(0, vm_path)
    try:
        from vm_acceptance import builder_status
        return builder_status.summarize(cache=root / "tests/vm/cache", limit=3)
    except (ImportError, OSError, ValueError) as error:
        return "Builder status unavailable: " + str(error)[:256]


def serial_tails(root, since_ns):
    directory = root / "tests/vm/artifacts"
    candidates = []
    truncated = False
    try:
        if not stat.S_ISDIR(directory.lstat().st_mode):
            return [], False
        with os.scandir(directory) as entries:
            for index, entry in enumerate(entries):
                if index == ARTIFACT_SCAN_LIMIT:
                    truncated = True
                    break
                if not entry.name.startswith("cache-build-") or not entry.is_dir(follow_symlinks=False):
                    continue
                path = Path(entry.path) / "serial.log"
                try:
                    metadata = path.lstat()
                    if (stat.S_ISREG(metadata.st_mode) and metadata.st_uid == os.geteuid()
                            and metadata.st_mtime_ns >= since_ns):
                        candidates.append((metadata.st_mtime_ns, path))
                except OSError:
                    continue
    except OSError:
        return [], False
    tails = []
    for _, path in sorted(candidates, reverse=True)[:SERIAL_FILES]:
        try:
            descriptor = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC)
            with os.fdopen(descriptor, "rb") as source:
                metadata = os.fstat(source.fileno())
                if not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != os.geteuid():
                    continue
                source.seek(max(0, metadata.st_size - SERIAL_TAIL_BYTES))
                tail = source.read(SERIAL_TAIL_BYTES).decode(errors="replace")
            tails.append({"path": str(path.relative_to(root)), "bytes": metadata.st_size,
                          "truncated": metadata.st_size > SERIAL_TAIL_BYTES, "tail": tail})
        except OSError:
            continue
    return tails, truncated


class NestedDiagnostics:
    """
    Best-effort evidence from nested guest builders; keep changed serial tails separate from child
    output.
    Observer messages must never reach Progress.observe because a heartbeat cannot make a stalled
    job live.
    """

    def __init__(self, root, records, *, reader=builder_summary, since_ns=None):
        self.root, self.records, self.reader = root, records, reader
        self.since_ns = time.time_ns() if since_ns is None else since_ns
        self.previous = {}
        self.notices = set()
        self.status = None

    def publish(self):
        status = self.reader(self.root)
        tails, scan_truncated = serial_tails(self.root, self.since_ns)
        current = {row["path"]: row["tail"] for row in tails}
        changed = [row for row in tails if self.previous.get(row["path"]) != row["tail"]]
        record = {"schema": 1, "unix_ms": time.time_ns() // 1000000,
                  "builder_status": status, "serial_tails": changed,
                  "artifact_scan_truncated": scan_truncated,
                  "serial_coverage": "observed" if tails else "no readable builder serial modified during this command"}
        with (self.records / "nested-vm.jsonl").open("a") as output:  # atomic-write: exempt live append-only diagnostic stream retains partial evidence
            output.write(json.dumps(record) + "\n")
        if status != self.status and status:
            print("Nested VM diagnostic: " + status, flush=True)
        notices = set()
        for row in tails:
            lines = re.sub(r"\x1b\[[0-?]*[ -/]*[@-~]", "", row["tail"]).splitlines()
            cycles = [line for line in lines if "ordering cycle" in line.lower()][-1:]
            exceptions = [line for line in lines if re.search(r"\b\w*(?:Error|Exception):", line)][-4:]
            priority = cycles + exceptions
            failures = [line for line in lines if re.search(r"\b(error|failed|failure|traceback)\b", line, re.I)]
            remaining = 5 - len(priority)
            selected = priority + ([line for line in failures if line not in priority][-remaining:] if remaining else [])
            for line in selected:
                line = "".join(character for character in line if character.isprintable())[:512]
                notice = (row["path"], line)
                notices.add(notice)
                if notice not in self.notices:
                    print("Nested VM serial diagnostic [" + row["path"] + "]: " + line, flush=True)
        if scan_truncated:
            print("Nested VM diagnostic: artifact scan truncated at " + str(ARTIFACT_SCAN_LIMIT) + " entries.", flush=True)
        self.previous, self.notices, self.status = current, notices, status


def process_sample(root_pid, proc=Path("/proc")):
    rows = {}
    for entry in proc.iterdir():
        if not entry.name.isdecimal():
            continue
        try:
            text = (entry / "stat").read_text()
            fields = text[text.rfind(")") + 2:].split()
            io = dict(line.split(":", 1) for line in (entry / "io").read_text().splitlines())
            rows[int(entry.name)] = {
                "pid": int(entry.name), "ppid": int(fields[1]), "state": fields[0],
                "start_ticks": int(fields[19]), "cpu_ticks": int(fields[11]) + int(fields[12]),
                "read_bytes": int(io.get("read_bytes", 0)), "write_bytes": int(io.get("write_bytes", 0)),
                "wchan": (entry / "wchan").read_text().strip(),
            }
        except (OSError, ValueError, IndexError):
            continue
    selected = {root_pid}
    while True:
        added = {pid for pid, row in rows.items() if row["ppid"] in selected} - selected
        if not added:
            break
        selected.update(added)
    return [row for pid, row in sorted(rows.items()) if pid in selected]


class MemoryCeilingObservation:
    """
    Retain only the runner's explicit ceiling-kill line (from ordinary or isolated Rust runner);
    never infer OOM from exit status.
    Buffer only an incomplete line between pipe reads so historical logs and other commands cannot
    enter this fact.
    """
    def __init__(self):
        self.tail = b""
        self.reached = False

    def observe(self, chunk):
        lines = (self.tail + chunk).split(b"\n")
        self.reached |= any(b"reached its memory ceiling of " in line
                            and b"kernel ended" in line for line in lines)
        self.tail = lines[-1][-2048:]


class Progress:
    def __init__(self, now):
        self.last_progress = now
        self.previous = {}

    def observe(self, now, rows, output=False):
        current = {(row["pid"], row["start_ticks"]):
                   (row["cpu_ticks"], row["read_bytes"], row["write_bytes"]) for row in rows}
        progressed = output or any(
            key not in self.previous or any(a > b for a, b in zip(value, self.previous[key]))
            for key, value in current.items())
        if progressed:
            self.last_progress = now
        self.previous = current
        return progressed

    def stalled(self, now, seconds):
        return now - self.last_progress >= seconds


def inherited_descriptors():
    descriptors = []
    for name in os.listdir("/proc/self/fd"):
        fd = int(name)
        if fd > 2:
            try:
                os.fstat(fd)
            except OSError:
                continue
            descriptors.append(fd)
    return tuple(descriptors)


def stop_group(process):
    try:
        os.killpg(process.pid, signal.SIGTERM)
    except ProcessLookupError:
        pass
    try:
        process.wait(timeout=15)
    except subprocess.TimeoutExpired:
        pass
    # Reap descendants too, even when their original parent already exited.
    try:
        os.killpg(process.pid, signal.SIGKILL)
    except ProcessLookupError:
        pass
    process.wait()


def observe(command, records, stall_seconds, *, nested_vm_diagnostics=False,
            startup_diagnostics=False, startup_job=None, max_seconds=None):
    records.mkdir(parents=True, exist_ok=True)
    began = time.monotonic()
    started_unix_ns = time.time_ns()
    progress = Progress(began)
    memory = MemoryCeilingObservation()
    status = None
    reason = None
    last_sample = 0.0
    nested = NestedDiagnostics(Path.cwd(), records) if nested_vm_diagnostics else None

    def interrupted(signum, frame):
        raise KeyboardInterrupt(f"signal {signum}")

    previous = {number: signal.signal(number, interrupted)
                for number in (signal.SIGTERM, signal.SIGINT, signal.SIGHUP)}
    process = None
    startup = None
    startup_log = None
    inherited = inherited_descriptors()
    try:
        with (records / "output.log").open("wb") as log, (records / "progress.jsonl").open("w") as samples:  # atomic-write: exempt live append-only output/progress streams retain partial failure evidence
            process = subprocess.Popen(command, stdout=subprocess.PIPE, stderr=subprocess.STDOUT,
                start_new_session=True, pass_fds=inherited)
            if startup_diagnostics:
                try:
                    # A sibling, never part of process_sample(process.pid):
                    # observer CPU/output must not keep a stalled command live.
                    startup_log = (records / 'startup-observer.log').open('wb')  # atomic-write: exempt live helper failure log retains incomplete manual evidence
                    startup = subprocess.Popen([sys.executable, '-B',
                        str(Path.cwd() / 'tools/fresh-install/development_startup_observer.py'),
                        str(process.pid), str(records),
                        *(['--job', startup_job] if startup_job else [])], stdin=subprocess.DEVNULL,
                        stdout=startup_log, stderr=startup_log,
                        start_new_session=True)
                except (OSError, ValueError, subprocess.SubprocessError) as error:
                    # Diagnostic publication is best effort too: an observer
                    # failure must never replace the original command's result.
                    with suppress(OSError):
                        atomic_file.write_text(records / 'startup-unavailable.json',
                            json.dumps({'unavailable': str(error)[:256]}) + '\n')
            assert process.stdout is not None
            output_open = True
            while output_open or process.poll() is None:
                ready, _, _ = select.select([process.stdout] if output_open else [], [], [], 5)
                chunk = os.read(process.stdout.fileno(), 65536) if ready else b""
                if ready and not chunk:
                    output_open = False
                if chunk:
                    memory.observe(chunk)
                    log.write(chunk)
                    log.flush()
                    sys.stdout.buffer.write(chunk)
                    sys.stdout.flush()
                now = time.monotonic()
                rows = process_sample(process.pid)
                changed = progress.observe(now, rows, bool(chunk))
                if now - last_sample >= 60 or progress.stalled(now, stall_seconds):
                    samples.write(json.dumps({"elapsed_seconds": round(now - began),
                        "silent_seconds": round(now - progress.last_progress),
                        "progress": changed, "processes": rows}) + "\n")
                    samples.flush()
                    last_sample = now
                    if nested is not None:
                        try:
                            nested.publish()
                        except (OSError, ValueError) as error:
                            print("Nested VM diagnostic unavailable: " + str(error)[:256], flush=True)
                if progress.stalled(now, stall_seconds):
                    reason = f"No output or owned-process CPU/I/O progress for {stall_seconds} seconds."
                    atomic_file.write_text(records / "stall.json", json.dumps({"reason": reason, "processes": rows}, indent=2) + "\n")
                    print(reason + " See " + str(records / "stall.json"), file=sys.stderr, flush=True)
                    status = 124
                    break
                if max_seconds is not None and now - began >= max_seconds:
                    reason = f"Reached session checkpoint budget of {max_seconds} seconds."
                    print(reason + " Stopping cleanly so completed proofs survive.", file=sys.stderr, flush=True)
                    status = 75
                    break
            if status is None:
                status = process.wait()
    except KeyboardInterrupt as error:
        status, reason = 130, str(error)
    finally:
        for number, handler in previous.items():
            signal.signal(number, handler)
        if process is not None:
            stop_group(process)
        if startup is not None:
            with suppress(OSError, subprocess.SubprocessError):
                stop_group(startup)
            with suppress(OSError):
                atomic_file.write_text(records / 'startup-observer-result.json',
                    json.dumps({'exit_status': startup.returncode, 'observations_only': True,
                                'native_gate_passed': False}) + '\n')
        if startup_log is not None:
            with suppress(OSError):
                startup_log.close()
        atomic_file.write_text(records / "result.json", json.dumps({"command": command, "exit_status": status,
            "error": reason, "seconds": round(time.monotonic() - began),
            "memory_ceiling_reached": memory.reached,
            "started_unix_ns": started_unix_ns, "finished_unix_ns": time.time_ns(),
            "stall_seconds": stall_seconds, "overall_time_limit": None}, indent=2) + "\n")
    return status if status is not None and status >= 0 else (128 - status if status is not None else 1)


def main():
    parser = argparse.ArgumentParser(description=__doc__, allow_abbrev=False)
    parser.add_argument("--records", type=Path, required=True)
    parser.add_argument("--stall-seconds", type=int, default=1800)
    parser.add_argument("--max-seconds", type=int, default=None)
    parser.add_argument("--nested-vm-diagnostics", action="store_true")
    parser.add_argument("--startup-diagnostics", action="store_true")
    parser.add_argument("--startup-job")
    parser.add_argument("command", nargs=argparse.REMAINDER)
    arguments = parser.parse_args()
    command = arguments.command[1:] if arguments.command[:1] == ["--"] else arguments.command
    if (not command or arguments.stall_seconds < 1
            or (arguments.max_seconds is not None and arguments.max_seconds < 1)
            or (arguments.startup_job and not arguments.startup_diagnostics)):
        parser.error("provide a command and a positive stall observation window")
    return observe(command, arguments.records, arguments.stall_seconds,
                   nested_vm_diagnostics=arguments.nested_vm_diagnostics,
                   startup_diagnostics=arguments.startup_diagnostics,
                   startup_job=arguments.startup_job,
                   max_seconds=arguments.max_seconds)


if __name__ == "__main__":
    raise SystemExit(main())
