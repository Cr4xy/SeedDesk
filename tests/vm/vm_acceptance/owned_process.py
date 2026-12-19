"""Private held startup and process ownership: child publishes birth before importing/executing
toolkit/client, parent verifies canonical ancestry and releases once. No ordinary scenario may
import this module.
"""
from __future__ import annotations

from dataclasses import dataclass
import json
import math
import shlex

from .application_operations import ApplicationInstance, ProcessIdentity
from .operation import Deadline, StaleObservation, operation_scope
from .portal_source import PORTAL_PROCESS_OWNERSHIP
from .scheduling import DelayLane, sleep_for
from .terminal_command import ShellIdentity
from .native_processes import native_process_status


@dataclass(frozen=True)
class ProcessOwner:
    allocation: str
    pid: int
    start_ticks: int
    parent_pid: int
    parent_start_ticks: int


@dataclass(frozen=True)
class ProcessPublication:
    """Matched observation data (not completion or ownership): ended requires a read after that
    birth ended, and the finite consumer validates codec and finality.
    """

    records: tuple[dict | None, ...]
    ended: bool


_PROCESS_RECORD_KEY = object()


@dataclass(frozen=True, init=False)
class OwnedProcessRecord:
    """Sealed transfer data; allocation admission is never reconstructed from JSON."""

    owner: ApplicationInstance
    allocation: str
    owner_path: str
    release_path: str
    process: ProcessOwner
    released: bool
    verified_live: bool
    retired_owner: ProcessOwner | None

    def __init__(self, owner, allocation, owner_path, release_path, process,
                 released, verified_live, retired_owner, *, _key=None):
        if _key is not _PROCESS_RECORD_KEY:
            raise TypeError("process transfer requires a record issued by its actual owner")
        for name, value in (("owner", owner), ("allocation", allocation), ("owner_path", owner_path),
                            ("release_path", release_path), ("process", process), ("released", released),
                            ("verified_live", verified_live), ("retired_owner", retired_owner)):
            object.__setattr__(self, name, value)


def _allocation(value):
    if (type(value) is not str or len(value) != 32
            or any(c not in "0123456789abcdef" for c in value)):
        raise ValueError("process startup requires its unique fixture allocation")


def _paths(allocation, owner_path, release_path):
    _allocation(allocation)
    for path in (owner_path, release_path):
        if (type(path) is not str or not path.startswith("/")
                or len(path.encode()) > 4096 or "\x00" in path
                or allocation not in path.rsplit("/", 1)[-1]):
            raise ValueError("process startup paths must belong to the allocated fixture")
    if owner_path == release_path:
        raise ValueError("process ownership and release records must be distinct")


def _foreground_shell(shell):
    if shell is not None and (type(shell) is not ShellIdentity
            or any(type(value) is not int for value in (shell.pid, shell.start_ticks, shell.tty))
            or shell.pid <= 0 or shell.start_ticks <= 0 or shell.tty == 0):
        raise TypeError("foreground startup requires the original shell birth and TTY")
    return None if shell is None else dict(pid=shell.pid, start_ticks=shell.start_ticks, tty=shell.tty)


def launch_source(argv: tuple[str, ...], allocation: str, owner_path: str,
                  release_path: str, *, seconds: float, foreground_shell: ShellIdentity | None = None) -> str:
    """Build private exec source; callers retain their finite command grammar."""
    _paths(allocation, owner_path, release_path)
    if (type(argv) is not tuple or not argv
            or any(type(part) is not str or "\x00" in part for part in argv)
            or not argv[0].startswith("/")
            or sum(len(part.encode()) for part in argv) > 32768
            or type(seconds) not in (int, float) or not math.isfinite(seconds) or seconds <= 0):
        raise ValueError("owned startup requires bounded executable arguments and deadline")
    request = dict(argv=argv, allocation=allocation, owner_path=owner_path,
                   release_path=release_path, seconds=seconds)
    if foreground_shell is not None:
        request["foreground_shell"] = _foreground_shell(foreground_shell)
    return HELD_EXEC.replace("request = json.loads(sys.argv[1])",
                             "request = json.loads(" + repr(json.dumps(request)) + ")", 1)


