"""Own, stop and reap descendant trees across process-group boundaries."""
from __future__ import annotations
from contextlib import ExitStack, contextmanager, nullcontext
from contextvars import ContextVar
from dataclasses import dataclass, field
from functools import wraps
import codecs
import ctypes
import errno
import math
import os
from pathlib import Path
import select
import resource
import shutil
import signal
import stat
import subprocess
import sys
import threading
import time
from typing import Callable, Iterator

def pin_process(pid: int) -> int:
    """
    Return close-on-exec pidfd for pid, or raise ProcessLookupError when gone (must route all such
    pidfd_open calls here per scripts/pidfd_pin_check.py).
    On kernels <6.16 (guests' 6.8), EINVAL means a reaped group/session leader with live members or
    a thread TID (6.16+ returns ESRCH/ENOENT); pid <= 0 EINVAL is raised as caller error.
    """
    try:
        return os.pidfd_open(pid)
    except OSError as error:
        if error.errno in (errno.EINVAL, errno.ENOENT) and pid > 0:
            raise ProcessLookupError(errno.ESRCH, f"no process {pid} to pin "
                                     f"(the kernel answered {errno.errorcode[error.errno]})") from error
        raise


def _children(pid: int) -> set[int]:
    children: set[int] = set()
    for task in Path(f"/proc/{pid}/task").glob("*/children"):
        try:
            children.update(map(int, task.read_text().split()))
        except FileNotFoundError:
            pass
    return children


@contextmanager
def subreaper() -> Iterator[None]:
    """Adopt escaped/double-forked descendants so cleanup can actually reap them."""
    libc = ctypes.CDLL(None, use_errno=True)
    previous = ctypes.c_int()
    if libc.prctl(37, ctypes.byref(previous), 0, 0, 0) != 0:
        raise OSError(ctypes.get_errno(), "cannot read child subreaper state")
    try:
        if libc.prctl(36, 1, 0, 0, 0) != 0:
            raise OSError(ctypes.get_errno(), "cannot establish child subreaper")
        yield
    finally:
        if libc.prctl(36, previous.value, 0, 0, 0) != 0:
            raise OSError(ctypes.get_errno(), "cannot restore child subreaper state")


def _kill_tree(pid: int, parent_pid: int | None = None) -> None:
    # Pin identities while draining descendants. A late fork can outlive this
    # snapshot, so inherited resource leases, not traversal order, protect it.
    try:
        descriptor = pin_process(pid)
    except ProcessLookupError:
        # Reaped since listing; any survivors (including group/session members) were adopted by the
        # nearest subreaper above, which reap_descendants/retire_children re-read until drained.
        return
    try:
        # A descendant may have exited and been reaped while its parent was
        # walking the tree. Confirm the relationship after pinning the PID;
        # never turn a stale child-list entry into authority over a new task.
        try:
            stat = Path(f"/proc/{pid}/stat").read_text()
        except (FileNotFoundError, ProcessLookupError):
            return
        expected_parent = os.getpid() if parent_pid is None else parent_pid
        if int(stat.rpartition(")")[2].split()[1]) != expected_parent:
            return
        for child in sorted(_children(pid)):
            _kill_tree(child, pid)
        try:
            signal.pidfd_send_signal(descriptor, signal.SIGKILL)
        except ProcessLookupError:
            pass
        poller = select.poll()
        poller.register(descriptor, select.POLLIN)
        next_report = time.monotonic() + 60
        while not poller.poll(1000):
            if time.monotonic() >= next_report:
                print("Waiting for a stopped child to leave its kernel wait before releasing resources.", file=sys.stderr, flush=True)
                next_report = time.monotonic() + 60
    finally:
        os.close(descriptor)


def reap_descendants(excluded: set[int]) -> None:
    """Drain only this scope's children, including descendants adopted on death."""
    while children := _children(os.getpid()) - excluded:
        for pid in sorted(children):
            _kill_tree(pid)
            try:
                os.waitpid(pid, 0)
            except ChildProcessError:
                pass


def reap_exited_children(excluded: set[int]) -> None:
    """Retire adopted zombies while the principal command is still running."""
    for pid in _children(os.getpid()) - excluded:
        try:
            os.waitpid(pid, os.WNOHANG)
        except ChildProcessError:
            pass


def current_children() -> set[int]:
    return _children(os.getpid())


