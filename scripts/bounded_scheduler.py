#!/usr/bin/env python3

from __future__ import annotations

from contextlib import ExitStack, contextmanager
from dataclasses import dataclass, field
import errno
import math
import os
from pathlib import Path
import re
import select
import selectors
import signal
import subprocess
import sys
import tempfile
import time
from typing import BinaryIO, Callable, Iterator, Mapping, Sequence

import host_storage
from process_scope import CommandCancelled, cancellation_boundary, current_cancellation, pin_process


# A catalog-wide app check schedules one task for each of the catalog's 48
# bounded applications. Keep room for that graph without making the generic
# scheduler's process population unbounded.
MAX_TASKS = 128
MAX_PARALLEL_TASKS = 8
MAX_RESOURCE_GROUPS = 8
TERMINATE_GRACE_SECONDS = 0.75
KILL_GRACE_SECONDS = 0.75
POLL_SECONDS = 0.05
PROGRESS_SECONDS = 60.0
PROGRESS_TAIL_BYTES = 2048
PROGRESS_TAIL_LINES = 8
TASK_NAME = re.compile(r"[A-Za-z0-9][A-Za-z0-9 ._:/+-]{0,159}\Z")

# Reserved exit status meaning the host (not the candidate) cannot run checks, causing the scheduler
# to abort remaining tasks instead of repeating the failure.
HOST_UNAVAILABLE_STATUS = host_storage.HOST_UNAVAILABLE_STATUS

# Threshold intentionally far below passing-gate needs to recognize an exhausted filesystem rather
# than a tight one, since ENOSPC surfaces only as an ordinary task failure.
MINIMUM_FREE_BYTES = host_storage.MINIMUM_FREE_BYTES
exhausted_filesystem = host_storage.exhausted_filesystem


class SchedulerError(RuntimeError):
    """The requested schedule is invalid or could not be started."""


SchedulerInterrupted = CommandCancelled


class ScheduledTaskFailed(SchedulerError):
    """Raised when tasks fail: failures and not_run stay in declaration order, outcome is the first
    failure, abandoned names any early-stop reason, and host_unavailable is set only when the
    machine is unusable.
    """

    def __init__(
        self,
        failures: Sequence[TaskOutcome],
        *,
        host_unavailable: str | None = None,
        not_run: Sequence[TaskOutcome] = (),
        abandoned: str | None = None,
    ) -> None:
        if not failures:
            raise SchedulerError("a scheduled failure must name a failed task")
        summary = ", ".join(
            f"{outcome.name!r} with status {outcome.returncode}" for outcome in failures
        )
        subject = "task" if len(failures) == 1 else "tasks"
        super().__init__(f"{len(failures)} scheduled {subject} failed: {summary}")
        self.failures = tuple(failures)
        self.outcome = self.failures[0]
        self.host_unavailable = host_unavailable
        self.abandoned = abandoned if abandoned is not None else host_unavailable
        self.not_run = tuple(not_run)


@dataclass(frozen=True)
class ScheduledTask:

    name: str
    command: tuple[str, ...]
    environment: Mapping[str, str] | None = None
    pass_fds: tuple[int, ...] = ()
    prerequisites: tuple[str, ...] = ()
    resource_group: str = "tasks"


@dataclass(frozen=True)
class TaskOutcome:
    """Outcome of one task: returncode is 0 on pass, nonzero on failure, cancelled if terminated, or
    None with not_run set so never-ran cannot be mistaken for passed.
    """

    name: str
    returncode: int | None
    cancelled: bool
    not_run: str | None = None

    @property
    def passed(self) -> bool:
        return self.returncode == 0 and not self.cancelled and self.not_run is None


@dataclass
class _RunningTask:
    index: int
    task: ScheduledTask
    process: subprocess.Popen[bytes] | None
    log: BinaryIO
    started_at: float = field(default_factory=time.monotonic)


def _normalized_status(returncode: int) -> int:
    return 128 + -returncode if returncode < 0 else returncode