def _process_status(guest, process, owner, deadline, *, terminate=False, verify_owner=True,
                    allow_replaced=False):
    request = dict(pid=process.pid, expected_start=process.start_ticks,
                   owner_pid=owner.pid, owner_start=owner.start_ticks,
                   verify_owner=verify_owner, terminate=terminate, seconds=deadline.remaining)
    with operation_scope(deadline, guest=guest):
        result = guest.ssh("python3 -c " + shlex.quote(PORTAL_PROCESS_OWNERSHIP)
                           + " " + shlex.quote(json.dumps(request)))
    value = json.loads(result.stdout)
    if type(value) is not dict or value.get("status") not in {"live", "gone", "replaced"}:
        raise ValueError("process ownership returned no explicit liveness state")
    if value["status"] == "replaced" and not terminate and not allow_replaced:
        raise StaleObservation("the owned process PID belongs to another birth")
    return value


def _producer_status(guest, value: ProcessOwner, owner, deadline, *, allow_replaced=False):
    """Sample producer state and parent in ONE guest call (walking ancestry and using pidfd so an
    ancestry change reads as "gone"). A second call for the parent races the producer exiting and
    taking a `wait "$!"` shell with it.
    """
    state = _process_status(guest, ProcessIdentity(value.pid, value.start_ticks), owner, deadline,
                            allow_replaced=allow_replaced)
    retained = ((state.get("parent_pid"), state.get("parent_start_ticks"))
                == (value.parent_pid, value.parent_start_ticks))
    return state["status"], retained