# How long an adopted zombie waits for its reap while a principal runs. A
# test that kills a grandchild and watches for it to be gone entirely sees
# this cadence, not the kill, so it stays well inside any such test's budget.
ADOPTED_REAP_POLL_SECONDS = 0.1


@contextmanager
def descendant_scope() -> Iterator[None]:
    excluded = _children(os.getpid())
    try:
        yield
    finally:
        reap_descendants(excluded)


SIGNALS = (signal.SIGTERM, signal.SIGINT, signal.SIGHUP, signal.SIGQUIT)


class CommandCancelled(KeyboardInterrupt):
    """External cancellation, raised only after the current owner cleans up."""
    def __init__(self, number: int, execution: Execution | None = None):
        super().__init__(f"command cancelled by signal {number}")
        self.signal_number = self.number = self.signum = number
        self.execution = execution


class CancellationScope:
    """One process's signal latch, borrowed by every nested owner."""
    def __init__(self):
        self.pid = os.getpid()
        self.signal_number = 0
        self.received_signals = []
        self._notifications = []
        self._deferred = 0

    def request(self, number: int, _frame=None) -> None:
        if not self.signal_number:
            self.signal_number = number
            self.received_signals.append(number)
        for notify in tuple(self._notifications):
            notify(number)
        if not self._deferred:
            self.checkpoint()

    def checkpoint(self) -> None:
        if self.pid != os.getpid():
            raise RuntimeError("a forked process needs its own cancellation scope")
        if self.signal_number:
            raise CommandCancelled(self.signal_number)

    @contextmanager
    def subscribe(self, notify):
        self._notifications.append(notify)
        try:
            if self.signal_number:
                notify(self.signal_number)
            yield
        finally:
            self._notifications.remove(notify)

    @contextmanager
    def defer(self):
        self._deferred += 1
        try:
            yield
        finally:
            self._deferred -= 1

    def finalize(self, prior_error=None, execution=None) -> None:
        if self.signal_number:
            raise CommandCancelled(self.signal_number, execution) from prior_error


_CANCELLATION: ContextVar[CancellationScope | None] = ContextVar("process_cancellation", default=None)


@contextmanager
def cancellation_scope(borrowed: CancellationScope | None = None):
    if threading.current_thread() is not threading.main_thread():
        raise RuntimeError("command ownership requires a dedicated process main thread")
    active = _CANCELLATION.get()
    if active is not None and active.pid != os.getpid():
        active = None  # Fork workers own a new latch, never their parent's copy.
    if borrowed is not None and borrowed is not active:
        raise RuntimeError("a borrowed cancellation scope must be this process's active owner")
    if active is not None:
        active.checkpoint()
        yield active
        return
    owner = CancellationScope()
    previous = {}
    token = _CANCELLATION.set(owner)
    error = None
    try:
        with owner.defer():
            for number in SIGNALS:
                previous[number] = signal.getsignal(number)
                signal.signal(number, owner.request)
        owner.checkpoint()
        yield owner
    except BaseException as caught:
        error = caught
    finally:
        with owner.defer():
            for number, handler in previous.items():
                signal.signal(number, handler)
            _CANCELLATION.reset(token)
    if isinstance(error, CommandCancelled):
        raise error
    owner.finalize(error)
    if error is not None:
        raise error


def cancellation_boundary(function=None, *, polling=False):
    """Borrow one latch; polling owners retain their existing admission loops."""
    if function is None:
        return lambda selected: cancellation_boundary(selected, polling=polling)
    @wraps(function)
    def owned(*args, **kwargs):
        with cancellation_scope() as cancellation:
            with cancellation.defer() if polling else nullcontext():
                return function(*args, **kwargs)
    return owned


def current_cancellation() -> CancellationScope:
    owner = _CANCELLATION.get()
    if owner is None or owner.pid != os.getpid():
        raise RuntimeError("operation has no cancellation owner")
    return owner


@dataclass(frozen=True)
class ExecutionDeadline:
    expires: float
    source: str = "invocation"
    clock: Callable[[], float] = field(default_factory=lambda: time.monotonic, repr=False, compare=False)

    def __post_init__(self):
        if not math.isfinite(self.expires) or self.source not in {"invocation", "lane_cap"}:
            raise ValueError("execution deadline needs a finite expiry and declared source")

    @classmethod
    def after(cls, seconds: float, *, source="invocation", clock=None):
        if not math.isfinite(seconds) or seconds < 0:
            raise ValueError("execution budget must be finite and nonnegative")
        clock = clock or time.monotonic
        return cls(clock() + seconds, source, clock)

    def expired(self) -> bool:
        return self.clock() >= self.expires