def _note_host_finding(progress, kind: str) -> None:
    """Emit host_unavailable only for the three host findings (reserved status, scheduler capacity
    check, or kernel launch refusal), never for candidate aborts or with host identity/details.
    """

    if progress is not None:
        progress.emit("host_unavailable", reason=kind)


def _validate_tasks(
    tasks: Sequence[ScheduledTask],
    max_parallel: int,
    resource_limits: Mapping[str, int] | None,
) -> None:
    if not tasks:
        raise SchedulerError("the bounded schedule contains no tasks")
    if len(tasks) > MAX_TASKS:
        raise SchedulerError(f"the bounded schedule contains more than {MAX_TASKS} tasks")
    if not 1 <= max_parallel <= MAX_PARALLEL_TASKS:
        raise SchedulerError(
            f"parallelism must be between 1 and {MAX_PARALLEL_TASKS}, not {max_parallel}"
        )
    names: set[str] = set()
    for task in tasks:
        if TASK_NAME.fullmatch(task.name) is None:
            raise SchedulerError(f"scheduled task name {task.name!r} is invalid")
        if task.name in names:
            raise SchedulerError(f"scheduled task name {task.name!r} is repeated")
        names.add(task.name)
        if TASK_NAME.fullmatch(task.resource_group) is None:
            raise SchedulerError(
                f"scheduled task {task.name!r} has an invalid resource group"
            )
        if not task.command or any(not argument for argument in task.command):
            raise SchedulerError(f"scheduled task {task.name!r} has an invalid command")
        if len(set(task.prerequisites)) != len(task.prerequisites):
            raise SchedulerError(
                f"scheduled task {task.name!r} repeats a prerequisite"
            )
        if len(set(task.pass_fds)) != len(task.pass_fds):
            raise SchedulerError(f"scheduled task {task.name!r} repeats a descriptor")
        for descriptor in task.pass_fds:
            if (
                isinstance(descriptor, bool)
                or not isinstance(descriptor, int)
                or descriptor < 3
            ):
                raise SchedulerError(
                    f"scheduled task {task.name!r} has an invalid descriptor"
                )
            try:
                os.fstat(descriptor)
            except OSError as error:
                raise SchedulerError(
                    f"scheduled task {task.name!r} has an unavailable descriptor: {error}"
                ) from error

    prerequisites = {task.name: task.prerequisites for task in tasks}
    for task in tasks:
        for prerequisite in task.prerequisites:
            if prerequisite == task.name:
                raise SchedulerError(
                    f"scheduled task {task.name!r} depends on itself"
                )
            if prerequisite not in names:
                raise SchedulerError(
                    f"scheduled task {task.name!r} has unknown prerequisite "
                    f"{prerequisite!r}"
                )

    visiting: set[str] = set()
    visited: set[str] = set()

    def visit(name: str) -> None:
        if name in visited:
            return
        if name in visiting:
            raise SchedulerError("the bounded schedule contains a prerequisite cycle")
        visiting.add(name)
        for prerequisite in prerequisites[name]:
            visit(prerequisite)
        visiting.remove(name)
        visited.add(name)

    for task in tasks:
        visit(task.name)

    if resource_limits is None:
        return
    if not resource_limits or len(resource_limits) > MAX_RESOURCE_GROUPS:
        raise SchedulerError(
            "the bounded schedule has an invalid number of resource groups"
        )
    used_groups = {task.resource_group for task in tasks}
    if set(resource_limits) != used_groups:
        raise SchedulerError(
            "the bounded schedule's resource limits must name every used group exactly"
        )
    for group, limit in resource_limits.items():
        if TASK_NAME.fullmatch(group) is None:
            raise SchedulerError(f"scheduled resource group {group!r} is invalid")
        if (
            isinstance(limit, bool)
            or not isinstance(limit, int)
            or not 1 <= limit <= max_parallel
        ):
            raise SchedulerError(
                f"scheduled resource group {group!r} limit must be between 1 and "
                f"{max_parallel}"
            )


def _write(output: BinaryIO, payload: bytes) -> None:
    try:
        output.write(payload)
        output.flush()
    except (BrokenPipeError, OSError):
        # A closed activity consumer must not strand the process trees it was
        # observing. Their exit status remains the schedule's result.
        pass