class OwnedProcessSource:
    """Runner-only owner record; source completion never grants signal authority."""

    def __init__(self, guest, owner: ApplicationInstance, allocation: str,
                 owner_path: str, release_path: str, *, foreground_shell: ShellIdentity | None = None):
        _paths(allocation, owner_path, release_path)
        if type(owner) is not ApplicationInstance or owner.process is None:
            raise TypeError("owned startup requires its canonical application process birth")
        self.guest, self.owner = guest, owner
        self.allocation, self.owner_path, self.release_path = allocation, owner_path, release_path
        self.process_owner: ProcessOwner | None = None
        self.released = False
        self.verified_live = False
        self.retired = False
        self._retired_owner: ProcessOwner | None = None
        self._detached = False
        self._offered_record: OwnedProcessRecord | None = None
        _foreground_shell(foreground_shell)
        self.foreground_shell = foreground_shell
        self._foreground_admitted: ProcessOwner | None = None
        self._foreground_reaped = False
        self._foreground_signal_attempted = False

    def _check(self, deadline):
        if self._detached:
            raise StaleObservation("the process source transferred its custody to another case")
        self.owner.check(self.guest)
        with operation_scope(deadline, guest=self.guest):
            if self.guest.observe_desktop().get("session_id") != self.owner.session:
                raise StaleObservation("the process allocation belongs to another broker session")

    def transfer_record(self, deadline: Deadline) -> OwnedProcessRecord:
        self._check(deadline)
        if self.foreground_shell is not None:
            raise StaleObservation("a foreground command must finish within its owning terminal case")
        if self.process_owner is None or not self.verified_live or not self.released:
            raise StaleObservation("only an admitted and released producer can transfer")
        if self.retired and self._retired_owner != self.process_owner:
            raise StaleObservation("the process source lacks its exact retirement proof")
        result = OwnedProcessRecord(self.owner, self.allocation, self.owner_path, self.release_path,
            self.process_owner, self.released, self.verified_live, self._retired_owner,
            _key=_PROCESS_RECORD_KEY)
        self._offered_record = result
        return result

    def detach_record(self, record: OwnedProcessRecord) -> None:
        """Seal only after the runner staged cleanup custody for the whole return."""
        self.owner.check(self.guest)
        if (self._detached or record is not self._offered_record or type(record) is not OwnedProcessRecord
                or (record.owner, record.allocation, record.owner_path, record.release_path,
                    record.process, record.released, record.verified_live, record.retired_owner) != (
                    self.owner, self.allocation, self.owner_path, self.release_path,
                    self.process_owner, self.released, self.verified_live, self._retired_owner)):
            raise StaleObservation("process transfer differs from the owner's current sealed offer")
        self._detached = True

    @classmethod
    def bind_record(cls, guest, record: OwnedProcessRecord, *, deadline: Deadline):
        if type(record) is not OwnedProcessRecord:
            raise TypeError("process custody requires its sealed transfer record")
        record.owner.check(guest)
        result = cls(guest, record.owner, record.allocation, record.owner_path, record.release_path)
        result._check(deadline)
        result.process_owner = record.process
        result.released = record.released
        result.verified_live = record.verified_live
        result._retired_owner = record.retired_owner
        result.retired = record.retired_owner is not None
        return result

    def read_owner(self, deadline: Deadline) -> ProcessOwner | None:
        self._check(deadline)
        with operation_scope(deadline, guest=self.guest):
            result = self.guest.ssh("python3 -c " + shlex.quote(READ_OWNER)
                                   + " " + shlex.quote(self.owner_path))
        envelope = json.loads(result.stdout)
        if type(envelope) is not dict or type(envelope.get("present")) is not bool:
            raise ValueError("process owner record omitted explicit presence")
        if not envelope["present"]:
            return None
        value = envelope.get("owner")
        if (type(value) is not dict or set(value) != {
                "allocation", "pid", "start_ticks", "parent_pid", "parent_start_ticks"}
                or value["allocation"] != self.allocation
                or any(type(value[name]) is not int or value[name] <= 0
                       for name in ("pid", "parent_pid"))
                or any(type(value[name]) is not int or value[name] < 0
                       for name in ("start_ticks", "parent_start_ticks"))):
            raise ValueError("process owner record has a foreign allocation or invalid birth")
        current = ProcessOwner(**value)
        if self.process_owner is not None and current != self.process_owner:
            raise StaleObservation("the process allocation changed its producer or parent birth")
        self.process_owner = current
        return current

    def await_owner(self, deadline: Deadline) -> ProcessOwner:
        if self.retired:
            raise StaleObservation("the process allocation is retired")
        while True:
            deadline.check("acquiring the held process owner")
            value = self.read_owner(deadline)
            if value is not None:
                status, retained = _producer_status(self.guest, value, self.owner.process, deadline)
                if status != "live":
                    raise StaleObservation("the held producer or its owning shell already exited")
                if not retained:
                    raise StaleObservation("the held producer changed its owning shell")
                if self.foreground_shell is not None:
                    shell = self.foreground_shell
                    if (value.parent_pid, value.parent_start_ticks) != (shell.pid, shell.start_ticks):
                        raise StaleObservation("the held foreground producer has another original shell")
                    request = dict(shell=_foreground_shell(shell), pid=value.pid, start_ticks=value.start_ticks)
                    with operation_scope(deadline, guest=self.guest):
                        result = self.guest.ssh("python3 -c " + shlex.quote(FOREGROUND_ADMISSION)
                                               + " " + shlex.quote(json.dumps(request)))
                    state = json.loads(result.stdout)
                    if type(state) is not dict or set(state) != {"foreground"} or type(state["foreground"]) is not bool:
                        raise ValueError("foreground admission omitted its exact state")
                    if not state["foreground"]:
                        sleep_for(min(.05, deadline.remaining), lane=DelayLane.NAVIGATION,
                                  clock=deadline.clock, deadline=deadline)
                        continue
                    self._foreground_admitted = value
                self.verified_live = True
                return value
            sleep_for(min(.05, deadline.remaining), lane=DelayLane.NAVIGATION,
                      clock=deadline.clock, deadline=deadline)

    def release(self, deadline: Deadline) -> ProcessOwner:
        if self.released or self.retired:
            raise StaleObservation("the process startup was already released or retired")
        value = self.await_owner(deadline)
        # Consume the release permission before the command can have effects.
        # A lost reply remains uncertain and cannot authorize another release.
        self.released = True
        with operation_scope(deadline, guest=self.guest):
            self.guest.ssh("python3 -c " + shlex.quote(RELEASE)
                           + " " + shlex.quote(self.release_path) + " " + shlex.quote(self.allocation))
        return value

    def _status(self, deadline: Deadline, *, allow_ended=False) -> str:
        if self.retired or not self.released:
            raise StaleObservation("business observations require a released, live-owned allocation")
        self._check(deadline)
        value = self.process_owner
        if value is None or not self.verified_live:
            raise StaleObservation("business evidence preceded live startup ownership")
        status, retained = _producer_status(self.guest, value, self.owner.process, deadline,
                                            allow_replaced=allow_ended)
        if status == "live" and not retained:
            raise StaleObservation("the live producer lost its retained owning shell")
        return status

    def status(self, deadline: Deadline) -> str:
        return self._status(deadline)

    def _record_owner(self, value):
        if (self._detached or self.process_owner is None or not self.verified_live
                or not self.released or self.retired):
            raise StaleObservation("business evidence requires its released, live-owned allocation")
        owner = self.process_owner
        fields = ("allocation", "pid", "start_ticks", "parent_pid", "parent_start_ticks")
        if (type(value) is not dict or any(name not in value for name in fields)
                or any(type(value[name]) is not int for name in fields[1:])
                or tuple(value[name] for name in fields) != (
                    owner.allocation, owner.pid, owner.start_ticks,
                    owner.parent_pid, owner.parent_start_ticks)):
            raise StaleObservation("business evidence belongs to another allocation or process birth")

    def check_record(self, value: dict, deadline: Deadline) -> bool:
        self._record_owner(value)
        return self.status(deadline) == "live"

    def check_terminal_record(self, value: dict, deadline: Deadline) -> bool:
        """Read-only ended evidence for a codec's final publication: a replacement PID never
        supplies live evidence, though the matched old process record can prove its durable final
        result.
        """
        self._record_owner(value)
        return self._status(deadline, allow_ended=True) == "live"

    def _read_publication(self, path: str, deadline: Deadline) -> dict | None:
        self._check(deadline)
        with operation_scope(deadline, guest=self.guest):
            reply = self.guest.ssh("python3 -c " + shlex.quote(READ_PUBLICATION)
                                   + " " + shlex.quote(path))
        envelope = json.loads(reply.stdout)
        if (type(envelope) is not dict or type(envelope.get("present")) is not bool
                or set(envelope) != ({"present", "value"} if envelope["present"] else {"present"})):
            raise ValueError("the producer publication omitted its exact presence envelope")
        value = envelope["value"] if envelope["present"] else None
        if envelope["present"]:
            self._record_owner(value)
        return value

    def read_publication(self, path: str, deadline: Deadline) -> ProcessPublication:
        """Observe one single-writer publication across its exit boundary: if the retained birth is
        gone/replaced, re-read once before treating an absent/unfinished record as failure (never
        retrying commands or allocating budget; replacement is never live evidence).
        """
        if (type(path) is not str or not path.startswith("/") or "\x00" in path
                or len(path.encode()) > 4096):
            raise ValueError("the producer publication requires a bounded absolute path")
        records = (self._read_publication(path, deadline),)
        ended = self._status(deadline, allow_ended=True) != "live"
        if ended:
            records += (self._read_publication(path, deadline),)
        self._check(deadline)
        deadline.check("accepting the owned producer publication")
        return ProcessPublication(records, ended)

    def exited(self, deadline: Deadline) -> bool:
        """Observe retirement of the retained birth, never success of its work."""
        self._check(deadline)
        # Cleanup can prove an exact birth ended before startup ever became
        # ready. Keep that proof separate from permission to read live work.
        if self._retired_owner is not None:
            if not self.retired or self.process_owner != self._retired_owner:
                raise StaleObservation("process retirement proof names another allocation")
            return True
        if self.process_owner is None or not self.verified_live:
            raise StaleObservation("process exit requires its previously verified live owner")
        value = self.process_owner
        current = _process_status(self.guest, ProcessIdentity(value.pid, value.start_ticks),
                                  self.owner.process, deadline, verify_owner=False, allow_replaced=True)
        return current["status"] in {"gone", "replaced"}

    def terminate(self, deadline: Deadline) -> None:
        if self.foreground_shell is not None:
            self.retire_foreground(deadline)
            return
        if self._detached:
            raise StaleObservation("the process source transferred its custody to another case")
        if self.retired:
            return
        self._check(deadline)
        value = self.process_owner
        while value is None:
            deadline.check("acquiring the process owner for retirement")
            value = self.read_owner(deadline)
            if value is None:
                sleep_for(min(.05, deadline.remaining), lane=DelayLane.NAVIGATION,
                          clock=deadline.clock, deadline=deadline)
        result = _process_status(self.guest, ProcessIdentity(value.pid, value.start_ticks),
                                 self.owner.process, deadline, terminate=True,
                                 verify_owner=not self.verified_live)
        if result["status"] not in {"gone", "replaced"}:
            raise RuntimeError("process retirement did not prove the retained birth ended")
        self._retired_owner = value
        self.retired = True

    def _foreground_cleanup_owner(self):
        if self._detached or self.foreground_shell is None:
            raise StaleObservation("foreground retirement requires its original local allocation")
        # Broker replacement cannot revoke already admitted cleanup custody.
        # Guest reboot/restore still invalidates the old process namespace.
        self.owner.check(self.guest)
        if self.process_owner is None or not self.verified_live or self._foreground_admitted is None:
            raise RuntimeError("foreground process ownership is unresolved; the owned outer session or Guest must retire it")
        if self.process_owner != self._foreground_admitted:
            raise StaleObservation("foreground retirement no longer names its admitted original birth")
        return self.process_owner

    def await_foreground_reaped(self, deadline: Deadline) -> None:
        """Prove the declared childless foreground process disappeared after parent wait; never
        infers descendant cleanup or command success.
        """
        owner = self._foreground_cleanup_owner()
        while not self._foreground_reaped:
            self.owner.check(self.guest)
            states = native_process_status(self.guest, (ProcessIdentity(owner.pid, owner.start_ticks),),
                                           deadline=deadline, require_reaped=True)
            if states[0].state in {"gone", "replaced"}:
                self._foreground_reaped = True
                self._retired_owner = owner
                self.retired = True
                return
            if states[0].state != "live":
                raise RuntimeError("the original foreground child's reaping could not be observed")
            sleep_for(min(.05, deadline.remaining), lane=DelayLane.OBSERVATION,
                      clock=deadline.clock, deadline=deadline)

    def retire_foreground(self, deadline: Deadline) -> None:
        owner = self._foreground_cleanup_owner()
        if not self._foreground_reaped and not self._foreground_signal_attempted:
            self._foreground_signal_attempted = True
            _process_status(self.guest, ProcessIdentity(owner.pid, owner.start_ticks),
                            self.owner.process, deadline, terminate=True, verify_owner=False)
        self.await_foreground_reaped(deadline)