@dataclass(frozen=True)
class Execution:
    """A principal result finalized after descendants and output retire."""
    returncode: int | None
    usage: object
    cancelled_signal: int = 0
    preceding_error: BaseException | None = field(default=None, repr=False, compare=False)
    termination: str = "exited"
    started_monotonic: float | None = None
    completion_observed_monotonic: float | None = None
    cleanup_finished_monotonic: float | None = None
    deadline_phase: str | None = None
    deadline_source: str | None = None

    @property
    def exit_code(self) -> int:
        if self.cancelled_signal:
            return 128 + self.cancelled_signal
        if self.termination == "deadline":
            return 124
        if self.termination == "spawn_failed":
            return 127
        if self.termination == "observer_failed":
            return 1
        return (self.returncode if self.returncode >= 0 else 128 - self.returncode) if self.returncode is not None else 127

    def record(self) -> dict:
        return {name: getattr(self, name) for name in (
            "returncode", "cancelled_signal", "termination", "started_monotonic",
            "completion_observed_monotonic", "cleanup_finished_monotonic",
            "deadline_phase", "deadline_source",
        )}


class _DeadlineReached(Exception):
    def __init__(self, phase):
        super().__init__(f"execution deadline expired at {phase}")
        self.phase = phase


def supervise(
    command: list[str], *, environment: dict[str, str] | None = None,
    cwd: str | Path | None = None,
    output: Callable[[str], None] | None = None,
    started: Callable[[], None] | None = None,
    process_started: Callable[[int], None] | None = None,
    tick: Callable[[], None] | None = None,
    interval: float = ADOPTED_REAP_POLL_SECONDS,
    start_new_session: bool = False,
    merge_stderr: bool = False,
    pass_fds: tuple[int, ...] | None = None,
    output_chunk_size: int | None = None,
    cancellation: CancellationScope | None = None,
    deadline: ExecutionDeadline | None = None,
) -> Execution:
    """
    Own one command without observer interference; existing inheritable FDs stay open unless an
    allowlist is given.
    Completion is the owner's first terminal-status observation; a synchronous exec exceeding its
    bound is retired and never accepted as successful.
    """
    with cancellation_scope(cancellation) as owner:
        return _supervise(command, environment=environment, cwd=cwd, output=output,
                          started=started, process_started=process_started, tick=tick, interval=interval,
                          start_new_session=start_new_session, merge_stderr=merge_stderr,
                          pass_fds=pass_fds, output_chunk_size=output_chunk_size,
                          cancellation=owner, deadline=deadline)