def _signal_group(process: subprocess.Popen[bytes], signum: int) -> None:
    try:
        os.killpg(process.pid, signum)
    except ProcessLookupError:
        pass


def observe_process_exit(process: subprocess.Popen[bytes]) -> int | None:
    """Observe exit without releasing the PID that owns our process group."""
    if process.returncode is not None:
        return process.returncode
    result = os.waitid(os.P_PID, process.pid, os.WEXITED | os.WNOHANG | os.WNOWAIT)
    if result is None:
        return None
    if result.si_code == os.CLD_EXITED:
        return result.si_status
    return -result.si_status


def _live_group_members(process: subprocess.Popen[bytes]) -> list[int] | None:
    """Return live non-leader group members or None if /proc is unreadable; unreadable member states
    count as live because incomplete evidence cannot authorize freeing a lane.
    """
    members = []
    try:
        with os.scandir("/proc") as entries:
            for entry in entries:
                if not entry.name.isdecimal() or int(entry.name) == process.pid:
                    continue
                try:
                    if os.getpgid(int(entry.name)) != process.pid:
                        continue
                    with open(f"/proc/{entry.name}/stat", "rb") as source:
                        fields = source.read(4096).rsplit(b") ", 1)[1].split()
                    if int(fields[2]) == process.pid and fields[0] not in (b"Z", b"X"):
                        members.append(int(entry.name))
                except (FileNotFoundError, ProcessLookupError):
                    continue
                except (OSError, ValueError, IndexError):
                    members.append(int(entry.name))
    except OSError:
        return None
    return members


def process_group_has_live_members(process: subprocess.Popen[bytes]) -> bool:
    """Check if a pinned leader still has live group members; unlike killpg(0) (which counts
    orphaned zombies), this avoids stranding a lane while keeping the leader unreaped to prevent PID
    reuse.
    """
    if observe_process_exit(process) is None:
        return True
    members = _live_group_members(process)
    return members is None or bool(members)


def await_exits(
    processes: Sequence[subprocess.Popen[bytes]],
    timeout: float | None,
    *,
    wakeup: int | None = None,
) -> None:
    """Wait via pidfd until a leader (or its live group members if exited) exits, wakeup is
    readable, or timeout expires; returns on possible state change, so callers must re-read state.
    """
    handles: list[int] = []
    try:
        for process in processes:
            if observe_process_exit(process) is None:
                # An unreaped child keeps its PID, so this pins the leader.
                handles.append(os.pidfd_open(process.pid))
                continue
            members = _live_group_members(process)
            if members is None:
                # sleep: exempt /proc could not be listed, so no member can be pinned and only time ends this wait
                time.sleep(POLL_SECONDS if timeout is None else min(POLL_SECONDS, max(0.0, timeout)))
                return
            if not members:
                return
            for member in members:
                try:
                    handle = pin_process(member)
                except ProcessLookupError:
                    return
                handles.append(handle)
                try:
                    # The PID may have been reused between the listing and
                    # the pin; a pinned process outside the group is a change.
                    if os.getpgid(member) != process.pid:
                        return
                except ProcessLookupError:
                    return
        if not handles and wakeup is None:
            return
        poller = select.poll()
        for handle in handles:
            poller.register(handle, select.POLLIN)
        if wakeup is not None:
            poller.register(wakeup, select.POLLIN)
        poller.poll(None if timeout is None else max(0.0, timeout) * 1000)
    finally:
        for handle in handles:
            os.close(handle)