READ_PUBLICATION = r'''
import json, os, stat, sys
try:
    descriptor = os.open(sys.argv[1], os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW)
except FileNotFoundError:
    print(json.dumps({"present": False}))
else:
    with os.fdopen(descriptor, "rb") as stream:
        if not stat.S_ISREG(os.fstat(stream.fileno()).st_mode):
            raise ValueError("the producer publication is not a regular record")
        data = stream.read(65537)
    if len(data) > 65536:
        raise ValueError("the producer publication exceeded its bound")
    print(json.dumps({"present": True, "value": json.loads(data)}))
'''


HELD_EXEC = r'''
import json, os, stat, sys, time
request = json.loads(sys.argv[1])
def birth(pid):
    return int(open(f"/proc/{pid}/stat").read().rsplit(")", 1)[1].split()[19])
pid, parent = os.getpid(), os.getppid()
owner = dict(allocation=request["allocation"], pid=pid, start_ticks=birth(pid),
             parent_pid=parent, parent_start_ticks=birth(parent))
if request.get("foreground_shell") is not None:
    shell = request["foreground_shell"]
    parent_fields = open(f"/proc/{parent}/stat").read().rsplit(")", 1)[1].split()
    current_fields = open("/proc/self/stat").read().rsplit(")", 1)[1].split()
    assert (parent, owner["parent_start_ticks"], int(parent_fields[4])) == (
        shell["pid"], shell["start_ticks"], shell["tty"])
    assert int(current_fields[4]) == shell["tty"] and parent_fields[0] not in ("Z", "X", "x")
temporary = request["owner_path"] + ".pending"
descriptor = os.open(temporary, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_CLOEXEC, 0o600)
try:
    with os.fdopen(descriptor, "w") as stream:
        json.dump(owner, stream, separators=(",", ":"))
    os.link(temporary, request["owner_path"])
finally:
    os.unlink(temporary)
deadline = time.monotonic() + request["seconds"]
while True:
    if time.monotonic() >= deadline:
        raise TimeoutError("the owned process startup was not released")
    try:
        descriptor = os.open(request["release_path"], os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW | os.O_NONBLOCK)
    except FileNotFoundError:
        time.sleep(.02)
        continue
    with os.fdopen(descriptor, "rb") as stream:
        if not stat.S_ISREG(os.fstat(stream.fileno()).st_mode):
            raise RuntimeError("startup release is not a regular record")
        value = stream.read(33)
    if value != request["allocation"].encode("ascii"):
        raise RuntimeError("startup release belongs to another allocation")
    break
os.environ["SEEDDESK_PROCESS_ALLOCATION"] = request["allocation"]
os.execv(request["argv"][0], request["argv"])
'''