def _supervise(command, *, environment, cwd, output, started, process_started, tick, interval,
               start_new_session, merge_stderr, pass_fds, output_chunk_size,
               cancellation, deadline):
    if not command or not math.isfinite(interval) or interval <= 0:
        raise ValueError("command supervision requires a command and positive poll interval")
    if output_chunk_size is not None and (type(output_chunk_size) is not int or output_chunk_size <= 0):
        raise ValueError("observed output chunks require a positive integer size")
    process = descriptor = reader = None
    errors = []
    pending_error = None
    usage = resource.struct_rusage((0,) * len(resource.getrusage(resource.RUSAGE_CHILDREN)))
    returncode = started_at = completed_at = deadline_phase = None
    clock = deadline.clock if deadline is not None else time.monotonic
    lifetime = ExitStack()

    def check_deadline(phase, observed=None):
        if deadline is not None and (clock() if observed is None else observed) >= deadline.expires:
            raise _DeadlineReached(phase)

    def collect():
        try:
            decoder = None if output_chunk_size is None else codecs.getincrementaldecoder("utf-8")(errors="replace")
            chunks = (process.stdout if decoder is None else
                      iter(lambda: process.stdout.buffer.read1(output_chunk_size), b""))
            for chunk in chunks:
                output(chunk if decoder is None else decoder.decode(chunk))
            if decoder is not None:
                pending = decoder.decode(b"", final=True)
                if pending:
                    output(pending)
        except BaseException as error:
            errors.append(error)
            try:
                signal.pidfd_send_signal(descriptor, signal.SIGKILL)
            except ProcessLookupError:
                pass
        finally:
            process.stdout.close()

    try:
        with cancellation.defer():
            lifetime.enter_context(subreaper())
            lifetime.enter_context(descendant_scope())
        excluded = current_children()
        cancellation.checkpoint()
        check_deadline("before_spawn")
        # Record cancellation across spawn ownership bookkeeping. It is checked
        # immediately afterward; no asynchronous exception can lose the handle.
        with cancellation.defer():
            process = subprocess.Popen(
                command, env=environment, cwd=cwd, close_fds=pass_fds is not None,
                pass_fds=pass_fds or (), start_new_session=start_new_session,
                stdout=subprocess.PIPE if output is not None else None,
                stderr=subprocess.STDOUT if merge_stderr else None,
                text=output is not None, encoding="utf-8" if output is not None else None,
                errors="replace" if output is not None else None,
            )
            descriptor = os.pidfd_open(process.pid)  # pidfd pin: exempt a child not yet waited for keeps its number
            started_at = clock()
        cancellation.checkpoint()
        check_deadline("startup")
        if process_started is not None:
            process_started(process.pid)
        if started is not None:
            started()
        if output is not None:
            reader = threading.Thread(target=collect, name="seeddesk-command-output")
            reader.start()
        while True:
            with cancellation.defer():
                waited, status, observed_usage = os.wait4(process.pid, os.WNOHANG)
                if waited:
                    completed_at = clock()
                    returncode = os.waitstatus_to_exitcode(status)
                    usage = observed_usage
                    process.returncode = returncode
            cancellation.checkpoint()
            if waited:
                check_deadline("completion", completed_at)
                break
            check_deadline("running")
            reap_exited_children(excluded | {process.pid})
            if tick is not None:
                tick()
            delay = interval if deadline is None else min(interval, max(0, deadline.expires - clock()))
            select.select([descriptor], [], [], delay)
    except _DeadlineReached as error:
        deadline_phase = error.phase
        pending_error = error
    except BaseException as error:
        pending_error = error
    finally:
        with cancellation.defer():
            try:
                if process is not None and process.returncode is None:
                    _kill_tree(process.pid)
                    _, status, usage = os.wait4(process.pid, 0)
                    process.returncode = os.waitstatus_to_exitcode(status)
                if process is not None:
                    returncode = process.returncode
            except BaseException as error:
                pending_error = pending_error or error
            try:
                lifetime.close()
            except BaseException as error:
                pending_error = pending_error or error
            if reader is not None and reader.ident is not None:
                reader.join()
            elif process is not None and process.stdout is not None:
                process.stdout.close()
            if descriptor is not None:
                os.close(descriptor)
    error = (pending_error if not isinstance(pending_error, CommandCancelled) else None) or next(iter(errors), None) or pending_error
    termination = ("deadline" if deadline_phase else "spawn_failed" if process is None and error else
                   "observer_failed" if error and not isinstance(error, CommandCancelled) else "exited")
    execution = Execution(returncode, usage, cancellation.signal_number, error, termination,
                          started_at, completed_at, clock(), deadline_phase,
                          deadline.source if deadline_phase else None)
    cancellation.finalize(error, execution)
    return execution


@contextmanager
def process_tree_scope():
    """One orchestration domain, sharing its latch through final reaping."""
    with cancellation_scope() as cancellation:
        lifetime = ExitStack()
        try:
            with cancellation.defer():
                lifetime.enter_context(subreaper())
                lifetime.enter_context(descendant_scope())
            yield cancellation
        finally:
            with cancellation.defer():
                lifetime.close()


def command_main(function, *args, **kwargs) -> int:
    try:
        with cancellation_scope():
            return function(*args, **kwargs)
    except CommandCancelled as error:
        if error.__cause__ is not None and not isinstance(error.__cause__, CommandCancelled):
            print(f"Cancelled after: {error.__cause__}", file=sys.stderr, flush=True)
        return 128 + error.signal_number


# Capture raw os.* /proc and waitpid bindings at import time so tests patching Path.read_text,
# os.waitpid, or os.fork cannot affect the runner's process retirement.
_open, _read, _close, _listdir, _waitpid = os.open, os.read, os.close, os.listdir, os.waitpid
#: `PF_EXITING`, in /proc/<pid>/stat's flags: the process is already leaving.
_PF_EXITING = 0x4