def collect_bounded_output(
    process: subprocess.Popen[bytes],
    *,
    timeout_seconds: float,
    max_output_bytes: int,
    check_cancelled: Callable[[], None] | None = None,
) -> tuple[bytes, bytes]:
    """Capture probe output with bounded memory without reaping the leader (caller must kill/reap
    the group even on failure); pipe-inheriting descendants do not extend completion.
    """
    deadline = time.monotonic() + timeout_seconds
    output = {"stdout": bytearray(), "stderr": bytearray()}

    def check() -> None:
        if check_cancelled is not None:
            check_cancelled()
        if time.monotonic() >= deadline:
            raise subprocess.TimeoutExpired(process.args, timeout_seconds)

    with selectors.DefaultSelector() as selector:
        for name, stream in (("stdout", process.stdout), ("stderr", process.stderr)):
            assert stream is not None
            os.set_blocking(stream.fileno(), False)
            selector.register(stream, selectors.EVENT_READ, name)
        while selector.get_map():
            check()
            events = selector.select(min(0.1, max(0.0, deadline - time.monotonic())))
            if not events and observe_process_exit(process) is not None:
                break
            for key, _events in events:
                try:
                    chunk = os.read(key.fileobj.fileno(), 65536)
                except BlockingIOError:
                    continue
                if not chunk:
                    selector.unregister(key.fileobj)
                    continue
                contents = output[key.data]
                if len(contents) + len(chunk) > max_output_bytes:
                    raise SchedulerError("subprocess probe output is oversized")
                contents.extend(chunk)
        while observe_process_exit(process) is None:
            check()
            remaining = deadline - time.monotonic()
            if check_cancelled is not None:
                # A cancellation arrives without an event, so the exit ends
                # this wait or `check` reads it again after a moment.
                remaining = min(POLL_SECONDS, remaining)
            await_exits((process,), None if math.isinf(remaining) else max(0.0, remaining))
    return bytes(output["stdout"]), bytes(output["stderr"])


def kill_and_reap_process_group(process: subprocess.Popen[bytes]) -> None:
    """Retain the leader PID until all live group members have retired."""
    _signal_group(process, signal.SIGKILL)
    for stream in (process.stdout, process.stderr):
        if stream is not None:
            stream.close()
    next_report = time.monotonic() + PROGRESS_SECONDS
    while process_group_has_live_members(process):
        if time.monotonic() >= next_report:
            print("[probe] Waiting for killed processes to leave kernel waits before releasing their resources.", file=sys.stderr, flush=True)
            next_report = time.monotonic() + PROGRESS_SECONDS
        await_exits((process,), max(0.0, next_report - time.monotonic()))
    process.wait()


#: What this process runs an executable a third party built behind, once it
#: said so (`confined_payloads`). Nothing by default: SeedDesk's own gates probe
#: the payloads of the code they gate.
_PAYLOAD_LAUNCHER: tuple[str, ...] = ()


@contextmanager
def confined_payloads(launcher: Sequence[str]) -> Iterator[None]:

    global _PAYLOAD_LAUNCHER
    before, _PAYLOAD_LAUNCHER = _PAYLOAD_LAUNCHER, tuple(launcher)
    try:
        yield
    finally:
        _PAYLOAD_LAUNCHER = before


def confined(command: Sequence[str]) -> tuple[str, ...]:

    return (*_PAYLOAD_LAUNCHER, *command)


def run_bounded_probe(
    command: Sequence[str],
    *,
    cwd: Path,
    env: Mapping[str, str],
    timeout_seconds: float,
    max_output_bytes: int,
) -> subprocess.CompletedProcess[bytes]:
    process = subprocess.Popen(
        command, cwd=cwd, env=env, stdin=subprocess.DEVNULL,
        stdout=subprocess.PIPE, stderr=subprocess.PIPE, start_new_session=True,
    )
    try:
        stdout, stderr = collect_bounded_output(
            process, timeout_seconds=timeout_seconds, max_output_bytes=max_output_bytes,
        )
    finally:
        kill_and_reap_process_group(process)
    return subprocess.CompletedProcess(command, process.returncode, stdout, stderr)


def _wait_until(
    running: Sequence[_RunningTask], deadline: float
) -> list[_RunningTask]:
    remaining = list(running)
    while remaining and time.monotonic() < deadline:
        remaining = [
            entry
            for entry in remaining
            if entry.process is not None
            and process_group_has_live_members(entry.process)
        ]
        if remaining:
            await_exits(
                [entry.process for entry in remaining if entry.process is not None],
                max(0.0, deadline - time.monotonic()),
            )
    return remaining


