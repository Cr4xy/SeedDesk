"""
Read-only observer of the original installed login scope during caller-owned stop/restart.
Joins original broker birth retirement with a fresh pinned-scope read (does not prove every
historical child reaped or cover spontaneous logout).
"""
from __future__ import annotations

from . import account_locations as locations

from contextlib import ExitStack
from dataclasses import dataclass
import errno
import inspect
import json
import os
from pathlib import Path, PurePosixPath
import re
import select
import shlex
import stat
import subprocess

from .operation import StaleObservation

LOGIN_SESSION_PATH = locations.resolve("LOGIN_SESSION_PATH")


def _installed_identity(invocation):
    value = {key: getattr(invocation, attribute) for key, attribute in (
        ("boot", "boot"), ("invocation", "invocation"), ("run", "run"),
        ("pid", "pid"), ("started", "started"), ("start_ticks", "birth"))}
    if (any(type(value[key]) is not str or not re.fullmatch(r"[0-9a-f]{32}", value[key])
            for key in ("boot", "invocation"))
            or type(value["run"]) is not str
            or not re.fullmatch(r"[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}", value["run"])
            or any(type(value[key]) is not int or value[key] <= 0
                   for key in ("pid", "started", "start_ticks"))
            or value["pid"] <= 1):
        raise ValueError("login-scope observation requires the original live installed invocation")
    return value


@dataclass(frozen=True)
class LoginScopeRetirement:
    boot: str
    invocation: str
    run: str
    creator: tuple[int, int]
    service_group: tuple[int, int]
    service_events: tuple[int, int]
    group: tuple[int, int]
    events: tuple[int, int]
    state: str


class InstalledLoginScope:
    """One pre-action admission and one observation; uncertainty never replays."""

    def __init__(self, guest, invocation, *, lifetime, _probe_factory=None):
        self.guest = guest
        self.installed = _installed_identity(invocation)
        self.token = guest.observation_authority.capture()
        self.started = self.attempted = self.retired = False
        self.failure = None
        self.ready = None
        self.result = None
        if _probe_factory is None:
            from .guest_probe_process import GuestProbeProcess
            _probe_factory = GuestProbeProcess
        # The probe deliberately outlives the original broker, in the same
        # Guest namespace. The common owner supplies its independent custody.
        self.probe = _probe_factory(guest, None, login_scope_source(),
                                    (json.dumps(self.installed), str(lifetime.remaining)), lifetime=lifetime)

    def _check(self, deadline):
        self.token.check()
        deadline.check("observing the original installed login scope")
        if self.failure is not None or self.retired:
            raise StaleObservation("the original login-scope observation is no longer usable")

    def _record(self, value, stage):
        identities = ("service_group", "service_events", "group", "events")
        keys = {"stage", "installed", *identities}
        if stage == "retired":
            keys |= {"creator_reaped", "scope_state", "service_state"}
        if (type(value) is not dict or set(value) != keys or value["stage"] != stage
                or type(value["installed"]) is not dict or value["installed"] != self.installed
                or any(type(value["installed"][key]) is not type(expected)
                       for key, expected in self.installed.items())
                or any(type(value[name]) is not list or len(value[name]) != 2
                       or any(type(number) is not int or number <= 0 for number in value[name])
                       for name in identities)):
            raise RuntimeError("the login-scope observer returned foreign or malformed evidence")
        if stage == "retired" and (
            value["creator_reaped"] is not True
            or type(value["scope_state"]) is not str or value["scope_state"] not in {"empty", "removed"}
            or type(value["service_state"]) is not str or value["service_state"] not in {"empty", "removed"}
            or any(value[name] != self.ready[name] for name in identities)
        ):
            raise RuntimeError("the original login scope has no exact terminal observation")
        return value

    def start(self, *, deadline):
        if self.started:
            raise StaleObservation("login-scope admission cannot be replayed")
        self.started = True
        try:
            self._check(deadline)
            self.probe.start(deadline=deadline)
            self.ready = self._record(self.probe.read(deadline=deadline), "ready")
            # Leave the ready record unacknowledged. The installed action must
            # happen before the payload begins its terminal observation.
        except BaseException as error:
            self.failure = error
            raise

    def await_retired(self, *, deadline):
        """Call after separately asserting the actual installed action result."""
        if not self.started or self.ready is None or self.attempted:
            raise StaleObservation("login-scope completion requires its unused original admission")
        self.attempted = True
        try:
            self._check(deadline)
            self.probe.acknowledge(deadline=deadline)
            value = self._record(self.probe.read(deadline=deadline), "retired")
            self.probe.acknowledge(deadline=deadline)
            if self.probe.read(deadline=deadline) is not None:
                raise RuntimeError("the login-scope observer omitted its terminal result")
            self.probe.acknowledge(deadline=deadline)
            self.probe.finish(deadline=deadline)
            self._check(deadline)
            self.result = LoginScopeRetirement(self.installed["boot"], self.installed["invocation"],
                self.installed["run"], (self.installed["pid"], self.installed["start_ticks"]),
                tuple(value["service_group"]), tuple(value["service_events"]),
                tuple(value["group"]), tuple(value["events"]), value["scope_state"])
            return self.result
        except BaseException as error:
            self.failure = error
            raise

    def retire(self, *, deadline):
        """Retire the observer even after failed admission or business expiry."""
        if not self.retired:
            self.token.check()
            self.probe.retire(deadline=deadline)
            self.retired = True