def _proc_text(path: str) -> str | None:
    try:
        descriptor = _open(path, os.O_RDONLY | os.O_CLOEXEC)
    except (FileNotFoundError, ProcessLookupError, NotADirectoryError):
        return None
    try:
        chunks = []
        while chunk := _read(descriptor, 65536):
            chunks.append(chunk)
        return b"".join(chunks).decode("utf-8", "replace")
    except ProcessLookupError:
        return None
    finally:
        _close(descriptor)


def _stat(pid: int) -> list[str] | None:
    """/proc/<pid>/stat's fields after the command name: [0] state, [1] parent,
    [3] session, [6] flags, [19] start ticks. None once the process is gone."""
    text = _proc_text(f"/proc/{pid}/stat")
    return None if text is None else text.rpartition(")")[2].split()


def _child_pids(pid: int) -> set[int]:
    children: set[int] = set()
    try:
        tasks = _listdir(f"/proc/{pid}/task")
    except (FileNotFoundError, ProcessLookupError):
        return children
    for task in tasks:
        text = _proc_text(f"/proc/{pid}/task/{task}/children")
        if text:
            children.update(map(int, text.split()))
    return children


def start_ticks(pid: int) -> int | None:
    """When that process started, in clock ticks since boot: with its PID, the
    identity no later process reusing the PID can share."""
    fields = _stat(pid)
    return None if fields is None else int(fields[19])


def process_runs(pid: int, ticks: int) -> bool:
    """Whether that exact process still runs; a zombie writes nothing."""
    fields = _stat(pid)
    return fields is not None and int(fields[19]) == ticks and fields[0] not in {"Z", "X"}


def _dying(pid: int) -> bool:
    """True if a fatal signal is already ending pid: the kernel sets PF_EXITING once a thread takes
    the pending signal, detecting processes killed without waiting.
    """
    for attempt in range(2):
        fields = _stat(pid)
        if fields is None or fields[0] in {"Z", "X"} or int(fields[6]) & _PF_EXITING:
            return True
        if attempt:
            return False
        status = _proc_text(f"/proc/{pid}/status") or ""
        for line in status.splitlines():
            name, _, value = line.partition(":")
            if name in {"SigPnd", "ShdPnd"} and int(value.strip() or "0", 16) & (1 << (signal.SIGKILL - 1)):
                return True
    return False


def child_identities() -> set[tuple[int, int]]:
    identities = set()
    for pid in _child_pids(os.getpid()):
        ticks = start_ticks(pid)
        if ticks is not None:
            identities.add((pid, ticks))
    return identities


def _running_names(pid: int) -> list[str]:
    names = []
    if not _dying(pid):
        names.append((_proc_text(f"/proc/{pid}/comm") or "?").strip() or "?")
    for child in sorted(_child_pids(pid)):
        names.extend(_running_names(child))
    return names


def retire_children(kept: set[tuple[int, int]], spared: set[int] = frozenset()) -> list[str]:
    """
    Kill and reap all children/descendants (including ones adopted mid-retirement) except kept
    identities and spared PIDs.
    Returns one executable name per still-running process (never command lines); zombies and fatally
    signaled processes are reaped silently because their owner ended them.
    """
    names: list[str] = []
    while True:
        pending = []
        for pid in sorted(_child_pids(os.getpid()) - set(spared)):
            ticks = start_ticks(pid)
            if ticks is not None and (pid, ticks) not in kept:
                pending.append(pid)
        if not pending:
            return names
        for pid in pending:
            names.extend(_running_names(pid))
            _kill_tree(pid)
            try:
                _waitpid(pid, 0)
            except ChildProcessError:
                pass


def remove_tree(path: Path) -> None:
    """Remove a directory a test owned, including the parts it made unreadable
    or unwritable. Both test runners remove each test's directories with it,
    once nothing the test started still runs."""
    def writable_again(function, name, error):
        if isinstance(error, FileNotFoundError):
            return
        if not isinstance(error, PermissionError):
            raise error
        for target in (os.path.dirname(name), name):
            try:
                os.chmod(target, stat.S_IRWXU, follow_symlinks=False)
            except (FileNotFoundError, NotImplementedError):
                pass
        if os.path.isdir(name) and not os.path.islink(name):
            shutil.rmtree(name, onexc=writable_again)
        else:
            os.unlink(name)

    shutil.rmtree(path, onexc=writable_again)