FOREGROUND_ADMISSION = r'''
import json, sys
from pathlib import Path
request = json.loads(sys.argv[1])
shell = request["shell"]
def sample(pid):
    fields = Path(f"/proc/{pid}/stat").read_text().rsplit(")", 1)[1].split()
    assert fields[0] not in ("Z", "X", "x")
    return tuple(int(fields[index]) for index in (1, 2, 4, 5, 19))
parent, child = sample(shell["pid"]), sample(request["pid"])
assert (parent[2], parent[4]) == (shell["tty"], shell["start_ticks"])
assert (child[0], child[2], child[4]) == (shell["pid"], shell["tty"], request["start_ticks"])
assert sample(shell["pid"]) == parent and sample(request["pid"]) == child
print(json.dumps({"foreground": child[1] == child[3] and child[1] != parent[1]}))
'''


READ_OWNER = r'''
import json, os, stat, sys
try:
    descriptor = os.open(sys.argv[1], os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW | os.O_NONBLOCK)
except FileNotFoundError:
    print(json.dumps({"present": False}))
else:
    with os.fdopen(descriptor, "rb") as stream:
        if not stat.S_ISREG(os.fstat(stream.fileno()).st_mode):
            raise RuntimeError("process owner is not a regular record")
        raw = stream.read(1025)
    if len(raw) > 1024:
        raise RuntimeError("process owner record exceeded its bound")
    print(json.dumps({"present": True, "owner": json.loads(raw)}))
'''


RELEASE = r'''
import os, sys
temporary = sys.argv[1] + ".pending"
descriptor = os.open(temporary, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_CLOEXEC, 0o600)
try:
    with os.fdopen(descriptor, "wb") as stream:
        stream.write(sys.argv[2].encode("ascii"))
    os.link(temporary, sys.argv[1])
finally:
    os.unlink(temporary)
'''
