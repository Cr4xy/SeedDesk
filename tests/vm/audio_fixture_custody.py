"""Test-only custody for the finite audio fixtures; no production admissions."""
from contextlib import contextmanager
import json
import os
import select
import signal
import subprocess
import sys
import threading
import time
from types import SimpleNamespace
from unittest import mock

from host_pressure import dilated, timeout_report

#: How long the producers of a killed fixture child take to retire, their pipes
#: closed by its death, on a machine doing one thing at a time. Made generous,
#: running past it says a producer stalled.
PRODUCER_RETIREMENT_SECONDS = 12
#: How long the supervisor's reaping of what it holds takes after SIGKILL, on a
#: machine doing one thing at a time. The supervisor is handed it made generous
#: (it runs as its own program); running past it fails the retirement.
SUPERVISOR_CLEANUP_SECONDS = 5


class AudioFixtureCustody:
    """Attempt every cleanup and preserve the original assertion/setup failure."""
    def __init__(self):
        self.callbacks = []

    def __enter__(self):
        return self

    def callback(self, function, *args, **kwargs):
        self.callbacks.append((function, args, kwargs))

    def enter_context(self, context):
        value = context.__enter__()
        self.callback(context.__exit__, None, None, None)
        return value

    def disarm(self):
        self.callbacks.clear()

    def __exit__(self, kind, failure, traceback):
        errors = []
        for function, args, kwargs in reversed(self.callbacks):
            try:
                function(*args, **kwargs)
            except BaseException as error:
                errors.append(error)
        self.callbacks.clear()
        if failure is not None:
            for error in errors:
                failure.add_note("audio fixture cleanup also failed: " + repr(error))
        elif errors:
            for error in errors[1:]:
                errors[0].add_note("audio fixture cleanup also failed: " + repr(error))
            raise errors[0]
        return False


class AudioSpawnGate:
    """Retain in-process producer Popen handles atomically, even before publication."""
    def __init__(self):
        self.lock = threading.Lock()
        self.closed = False
        self.children = []
        self.workers = []
        self.retired = False
        self.closing = False
        self.failure = None
        self.proxy = SimpleNamespace(Popen=self.spawn, DEVNULL=subprocess.DEVNULL)

    def spawn(self, *args, **kwargs):
        with self.lock:
            if self.closed:
                raise RuntimeError("the fixture fenced its producer before another child spawn")
            child = subprocess.Popen(*args, **kwargs)
            self.children.append(child)
            return child

    def start_worker(self, worker):
        with self.lock:
            if self.closed:
                raise RuntimeError("the fixture cannot start a retired producer")
            self.workers.append(worker)
            worker.start()

    @contextmanager
    def bind(self, actor_module, relay_module):
        with mock.patch.object(actor_module, "subprocess", self.proxy), \
                mock.patch.object(relay_module, "subprocess", self.proxy):
            with AudioFixtureCustody() as cleanup:
                cleanup.callback(self.close)
                yield self

    def fence(self):
        with self.lock:
            self.closed = True

    def close(self):
        self.fence()
        with self.lock:
            if self.failure is not None:
                raise self.failure
            if self.retired:
                return
            if self.closing:
                self.failure = RuntimeError("the actual fixture child retirement remains in progress")
                raise self.failure
            self.closing = True
            children = tuple(self.children)
            workers = tuple(self.workers)
        # Freeze first, signal every actual retained child, then join producers.
        # No snapshot can miss a later Popen: it must pass the now-closed gate.
        errors = []
        for child in children:
            try:
                if child.poll() is None:
                    child.kill()
            except BaseException as error:
                errors.append(error)
        budget = dilated(PRODUCER_RETIREMENT_SECONDS)
        expires = time.monotonic() + budget
        for worker in workers:
            try:
                worker.join(max(0, expires - time.monotonic()))
                if worker.is_alive():
                    raise AssertionError(timeout_report("the audio fixture producer's retirement",
                                                        PRODUCER_RETIREMENT_SECONDS, budget))
            except BaseException as error:
                errors.append(error)
        for child in children:
            try:
                child.wait(timeout=max(.001, expires - time.monotonic()))
            except BaseException as error:
                errors.append(error)
        with self.lock:
            self.closing = False
            self.retired = True
            if errors and self.failure is None:
                self.failure = errors[0]
        if self.failure is not None:
            for error in errors:
                if error is not self.failure:
                    self.failure.add_note("other audio fixture child cleanup: " + repr(error))
            raise self.failure