def end_process_tree(pid: int, ticks: int, *, deadline: float) -> None:
    """
    Kill (pid, ticks) and descendants using pidfd pinning before signalling (root by start ticks,
    descendants by pinned parent, gone leaders via pinned group/session whose ID remains reserved
    while members run); raises TimeoutError past monotonic deadline.
    Processes orphaned before discovery are left to their starter and zombies to their parent.
    """
    handles: dict[tuple[int, int], int] = {}
    walked: set[int] = set()
    try:
        # (pid, identity_predicate, is_descendant): only descendants walk group/session if gone,
        # because a gone root's PID may already have been reused since ticks were recorded.
        pending: list[tuple[int, Callable[[list[str]], bool], bool]] = [
            (pid, lambda fields: int(fields[19]) == ticks, False)]
        while pending:
            member, meant, descendant = pending.pop()
            try:
                handle = pin_process(member)
            except ProcessLookupError:
                if descendant and member not in walked:
                    walked.add(member)
                    pending.extend((led, _led_by(member), True) for led in _group_or_session_members(member))
                continue
            fields = _stat(member)
            if (fields is None or fields[0] in {"Z", "X"} or not meant(fields)
                    or (member, int(fields[19])) in handles):
                os.close(handle)
                continue
            handles[(member, int(fields[19]))] = handle
            pending.extend((child, _child_of(member), True) for child in _child_pids(member))
        for handle in handles.values():
            try:
                signal.pidfd_send_signal(handle, signal.SIGKILL)
            except ProcessLookupError:
                pass
        while running := [member for member in handles if process_runs(*member)]:
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                raise TimeoutError(f"{len(running)} process(es) of the tree still run after SIGKILL")
            poller = select.poll()
            for member in running:
                poller.register(handles[member], select.POLLIN)
            # A pidfd turns readable when its process exits: no polling cadence.
            poller.poll(min(remaining, 1.0) * 1000)
    finally:
        for handle in handles.values():
            os.close(handle)


def _child_of(parent: int) -> Callable[[list[str]], bool]:
    return lambda fields: int(fields[1]) == parent


def _led_by(leader: int) -> Callable[[list[str]], bool]:
    return lambda fields: leader in (int(fields[2]), int(fields[3]))


def _group_or_session_members(leader: int) -> list[int]:
    members = []
    for name in _listdir("/proc"):
        if name.isdigit() and int(name) != os.getpid():
            fields = _stat(int(name))
            if fields is not None and leader in (int(fields[2]), int(fields[3])):
                members.append(int(name))
    return members


def session_members(leader: int) -> list[tuple[int, int]]:
    """(PID, start ticks) of every process in that leader's session but the
    leader itself, zombies included."""
    members = []
    for name in _listdir("/proc"):
        if not name.isdigit() or int(name) == leader:
            continue
        fields = _stat(int(name))
        if fields is not None and int(fields[3]) == leader:
            members.append((int(name), int(fields[19])))
    return members


def retire_session(leader_pid: int, *, deadline: float) -> None:
    """
    End all non-leader processes in leader_pid's session before monotonic deadline (TimeoutError if
    any remain), pinning each by pidfd and re-enumerating until empty to catch concurrent forks;
    leaves zombies to their reaper.
    Callers must kill the session leader first (stopping new spawns) and reap it only after this
    returns so its unreaped PID keeps the session ID from being reused.
    """
    while True:
        handles: dict[tuple[int, int], int] = {}
        try:
            for member in session_members(leader_pid):
                try:
                    handle = pin_process(member[0])
                except ProcessLookupError:
                    # Gone since it was listed; members of a group it led
                    # are of this session too, each listed on its own.
                    continue
                try:
                    if process_runs(*member):
                        signal.pidfd_send_signal(handle, signal.SIGKILL)
                        handles[member], handle = handle, None
                except ProcessLookupError:
                    pass
                finally:
                    if handle is not None:
                        os.close(handle)
            if not handles:
                return
            while running := [member for member in handles if process_runs(*member)]:
                remaining = deadline - time.monotonic()
                if remaining <= 0:
                    raise TimeoutError(f"{len(running)} process(es) of the session still run after SIGKILL")
                poller = select.poll()
                for member in running:
                    poller.register(handles[member], select.POLLIN)
                # A pidfd turns readable when its process exits: no polling cadence.
                poller.poll(min(remaining, 1.0) * 1000)
        finally:
            for handle in handles.values():
                os.close(handle)