def _birth(pid):
    try:
        with open(f"/proc/{pid}/stat") as stream:
            value = stream.read(8193)
    except OSError as error:
        if error.errno in (errno.ENOENT, errno.ESRCH):
            return None
        raise
    if len(value) > 8192:
        raise RuntimeError("creator process record exceeded its bound")
    fields = value.rsplit(")", 1)[1].split()
    return int(fields[19]), fields[0]


def _scope_state(events):
    try:
        os.lseek(events, 0, os.SEEK_SET)
        value = os.read(events, 4097)
    except OSError as error:
        # Only valid on the already-admitted cgroup.events FD: kernfs returns ENODEV once
        # deactivated, which requires an empty cgroup with no live children.
        # Never treat pathname absence or other errnos as equivalent proof.
        if error.errno == errno.ENODEV:
            return "removed"
        raise
    if len(value) > 4096:
        raise RuntimeError("login-scope events exceeded their bound")
    pairs = [line.split() for line in value.decode("ascii").splitlines()]
    if (not pairs or any(len(pair) != 2 for pair in pairs)
            or len({pair[0] for pair in pairs}) != len(pairs)):
        raise RuntimeError("login-scope events are malformed")
    fields = dict(pairs)
    if fields.get("populated") not in {"0", "1"}:
        raise RuntimeError("login-scope population is unavailable")
    return "empty" if fields["populated"] == "0" else "populated"


def _creator_reaped(descriptor, pid, start_ticks):
    watcher = select.poll()
    watcher.register(descriptor, select.POLLIN)
    events = watcher.poll(0)
    if not events:
        return False
    if any(mask & (select.POLLERR | select.POLLNVAL) for _, mask in events):
        raise RuntimeError("the original creator descriptor became unavailable")
    current = _birth(pid)
    return current is None or current[0] != start_ticks


def _await_scope(creator_reaped, scope_state, remaining, pause):
    while True:
        remaining()
        # Empty while a creator remains is not terminal. Once this original
        # creator is gone, read the pinned scope anew, covering late members.
        if creator_reaped():
            state = scope_state()
            if state in {"empty", "removed"}:
                return state
            if state != "populated":
                raise RuntimeError("unknown login-scope population")
        pause(min(.05, remaining()))


def _installed_sample(remaining):
    properties = "InvocationID,Environment,ExecMainPID,ExecMainStartTimestampMonotonic,MainPID,ActiveState,ControlGroup"
    result = subprocess.run(["/opt/seeddesk/account-session", "show", "--property=" + properties],
                            check=True, capture_output=True, text=True, timeout=remaining())
    if len(result.stdout) > 32768:
        raise RuntimeError("installed invocation exceeded its observation bound")
    fields = dict(line.split("=", 1) for line in result.stdout.splitlines() if "=" in line)
    runs = [entry.split("=", 1)[1] for entry in shlex.split(fields.pop("Environment"))
            if entry.startswith("SEEDDESK_RUN_ID=")]
    if len(runs) != 1 or fields["ActiveState"] != "active":
        raise RuntimeError("the original installed creator is not active")
    pid = int(fields["ExecMainPID"])
    born = _birth(pid)
    if int(fields["MainPID"]) != pid or born is None or born[1] in {"Z", "X", "x"}:
        raise RuntimeError("the original installed creator is not live")
    group = PurePosixPath(fields["ControlGroup"])
    if str(group) != fields["ControlGroup"] or not group.is_absolute() or len(group.parts) < 2 or '..' in group.parts:
        raise RuntimeError("the original service has no exact control group")
    return ({"boot": Path("/proc/sys/kernel/random/boot_id").read_text().strip().replace("-", ""),
            "invocation": fields["InvocationID"], "run": runs[0], "pid": pid,
            "started": int(fields["ExecMainStartTimestampMonotonic"]), "start_ticks": born[0]}, group.parts[1:])