# Supervisor runs one fixed fixture root in a new session/group (actors/stubs never call
# setsid/setpgid); a separate subreaper still owns adopted children, including any whose owner
# publication never reached the host.
SUPERVISOR = r'''
import ctypes, json, os, select, signal, subprocess, sys, time
from pathlib import Path
incoming, outgoing, errors = map(int, sys.argv[1:4])
cleanup_seconds = float(sys.argv[4])
libc = ctypes.CDLL(None, use_errno=True)
libc.prctl.argtypes = (ctypes.c_int, ctypes.c_ulong, ctypes.c_ulong, ctypes.c_ulong, ctypes.c_ulong)
libc.prctl.restype = ctypes.c_int
if libc.prctl(36, 1, 0, 0, 0) != 0:
    raise OSError(ctypes.get_errno(), 'audio fixture subreaper admission failed')
root = None
root_fd = None
root_status = None
reaped = []
failure = None
def report(value):
    print(json.dumps(value), flush=True)
def fields(pid):
    return Path('/proc/' + str(pid) + '/stat').read_text().rsplit(')', 1)[1].split()
try:
    report({'supervisor': os.getpid()})
    line = sys.stdin.buffer.readline(65537)
    if not line:
        raise RuntimeError('audio fixture startup was abandoned')
    if len(line) > 65536:
        raise RuntimeError('audio fixture command exceeded its bound')
    request = json.loads(line)
    if set(request) != {'argv', 'environment'}:
        raise RuntimeError('unknown audio fixture startup')
    # close_fds excludes the supervisor's control streams from the payload.
    # Only these three explicit payload descriptors survive as standard IO.
    root = subprocess.Popen(request['argv'], env=request['environment'],
        stdin=incoming, stdout=outgoing, stderr=errors, start_new_session=True,
        close_fds=True)
    for descriptor in (incoming, outgoing, errors):
        os.close(descriptor)
    incoming = outgoing = errors = None
    root_fd = os.pidfd_open(root.pid)
    stat = fields(root.pid)
    if int(stat[1]) != os.getpid() or int(stat[2]) != root.pid:
        raise AssertionError('the actual root did not enter its owned process group')
    report({'root': root.pid, 'birth': int(stat[19])})
    watch = select.poll()
    watch.register(sys.stdin.fileno(), select.POLLIN | select.POLLHUP)
    # EOF is cleanup as well as an explicit stop. The payload has no duplicate
    # of this supervisor-control descriptor that could postpone it.
    watch.poll()
except BaseException as error:
    failure = error
finally:
    cleanup_errors = []
    expires = time.monotonic() + cleanup_seconds
    if root is not None:
        # Never poll/wait the root before this kill: its unreaped Child pins the
        # process-group identity even if the root has already exited naturally.
        try:
            os.killpg(root.pid, signal.SIGKILL)
        except ProcessLookupError:
            pass
        except BaseException as error:
            cleanup_errors.append(repr(error))
        while True:
            # Only this dedicated supervisor's actual kernel children count.
            # It has no borrowed children and never infers custody from a PID
            # marker or a production source whose token may now be stale.
            children = Path('/proc/self/task/' + str(os.getpid()) + '/children').read_text().split()
            if not children:
                break
            for text in children:
                pid = int(text)
                descriptor = None
                try:
                    descriptor = os.pidfd_open(pid)
                    if int(fields(pid)[1]) != os.getpid():
                        raise AssertionError('an adopted fixture child changed its actual parent')
                    try:
                        signal.pidfd_send_signal(descriptor, signal.SIGKILL)
                    except ProcessLookupError:
                        pass
                except ProcessLookupError:
                    pass
                except BaseException as error:
                    cleanup_errors.append(repr(error))
                finally:
                    if descriptor is not None:
                        os.close(descriptor)
            while True:
                try:
                    pid, status = os.waitpid(-1, os.WNOHANG)
                except ChildProcessError:
                    break
                if pid == 0:
                    break
                reaped.append(pid)
                if pid == root.pid:
                    root_status = os.waitstatus_to_exitcode(status)
                    root.returncode = root_status
            if time.monotonic() >= expires:
                cleanup_errors.append('audio fixture descendants exceeded their cleanup allowance of '
                                      + format(cleanup_seconds, 'g') + ' seconds')
                break
            select.select([], [], [], min(.01, max(0, expires - time.monotonic())))
    if root_fd is not None:
        os.close(root_fd)
    for descriptor in (incoming, outgoing, errors):
        if descriptor is not None:
            os.close(descriptor)
    report({'root_status': root_status, 'reaped': reaped, 'errors': cleanup_errors,
        'failure': None if failure is None else repr(failure)})
    if cleanup_errors or failure is not None:
        raise SystemExit(1)
'''