class _SpawnLedger:
    """The children this process started itself, so an adopted orphan can be
    told from them: it is the one child nobody else will ever wait for."""

    def __init__(self):
        self.pid = os.getpid()
        self.lock = threading.Lock()
        self.started: set[tuple[int, int | None]] = set()
        self.spawning = 0
        self.pending = False
        self.active = True

    def record(self, pid: int) -> None:
        identity = (pid, start_ticks(pid))
        with self.lock:
            self.started.add(identity)

    def reap(self) -> None:
        """Reap every adopted orphan that exited. Never blocks on the lock a
        spawn or another reap holds: whoever holds it reaps again on release."""
        while True:
            if not self.lock.acquire(blocking=False):
                self.pending = True
                return
            try:
                self.pending = False
                if self.spawning:
                    self.pending = True
                    return
                for pid in _child_pids(self.pid):
                    fields = _stat(pid)
                    if fields is None or fields[0] != "Z":
                        continue
                    if (pid, int(fields[19])) in self.started or (pid, None) in self.started:
                        continue
                    try:
                        _waitpid(pid, os.WNOHANG)
                    except ChildProcessError:
                        pass
            finally:
                self.lock.release()
            if not self.pending:
                return

    def forget_departed(self) -> None:
        with self.lock:
            present = _child_pids(self.pid)
            self.started = {identity for identity in self.started if identity[0] in present}
        self.reap()

    def tracking(self, original, pid_of):
        ledger = self

        @wraps(original)
        def spawn(*args, **kwargs):
            if os.getpid() != ledger.pid:
                return original(*args, **kwargs)
            with ledger.lock:
                ledger.spawning += 1
            try:
                result = original(*args, **kwargs)
                pid = pid_of(result)
                if pid and os.getpid() == ledger.pid:
                    ledger.record(pid)
                return result
            finally:
                if os.getpid() == ledger.pid:
                    with ledger.lock:
                        ledger.spawning -= 1
                    ledger.reap()
        return spawn


_ACTIVE_LEDGER: dict[int, _SpawnLedger] = {}


@contextmanager
def reaping_adopted_orphans() -> Iterator[_SpawnLedger]:
    """
    While acting as subreaper, reap adopted orphans via SIGCHLD without reaping children returned by
    subprocess, os.fork, pty.fork, multiprocessing, or os.system (which belong to their starters).
    Without this, adopted orphans stay zombies and hang tests waiting for exit; the handler restarts
    interrupted syscalls and resets in forked children.
    """
    if threading.current_thread() is not threading.main_thread():
        raise RuntimeError("reaping adopted orphans needs the process main thread")
    active = _ACTIVE_LEDGER.get(os.getpid())
    if active is not None and active.active:
        # Nested (a runner driven in-process by a test): the outer ledger
        # already knows every child this process started, the inner one
        # would not.
        yield active
        return
    import _posixsubprocess
    ledger = _SpawnLedger()
    integer = lambda result: result  # noqa: E731
    first = lambda result: result[0]  # noqa: E731
    patched = [
        (os, "fork", integer), (os, "forkpty", first), (os, "posix_spawn", integer),
        (os, "posix_spawnp", integer), (subprocess, "_fork_exec", integer),
        (_posixsubprocess, "fork_exec", integer), (os, "system", lambda result: None),
    ]
    originals = []
    previous = signal.getsignal(signal.SIGCHLD)

    def exited(_number, _frame):
        if os.getpid() == ledger.pid:
            ledger.reap()

    def in_child():
        if ledger.active and os.getpid() != ledger.pid:
            try:
                signal.signal(signal.SIGCHLD, previous)
            except (ValueError, TypeError):
                pass

    try:
        for owner, name, pid_of in patched:
            original = getattr(owner, name, None)
            if original is not None:
                originals.append((owner, name, original))
                setattr(owner, name, ledger.tracking(original, pid_of))
        os.register_at_fork(after_in_child=in_child)
        signal.signal(signal.SIGCHLD, exited)
        signal.siginterrupt(signal.SIGCHLD, False)
        _ACTIVE_LEDGER[ledger.pid] = ledger
        yield ledger
    finally:
        ledger.active = False
        _ACTIVE_LEDGER.pop(ledger.pid, None)
        signal.signal(signal.SIGCHLD, previous)
        for owner, name, original in reversed(originals):
            setattr(owner, name, original)

# SDScheduler full-queue selection fixture, changed a seventh time so that no proof covers any job.