def _stop_and_reap(
    running: Sequence[_RunningTask],
    terminate_grace_seconds: float,
    kill_grace_seconds: float,
) -> None:

    ordered = sorted(running, key=lambda entry: entry.index)
    for entry in ordered:
        assert entry.process is not None
        _signal_group(entry.process, signal.SIGTERM)
    remaining = _wait_until(
        ordered, time.monotonic() + terminate_grace_seconds
    )
    for entry in remaining:
        assert entry.process is not None
        _signal_group(entry.process, signal.SIGKILL)
    remaining = _wait_until(remaining, time.monotonic() + kill_grace_seconds)
    next_report = 0.0
    while remaining:
        # A killed task in a kernel wait may take longer to retire. Keep its
        # leader identity and resource ownership pinned until it does; timing
        # out cleanup would let another attempt mutate files still in use.
        if time.monotonic() >= next_report:
            print("[scheduler] Waiting for killed task processes to leave kernel waits before releasing their resources.", file=sys.stderr, flush=True)
            next_report = time.monotonic() + PROGRESS_SECONDS
        for entry in remaining:
            assert entry.process is not None
            _signal_group(entry.process, signal.SIGKILL)
        remaining = _wait_until(remaining, time.monotonic() + 1.0)
    for entry in ordered:
        assert entry.process is not None
        try:
            entry.process.wait(timeout=0)
        except subprocess.TimeoutExpired:
            # SIGKILL cannot be handled. A short blocking wait here is the
            # reaping boundary and cannot leave a live descendant behind.
            entry.process.wait()


def _replay_logs(
    records: Sequence[_RunningTask],
    outcomes: Mapping[int, TaskOutcome],
    output: BinaryIO,
) -> None:
    for entry in sorted(records, key=lambda record: record.index):
        outcome = outcomes[entry.index]
        if outcome.cancelled:
            standing = "cancelled and reaped"
        elif outcome.returncode == 0:
            standing = "passed"
        else:
            standing = f"failed with status {outcome.returncode}"
        _write(output, f"[{entry.task.name}] {standing}\n".encode("utf-8"))
        entry.log.flush()
        entry.log.seek(0)
        prefix = f"[{entry.task.name}] ".encode("utf-8")
        while line := entry.log.readline(65536):
            _write(output, prefix + line)
            if not line.endswith((b"\n", b"\r")):
                _write(output, b"\n")


def _report_unstarted(
    tasks: Sequence[ScheduledTask],
    outcomes: Mapping[int, TaskOutcome],
    output: BinaryIO,
) -> None:

    for index, task in enumerate(tasks):
        outcome = outcomes.get(index)
        if outcome is None or outcome.not_run is None:
            continue
        _write(output, f"[{task.name}] not run: {outcome.not_run}\n".encode("utf-8"))


def _report_progress(
    running: Sequence[_RunningTask], output: BinaryIO, now: float
) -> None:
    """Expose bounded live evidence without disturbing the final ordered logs."""

    for entry in sorted(running, key=lambda record: record.index):
        assert entry.process is not None
        status = observe_process_exit(entry.process)
        state = (
            "running"
            if status is None
            else f"command exited with status {_normalized_status(status)}; checking its process group"
        )
        prefix = f"[scheduler] {entry.task.name}: ".encode("utf-8")
        _write(
            output,
            prefix + f"{state}, {now - entry.started_at:.0f} seconds elapsed\n".encode("utf-8"),
        )
        try:
            size = os.fstat(entry.log.fileno()).st_size
            # Child writes share this open-file description. pread must not
            # move its offset, which would overwrite or omit later log bytes.
            tail = os.pread(
                entry.log.fileno(), PROGRESS_TAIL_BYTES, max(0, size - PROGRESS_TAIL_BYTES)
            )
        except OSError as error:
            _write(output, prefix + f"recent output unavailable: {error}\n".encode("utf-8"))
            continue
        for line in tail.splitlines()[-PROGRESS_TAIL_LINES:]:
            _write(output, prefix + b"recent output: " + line + b"\n")