def _scope_record():
    descriptor = os.open(LOGIN_SESSION_PATH, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW)
    try:
        metadata = os.fstat(descriptor)
        value = os.read(descriptor, 4097)
        if not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != 0 or metadata.st_mode & 0o022 or len(value) > 4096:
            raise RuntimeError("installed login-scope record is unavailable")
        text = value.decode("ascii").strip()
        path = PurePosixPath(text)
        if (str(path) != text or path.parts[:4] != ("/", "sys", "fs", "cgroup")
                or len(path.parts) < 5 or ".." in path.parts
                or not re.fullmatch(r"session-[a-zA-Z0-9]+\.scope", path.name)):
            raise RuntimeError("installed login-scope record has no exact scope")
        return path.parts[4:], (metadata.st_dev, metadata.st_ino)
    finally:
        os.close(descriptor)


def _observe_scope(request, publish, *, clock):
    # The clock and its pause are passed in: the guest probe passes the `time`
    # module, a unit test its manual clock with a pause that changes the scope.
    end = clock.monotonic() + request["seconds"]

    def remaining():
        value = end - clock.monotonic()
        if value <= 0:
            raise TimeoutError("original login-scope observation expired")
        return value

    expected = request["installed"]
    with ExitStack() as descriptors:
        def own(descriptor):
            descriptors.callback(os.close, descriptor)
            return descriptor

        sample, service_parts = _installed_sample(remaining)
        if sample != expected:
            raise RuntimeError("the installed invocation changed before scope admission")
        parts, record = _scope_record()
        root = own(os.open("/sys/fs/cgroup", os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC | os.O_NOFOLLOW))
        def pin(components):
            directory = root
            for part in components:
                directory = own(os.open(part, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC | os.O_NOFOLLOW,
                                        dir_fd=directory))
            events = own(os.open("cgroup.events", os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW, dir_fd=directory))
            return directory, events
        group, events = pin(parts)
        service, service_events = pin(service_parts)
        creator = own(os.pidfd_open(expected["pid"]))
        held_descriptors = {"group": group, "events": events, "service_group": service,
                            "service_events": service_events}
        identities = {name: [os.fstat(descriptor).st_dev, os.fstat(descriptor).st_ino]
                      for name, descriptor in held_descriptors.items()}
        repinned = dict(zip(("group", "events", "service_group", "service_events"), (*pin(parts), *pin(service_parts))))
        if (_scope_record() != (parts, record) or _installed_sample(remaining) != (expected, service_parts)
                or any([os.fstat(descriptor).st_dev, os.fstat(descriptor).st_ino] != identities[name]
                       for name, descriptor in repinned.items())):
            raise RuntimeError("the installed scope changed during admission")
        if _scope_state(events) != "populated" or _scope_state(service_events) != "populated":
            raise RuntimeError("the live original login scope has no admitted members")
        held = {"installed": expected, **identities}
        publish({"stage": "ready", **held})
        # The caller completed the real controller transaction before ACK.
        # Wait for the original creator and a fresh empty pinned scope;
        # the original broker's disappearance alone cannot establish that.
        state = _await_scope(lambda: _creator_reaped(creator, expected["pid"], expected["start_ticks"]),
                             lambda: _scope_state(events), remaining, clock.sleep)
        if any([os.fstat(descriptor).st_dev, os.fstat(descriptor).st_ino] != identities[name]
               for name, descriptor in held_descriptors.items()):
            raise RuntimeError("the pinned login-scope identity changed")
        publish({"stage": "retired", **held, "creator_reaped": True, "scope_state": state,
                 "service_state": _scope_state(service_events)})


def login_scope_source():
    """Use these same decoders and causal loop in the actual owned guest probe."""
    source = "from contextlib import ExitStack\nimport errno, json, os, re, select, shlex, stat, subprocess, sys, time\n"
    source += "from pathlib import Path, PurePosixPath\n"
    source += f"LOGIN_SESSION_PATH = {LOGIN_SESSION_PATH!r}\n"
    for function in (_birth, _scope_state, _creator_reaped, _await_scope,
                     _installed_sample, _scope_record, _observe_scope):
        source += inspect.getsource(function) + "\n"
    return source + ("_observe_scope({'installed': json.loads(sys.argv[1]), 'seconds': float(sys.argv[2])}, publish,"
                     " clock=time)\n")