# Failed construction must not discard the only supervisor handle. Successful
# retirement removes this custody; failure remains explicit for the outer test
# process owner, even if a caller catches its first exception. No retry or new
# process signal is performed by consulting this retained registry.
UNRESOLVED_AUDIO_TREES = set()
#: Stall budget on a quiet host for the supervisor to answer or retire every held process; unbounded
#: by any single operation, so exceeding it means a stall.
SUPERVISOR_ANSWER_SECONDS = 10


class AudioProcessTree:
    """A fresh isolated supervisor, before any payload/root can be created."""
    def __init__(self, errors):
        self.supervisor = None
        self.handle = None
        self.pid = None
        self.returncode = None
        self.result = None
        self.started = False
        self.closing = False
        self.failure = None
        UNRESOLVED_AUDIO_TREES.add(self)
        incoming = writer = reader = outgoing = None
        try:
            incoming, writer = os.pipe()
            reader, outgoing = os.pipe()
            self.stdin = os.fdopen(writer, "wb", buffering=0)
            writer = None
            self.stdout = os.fdopen(reader, "rb", buffering=0)
            reader = None
            self.supervisor = subprocess.Popen((sys.executable, "-c", SUPERVISOR,
                str(incoming), str(outgoing), str(errors.fileno()), str(dilated(SUPERVISOR_CLEANUP_SECONDS))),
                pass_fds=(incoming, outgoing, errors.fileno()), stdin=subprocess.PIPE,
                stdout=subprocess.PIPE, stderr=subprocess.PIPE, bufsize=0)
            record = self._read()
            if record != {"supervisor": self.supervisor.pid}:
                raise AssertionError("the fixture supervisor startup was not its actual child")
        except BaseException as failure:
            try:
                self.close()
            except BaseException as error:
                failure.add_note("audio fixture constructor cleanup: " + repr(error))
                failure.audio_fixture_custody = self
            raise
        finally:
            for descriptor in (incoming, outgoing, reader, writer):
                if descriptor is not None:
                    os.close(descriptor)

    def _read(self):
        budget = dilated(SUPERVISOR_ANSWER_SECONDS)
        if not select.select([self.supervisor.stdout], [], [], budget)[0]:
            raise TimeoutError(timeout_report("the actual audio fixture supervisor's answer",
                                              SUPERVISOR_ANSWER_SECONDS, budget))
        line = self.supervisor.stdout.readline(65537)
        if not line or len(line) > 65536:
            raise AssertionError("the actual audio fixture supervisor lost its bounded record")
        return json.loads(line)

    def start(self, argv, *, environment=None):
        if self.started or self.result is not None:
            raise RuntimeError("the fixture root allocation was already consumed")
        self.started = True
        self.supervisor.stdin.write((json.dumps(dict(argv=argv,
            environment=dict(os.environ) if environment is None else environment)) + "\n").encode())
        self.supervisor.stdin.flush()
        record = self._read()
        if set(record) != {"root", "birth"}:
            raise AssertionError("the isolated fixture omitted actual root identity")
        self.pid = record["root"]
        # Its actual supervisor retains the unreaped root, excluding PID reuse.
        self.handle = os.pidfd_open(self.pid)
        from pathlib import Path
        fields = Path(f"/proc/{self.pid}/stat").read_text().rsplit(")", 1)[1].split()
        if int(fields[1]) != self.supervisor.pid or int(fields[19]) != record["birth"]:
            raise AssertionError("the fixture root changed its retained supervisor or birth")
        return self

    def poll(self):
        if self.returncode is not None:
            return self.returncode
        if self.handle is None:
            return None
        poll = select.poll()
        poll.register(self.handle, select.POLLIN)
        # Callers use liveness only. wait() consumes the actual exit status.
        return 1 if poll.poll(0) else None

    def kill(self):
        if self.handle is not None:
            try:
                signal.pidfd_send_signal(self.handle, signal.SIGKILL)
            except ProcessLookupError:
                pass

    def wait(self, timeout=None):
        self.close(timeout=timeout)
        return self.returncode

    def close(self, *, timeout=None):
        """Retire the supervisor and every process it holds; an explicit `timeout` is used as given,
        otherwise uses the supervisor's stall budget and names the stall.
        """
        if self.failure is not None:
            raise self.failure
        if self.result is not None:
            return
        if self.closing:
            self.failure = RuntimeError("the actual fixture supervisor retirement remains in progress")
            self.failure.audio_fixture_custody = self
            raise self.failure
        self.closing = True
        try:
            if self.supervisor is None:
                self.result = dict(root_status=None, reaped=[], errors=[], failure=None)
            else:
                if self.supervisor.stdin is not None:
                    self.supervisor.stdin.close()
                    self.supervisor.stdin = None
                if timeout is not None:
                    output, error = self.supervisor.communicate(timeout=timeout)
                else:
                    budget = dilated(SUPERVISOR_ANSWER_SECONDS)
                    try:
                        output, error = self.supervisor.communicate(timeout=budget)
                    except subprocess.TimeoutExpired as stalled:
                        raise TimeoutError(timeout_report(
                            "the actual audio fixture supervisor's retirement",
                            SUPERVISOR_ANSWER_SECONDS, budget)) from stalled
                records = [json.loads(line) for line in output.splitlines()]
                if not records or set(records[-1]) != {"root_status", "reaped", "errors", "failure"}:
                    raise AssertionError("the fixture supervisor did not prove final descendant retirement: " + error.decode())
                self.result = records[-1]
                self.returncode = self.result["root_status"]
                if self.supervisor.returncode != 0:
                    # Closing an allocated supervisor before start intentionally
                    # creates no payload. Its own exit/reap is still required.
                    if self.started or self.result["errors"]:
                        raise AssertionError("audio fixture tree cleanup failed: " + repr(self.result))
            if self.failure is not None:
                raise self.failure
            UNRESOLVED_AUDIO_TREES.discard(self)
        except BaseException as error:
            self.failure = error
            error.audio_fixture_custody = self
            error.add_note("the fixture retains its original supervisor/child custody; close will not replay cleanup")
            raise
        finally:
            self.closing = False
            # A timed-out/unreaped supervisor remains in the custody registry,
            # together with its Popen and original pidfd. Do not kill that
            # supervisor and orphan its children merely to clear a Python slot.
            errors = []
            try:
                if self.handle is not None and (self.supervisor is None or self.supervisor.returncode is not None):
                    poll = select.poll()
                    poll.register(self.handle, select.POLLIN)
                    if poll.poll(0):
                        os.close(self.handle)
                        self.handle = None
            except BaseException as error:
                errors.append(error)
            for name in ("stdin", "stdout"):
                try:
                    stream = getattr(self, name, None)
                    if stream is not None:
                        stream.close()
                except BaseException as error:
                    errors.append(error)
            if errors:
                if self.failure is None:
                    self.failure = errors[0]
                    self.failure.audio_fixture_custody = self
                    UNRESOLVED_AUDIO_TREES.add(self)
                for error in errors:
                    if error is not self.failure:
                        self.failure.add_note("audio fixture stream cleanup: " + repr(error))
                raise self.failure