@cancellation_boundary(polling=True)
def run_tasks(
    tasks: Sequence[ScheduledTask],
    *,
    max_parallel: int,
    working_directory: Path,
    heading: str,
    output: BinaryIO | None = None,
    resource_limits: Mapping[str, int] | None = None,
    terminate_grace_seconds: float = TERMINATE_GRACE_SECONDS,
    kill_grace_seconds: float = KILL_GRACE_SECONDS,
    progress_interval_seconds: float = PROGRESS_SECONDS,
    host_unavailable: Callable[[], str | None] | None = None,
) -> tuple[TaskOutcome, ...]:
    """Run tasks with per-task process groups, out-of-pipe declaration-order replay, and
    continue-on-failure (marking dependents not_run) unless a signal or host-unusable finding aborts
    the schedule; any failure raises ScheduledTaskFailed.
    """

    _validate_tasks(tasks, max_parallel, resource_limits)
    progress = None
    if os.environ.get("SEEDDESK_GATE_PROGRESS_DIRECTORY"):
        import job_trace
        progress = job_trace
        progress.plan([task.name for task in tasks], workers=max_parallel,
                      prerequisites={task.name: task.prerequisites for task in tasks},
                      groups={task.name: task.resource_group for task in tasks},
                      limits=dict(resource_limits or {}))
    progress_keys: dict[str, str] = {}
    if terminate_grace_seconds <= 0 or kill_grace_seconds <= 0:
        raise SchedulerError("scheduler cleanup grace periods must be positive")
    if not math.isfinite(progress_interval_seconds) or progress_interval_seconds <= 0:
        raise SchedulerError("scheduler progress interval must be finite and positive")
    if not working_directory.is_absolute():
        raise SchedulerError("the scheduler working directory must be absolute")
    if output is None:
        output = sys.stdout.buffer
    resource_description = ""
    if resource_limits is not None:
        resource_description = "; resource limits: " + ", ".join(
            f"{group}={limit}" for group, limit in resource_limits.items()
        )
    _write(
        output,
        (
            f"{heading}: {len(tasks)} tasks, at most "
            f"{min(max_parallel, len(tasks))} running at once"
            f"{resource_description}.\n"
        ).encode("utf-8"),
    )

    received_signal = current_cancellation().received_signals

    temporary_directory = Path(tempfile.gettempdir())
    if host_unavailable is None:

        def host_unavailable() -> str | None:
            return exhausted_filesystem((working_directory, temporary_directory))

    records: list[_RunningTask] = []
    active: dict[int, _RunningTask] = {}
    outcomes: dict[int, TaskOutcome] = {}
    pending = set(range(len(tasks)))
    completed_names: set[str] = set()
    # Every task that can no longer hand a dependent working inputs, whether it
    # failed or was itself never started.
    unavailable_names: set[str] = set()
    failures: list[tuple[int, TaskOutcome]] = []
    abandoned: str | None = None
    host_reason: str | None = None
    # A signal only records itself while the schedule runs; this pipe is what
    # wakes a wait for the tasks when one arrives.
    wakeup, alarm = os.pipe()
    os.set_blocking(alarm, False)

    def wake(_number: int) -> None:
        try:
            os.write(alarm, b"\0")
        except BlockingIOError:
            pass  # A byte is already waiting.

    subscription = ExitStack()
    subscription.callback(os.close, wakeup)
    subscription.callback(os.close, alarm)
    subscription.enter_context(current_cancellation().subscribe(wake))
    next_progress_at = time.monotonic() + progress_interval_seconds

    def wait_for_change() -> None:
        await_exits(
            [entry.process for entry in active.values() if entry.process is not None],
            max(0.0, next_progress_at - time.monotonic()),
            wakeup=wakeup,
        )

    try:
        while pending or active:
            now = time.monotonic()
            if now >= next_progress_at:
                _report_progress(tuple(active.values()), output, now)
                next_progress_at = now + progress_interval_seconds
            # Transitively retire tasks downstream of failures before admission so chained
            # prerequisites resolve in one poll without holding slots open.
            while not abandoned:
                blocked = [
                    (index, prerequisite)
                    for index in sorted(pending)
                    for prerequisite in tasks[index].prerequisites
                    if prerequisite in unavailable_names
                ]
                if not blocked:
                    break
                for index, prerequisite in blocked:
                    if index not in pending:
                        continue
                    pending.discard(index)
                    unavailable_names.add(tasks[index].name)
                    outcomes[index] = TaskOutcome(
                        tasks[index].name,
                        None,
                        False,
                        f"its prerequisite {prerequisite!r} did not pass",
                    )
            active_resources: dict[str, int] = {}
            for entry in active.values():
                group = entry.task.resource_group
                active_resources[group] = active_resources.get(group, 0) + 1
            launched = False
            for index in sorted(pending):
                if (
                    received_signal
                    or abandoned is not None
                    or len(active) >= max_parallel
                ):
                    break
                task = tasks[index]
                if not set(task.prerequisites).issubset(completed_names):
                    continue
                if (
                    resource_limits is not None
                    and active_resources.get(task.resource_group, 0)
                    >= resource_limits[task.resource_group]
                ):
                    continue
                log = tempfile.TemporaryFile(prefix="seeddesk-scheduled-task-")
                environment = None if task.environment is None else dict(task.environment)
                if progress is not None:
                    progress_keys[task.name] = progress.start(task.name)
                    environment = dict(os.environ) if environment is None else environment
                    environment[progress.DIRECTORY_ENV] = os.environ[progress.DIRECTORY_ENV]
                    environment[progress.PARENT_ENV] = progress_keys[task.name]
                try:
                    process = subprocess.Popen(
                        task.command,
                        cwd=working_directory,
                        env=environment,
                        stdin=subprocess.DEVNULL,
                        stdout=log,
                        stderr=subprocess.STDOUT,
                        pass_fds=task.pass_fds,
                        start_new_session=True,
                    )
                except OSError as error:
                    log.write(f"could not start task: {error}\n".encode("utf-8"))
                    record = _RunningTask(
                        index=index,
                        task=task,
                        process=None,
                        log=log,
                    )
                    records.append(record)
                    outcome = TaskOutcome(task.name, 127, False)
                    outcomes[index] = outcome
                    failures.append((index, outcome))
                    unavailable_names.add(task.name)
                    pending.remove(index)
                    if progress is not None:
                        progress.finish(progress_keys[task.name], False)
                    # A host with no process or memory capacity left refuses
                    # every later launch for the same reason. Anything else,
                    # an unusable command included, belongs to this task.
                    if error.errno in (errno.EAGAIN, errno.ENOMEM):
                        host_reason = (
                            f"this host could not start {task.name}: {error}"
                        )
                        abandoned = host_reason
                        _note_host_finding(progress, "launch-refused")
                    break
                record = _RunningTask(index, task, process, log)
                records.append(record)
                active[index] = record
                pending.remove(index)
                active_resources[task.resource_group] = (
                    active_resources.get(task.resource_group, 0) + 1
                )
                _write(output, f"[scheduler] started {task.name}\n".encode("utf-8"))
                launched = True

            if received_signal or abandoned is not None:
                break
            completed = [
                index
                for index, entry in sorted(active.items())
                if entry.process is not None and observe_process_exit(entry.process) is not None
            ]
            if not completed:
                wait_for_change()
                continue
            concluded = False
            for index in completed:
                entry = active[index]
                assert entry.process is not None
                observed = observe_process_exit(entry.process)
                assert observed is not None
                returncode = _normalized_status(observed)
                disk_reason = host_storage.failed_log_reason(entry.log) if returncode else None
                if returncode and disk_reason is None:
                    disk_reason = exhausted_filesystem((working_directory, temporary_directory))
                if disk_reason:
                    returncode = HOST_UNAVAILABLE_STATUS
                    _write(output, (f"{host_storage.HOST_UNUSABLE_PREFIX}{entry.task.name}: {disk_reason}\n").encode())
                if returncode == 0 and process_group_has_live_members(entry.process):
                    # A wrapper may exit a moment before its last descendant.
                    # A successful task owns the whole process group, not only
                    # its leader, so do not free this slot prematurely.
                    continue
                concluded = True
                outcome = TaskOutcome(entry.task.name, returncode, False)
                if progress is not None:
                    progress.finish(progress_keys[entry.task.name], returncode == 0)
                outcomes[index] = outcome
                _write(
                    output,
                    f"[scheduler] finished {entry.task.name}: status {returncode}\n".encode("utf-8"),
                )
                if returncode == 0:
                    active.pop(index)
                    entry.process.wait()
                    completed_names.add(entry.task.name)
                    continue
                # Its siblings keep running, so this failure's own process
                # tree must retire here rather than at the end of the whole
                # schedule: nothing it left behind may compete with them.
                _stop_and_reap(
                    (entry,), terminate_grace_seconds, kill_grace_seconds
                )
                active.pop(index)
                failures.append((index, outcome))
                unavailable_names.add(entry.task.name)
                if abandoned is not None:
                    continue
                if returncode == HOST_UNAVAILABLE_STATUS:
                    host_reason = (
                        f"{entry.task.name}: {disk_reason}" if disk_reason else
                        f"{entry.task.name} reported that this host cannot run "
                        "its check at all"
                    )
                    abandoned = host_reason
                    _note_host_finding(progress, "reported-by-task")
                else:
                    host_reason = host_unavailable()
                    abandoned = host_reason
                    if host_reason is not None:
                        _note_host_finding(progress, "detected-by-scheduler")
                if abandoned is not None:
                    # Every task that already finished this poll still records
                    # its own real outcome; only work still running is stopped.
                    _write(
                        output,
                        (
                            "[scheduler] not running the rest of this schedule: "
                            f"{abandoned}\n"
                        ).encode("utf-8"),
                    )
            if not concluded:
                # Every task that exited still has live descendants in its
                # group; their exits are what this schedule waits for now.
                wait_for_change()

            if not launched and not completed and pending and not active:
                # Validation rejects cycles and every resource group has positive
                # capacity. Reaching this branch means an internal scheduling
                # invariant changed rather than a task being slow.
                raise SchedulerError(
                    "the bounded schedule has pending tasks but no eligible work"
                )

        if active:
            _stop_and_reap(
                tuple(active.values()),
                terminate_grace_seconds,
                kill_grace_seconds,
            )
            for index, entry in sorted(active.items()):
                assert entry.process is not None
                if index not in outcomes:
                    outcomes[index] = TaskOutcome(
                        entry.task.name,
                        _normalized_status(entry.process.returncode),
                        True,
                    )
            active.clear()

        for index in sorted(pending):
            outcomes[index] = TaskOutcome(
                tasks[index].name,
                None,
                False,
                "the schedule stopped before it could start",
            )
        pending.clear()

        _replay_logs(records, outcomes, output)
        _report_unstarted(tasks, outcomes, output)
        if received_signal:
            raise SchedulerInterrupted(received_signal[0])
        if failures:
            ordered = tuple(outcome for _index, outcome in sorted(failures))
            _write(
                output,
                (
                    f"{len(ordered)} of {len(tasks)} scheduled tasks failed: "
                    + ", ".join(
                        f"{outcome.name} (status {outcome.returncode})"
                        for outcome in ordered
                    )
                    + ".\n"
                ).encode("utf-8"),
            )
            raise ScheduledTaskFailed(
                ordered,
                host_unavailable=host_reason,
                abandoned=abandoned,
                not_run=tuple(
                    outcomes[index]
                    for index in range(len(tasks))
                    if index in outcomes and outcomes[index].not_run is not None
                ),
            )
        return tuple(outcomes[index] for index in range(len(tasks)))
    except BaseException:
        if active:
            _stop_and_reap(
                tuple(active.values()),
                terminate_grace_seconds,
                kill_grace_seconds,
            )
        raise
    finally:
        subscription.close()
        for record in records:
            record.log.close()


__all__ = [
    "HOST_UNAVAILABLE_STATUS",
    "MAX_PARALLEL_TASKS",
    "MINIMUM_FREE_BYTES",
    "ScheduledTask",
    "ScheduledTaskFailed",
    "SchedulerError",
    "SchedulerInterrupted",
    "TaskOutcome",
    "exhausted_filesystem",
    "run_tasks",
]
