"""Own a disposable session and real launcher witnesses (graphical env, Path=, fresh-private-bus
D-Bus activation; startup policy is headless). Companion/observation processes have independent unit
custody; cleanup joins service retirement with login-scope observation and checks published original
leaf births (not full historical child reaping).
"""
from __future__ import annotations

from . import account_locations as locations

import json
import shlex
import uuid
from dataclasses import dataclass
from pathlib import Path

from .autostart_fixtures import AutostartSession
from .autostart_probe import valid_birth, validate_environment, validate_ready, validate_receipt, validate_snapshot
from .fixture_backend import (
    GuestFixtureBackend, capture_failure_diagnostics, raise_cleanup_failures, retire_owners, run_probe_once
)
from .launch import launch_command
from .installed_login_scope import InstalledLoginScope
from .installed_invocation import capture_installed_invocation
from .operation import operation_scope
from .scheduling import DelayLane, sleep_for
from .visual import settle_frame
from .visual_constants import DESKTOP_STATE_PATH, DESKTOP_STORE_SCHEMA, TRUSTED_CONTROLLER_PATH
import atomic_file


ROOT = "/home/seedtest/seeddesk-autostart-fixture"
CONFIG = "/home/seedtest/.config/autostart"

#: Both entries explicitly start separately. The activation witness's Exec
#: invokes the installed helper on that fresh bus; Separate itself deliberately
#: does not activate a D-Bus owner. Eligibility and duplicate policy are headless.
GENERATION = {"hidden_bars": [], "lock_after_seconds": 0,
              "autostart": {"000-seeddesk-environment.desktop": "separate",
                            "a.seeddesk.AutostartFixture.desktop": "separate"}}

# Executed only by the shared held guest-process owner. Its unit, rather than
# shell background jobs or pid files, owns this complete companion tree.
COMPANION_OWNER = '''
import os
from pathlib import Path
import signal
import subprocess
import sys
root, allocation, uid, gid = sys.argv[1:]
os.setgroups([])
os.setgid(int(gid))
os.setuid(int(uid))
def birth(pid):
    return {'pid': pid, 'start_ticks': int(Path(f'/proc/{pid}/stat').read_text().rsplit(')', 1)[1].split()[19])}
environment = {'HOME': '/home/seedtest', 'PATH': '/usr/bin:/bin',
               'XDG_RUNTIME_DIR': '/run/user/' + uid}
with open(root + '/companion.log', 'ab', buffering=0) as log:
    daemon = subprocess.Popen(['/usr/bin/dbus-daemon', '--session', '--nofork', '--nopidfile',
                               '--address=unix:path=' + root + '/bus', '--print-address=1'],
                              env=environment, stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, stderr=log)
    address = daemon.stdout.readline(4097).decode().strip()
    if not address.startswith('unix:path=' + root + '/bus,'):
        raise RuntimeError('companion daemon did not publish its own listening socket')
    companion = subprocess.Popen(['/usr/bin/python3', '-I', '-B', root + '/autostart_probe.py',
                                  'companion', root, allocation], stdin=subprocess.DEVNULL,
                                 stdout=log, stderr=log, env={**environment, 'DBUS_SESSION_BUS_ADDRESS': address,
                                                           'WAYLAND_DISPLAY': 'companion-fixture'})
    publish({'kind': 'companion_spawned', 'allocation': allocation, 'address': address,
             'daemon': birth(daemon.pid), 'companion': birth(companion.pid)})
    # The reader separately awaits the exported/name-owned service receipt.
    # This resource ends only when its owner retires the unit, not on a timer.
    while True:
        signal.pause()
'''


# A synchronous D-Bus observer may block independently of its SSH transport.
# The same shared unit owner retains it from before dispatch through reap.
SNAPSHOT_OWNER = '''
import os
import runpy
import sys
source, address, barrier, uid, gid = sys.argv[1:]
os.setgroups([])
os.setgid(int(gid))
os.setuid(int(uid))
probe = runpy.run_path(source)
publish(probe['snapshot'](address, barrier))
'''


@dataclass(frozen=True)
class _FixtureEntry:
    entry_id: str
    name: str
    command: str
    extra: str = ""

    def desktop_file(self) -> str:
        return f"[Desktop Entry]\nType=Application\nName={self.name}\nExec={self.command}\n{self.extra}"


FIXTURE_ENTRIES = (
    _FixtureEntry("000-seeddesk-environment.desktop", "Launch environment fixture",
                  f"/bin/sh {ROOT}/start.sh", f"Path={ROOT}\nNoDisplay=true\n"),
    _FixtureEntry("a.seeddesk.AutostartFixture.desktop", "Companion service fixture",
                  f"/bin/sh {ROOT}/activate.sh",
                  "DBusActivatable=true\n"),
)


class GuestAutostartFixtures(GuestFixtureBackend):

    def __init__(self, guest, bridge):
        self._init_backend(guest, bridge)
        self._session = None
        self._session_started = False
        self._state_backed_up = False
        self._files = []
        self._allocation = None
        self._root = None
        self._companion_owner = None
        self._observer_owners = []
        self._companion_retired = False
        self._companion_ready = None
        self._environment = None
        self._generation_written = False
        self._probe_written = False
        self._installed_invocation = None
        self._login_scope = None
        self._stop_dispatched = False
        self._retirement_failure = None


    def prepare(self, *, deadline):
        self._token.check()
        if self._allocation is not None or self._retired:
            raise RuntimeError("the autostart fixture is already allocated or retired")
        allocation = uuid.uuid4().hex
        self._allocation = allocation
        self._root = ROOT + "-" + allocation
        with operation_scope(deadline, guest=self._guest) as bound:
            uid = int(self._guest.ssh("id -u").stdout.strip())
            if uid <= 0:
                raise RuntimeError("the autostart fixture requires an ordinary desktop account")
            self._uid = uid
            self._gid = int(self._guest.ssh("id -g").stdout.strip())
            self._write_setup(bound, self._gid)
            self._session_started = True
            self._guest.ssh(launch_command(
                "/opt/seeddesk/seeddeskctl", "/opt/seeddesk/seeddesk",
                "/opt/seeddesk/seeddesk-desktop", self._guest.application_ids))
            self._installed_invocation = capture_installed_invocation(self._guest, deadline=bound)
            self._bridge.session_restarted()
        self._session = AutostartSession(allocation)
        return self._session

    def _put(self, path, text):
        self._guest.ssh(f"printf %s {shlex.quote(text)} > {shlex.quote(path)}")  # atomic-write: exempt every caller writes during setup, before the session that reads these files is launched

    def _write_setup(self, deadline, gid):
        guest = self._guest
        root = self._root
        backup = root + "/desktop.backup"
        services = "/home/seedtest/.local/share/dbus-1/services"
        service_file = services + "/a.seeddesk.AutostartFixture.service"
        guest.ssh((f"umask 077; mkdir -m 700 {shlex.quote(root)} && mkdir -p {CONFIG} && mkdir -p {locations.resolve('STATE_DIRECTORY')} && "
                  f"if test -f {DESKTOP_STATE_PATH}; then cp {DESKTOP_STATE_PATH} {shlex.quote(backup)}; fi"))
        self._state_backed_up = True
        self._put(root + "/autostart_probe.py", Path(__file__).with_name("autostart_probe.py").read_text())
        self._probe_written = True
        self._put(root + "/start.sh", "#!/bin/sh\nexec /usr/bin/python3 -I -B "
                  + shlex.quote(root + "/autostart_probe.py") + " environment "
                  + shlex.quote(root) + " " + shlex.quote(self._allocation) + "\n")
        # $PPID is the real autostart launch helper waiting in Launch::run; exec /proc/$PPID/exe
        # invokes that exact installed image on the inherited private bus in no-reuse activation
        # mode (normal D-Bus activation would reach the companion).
        activation = json.dumps({"command": [], "directory": None,
                                 "dbus_name": "a.seeddesk.AutostartFixture",
                                 "report": root + "/activation.report"})
        self._put(root + "/activate.sh", "#!/bin/sh\nexec /proc/$PPID/exe "
                  "--seeddesk-autostart-launch " + shlex.quote(activation) + "\n")
        for entry in FIXTURE_ENTRIES:
            path = f"{CONFIG}/{entry.entry_id}"
            guest.ssh("test ! -e " + shlex.quote(path))
            self._files.append(path)
            self._put(path, entry.desktop_file().replace(ROOT, root))
        # Retain the inert owner before its first possible dispatch. Its shared
        # registration protocol revokes late starts even after a lost SSH reply.
        from .guest_probe_process import GuestProbeProcess
        self._companion_owner = GuestProbeProcess(
            guest, None, COMPANION_OWNER, (root, self._allocation, str(self._uid), str(gid)))
        self._companion_owner.start(deadline=deadline)
        spawned = self._companion_owner.read(deadline=deadline)
        if (type(spawned) is not dict or spawned.get("kind") != "companion_spawned"
                or spawned.get("allocation") != self._allocation
                or not valid_birth(spawned.get("daemon")) or not valid_birth(spawned.get("companion"))
                or not spawned.get("address", "").startswith("unix:path=" + root + "/bus,")):
            raise RuntimeError("the companion owner returned another launch")
        self._companion_owner.acknowledge(deadline=deadline)
        self._companion_ready = self._await_receipt("companion", "ready", deadline)
        validate_ready(self._companion_ready, self._allocation, "companion")
        if (self._companion_ready["birth"] != spawned["companion"]
                or self._companion_ready["bus_address"] != spawned["address"]):
            raise RuntimeError("another companion process acquired the fixture name")
        guest.ssh(f"mkdir -p {services}")
        guest.ssh("test ! -e " + shlex.quote(service_file))
        self._files.append(service_file)
        # A fresh SeedDesk bus activates the service through this file, and the
        # daemon hands the program only what Exec says: the root has to travel
        # here too, or the activated instance dies before it can own the name.
        self._put(service_file,
                  f"[D-BUS Service]\nName=a.seeddesk.AutostartFixture\n"
                  f"Exec=/usr/bin/python3 -I -B {root}/autostart_probe.py primary {root} {self._allocation}\n")
        store = json.dumps({"schema": DESKTOP_STORE_SCHEMA, "displays": [], "generation": GENERATION})
        self._generation_written = True
        guest.ssh(f"printf %s {shlex.quote(store)} | tee {DESKTOP_STATE_PATH} >/dev/null")

    def require_session(self, session):
        self._require_session_of(session, AutostartSession, "this autostart session is not the live fixture allocation")

    def _probe(self, *args):
        return json.loads(self._guest.ssh(shlex.join(
            ("/usr/bin/python3", "-I", "-B", self._root + "/autostart_probe.py", *args))).stdout)

    def _remaining(self):
        value = self._probe("remaining", self._root, self._allocation)
        if type(value) is not list or len(value) > 3 or any(not valid_birth(item) for item in value):
            raise RuntimeError("autostart retirement omitted exact process evidence")
        return value

    def _await_receipt(self, role, phase, deadline):
        with operation_scope(deadline, guest=self._guest) as bound:
            while True:
                value = self._probe("read", self._root + f"/{role}.{phase}.json")
                if value is not None:
                    return validate_receipt(value, self._allocation, role, phase)
                failure = self._probe("read", self._root + f"/{role}.failed.json")
                if failure is not None:
                    validate_receipt(failure, self._allocation, role, "failed")
                    raise RuntimeError("the original autostart probe failed: " + failure.get("error", "unknown"))
                bound.check("the original autostart " + role + " " + phase)
                sleep_for(min(0.15, bound.remaining), lane=DelayLane.OBSERVATION, deadline=bound)

    def assert_environment(self, session, *, deadline):
        self.require_session(session)
        value = self._await_receipt("environment", "complete", deadline)
        self._environment = validate_environment(value, session.allocation, self._root, self._uid)

    def _observe_snapshot(self, role, original, barrier, deadline):
        from .guest_probe_process import GuestProbeProcess
        owner = GuestProbeProcess(self._guest, None, SNAPSHOT_OWNER,
                                  (self._root + "/autostart_probe.py", original["bus_address"],
                                   barrier, str(self._uid), str(self._gid)))
        self._observer_owners.append(owner)
        def accept(value):
            validate_snapshot(value, self._allocation, role, original, barrier, self._uid)
            return value
        return run_probe_once(owner, deadline, accept,
                              "the autostart observer published more than its original snapshot",
                              retire=False)

    def assert_activation(self, session, *, deadline):
        self.require_session(session)
        primary = self._await_receipt("primary", "ready", deadline)
        validate_ready(primary, session.allocation, "primary")
        activation = self._await_receipt("primary", "activation", deadline)
        validate_receipt(activation, session.allocation, "primary", "activation", expected_birth=primary["birth"])
        with operation_scope(deadline, guest=self._guest):
            for role, original in (("primary", primary), ("companion", self._companion_ready)):
                barrier = uuid.uuid4().hex
                snapshot = self._observe_snapshot(role, original, barrier, deadline)
                if role == "primary" and snapshot["calls"] != activation.get("calls"):
                    raise RuntimeError("the observation did not complete the original activation")
            if primary["bus_address"] == self._companion_ready["bus_address"]:
                raise RuntimeError("autostart reused the companion bus")


    def capture_failure(self, error, *, deadline):
        self._token.check()
        def capture_processes(diagnostics):
            state = self._guest.ssh(
                f"ls -l {shlex.quote(self._root or ROOT)} 2>&1; ps -u seedtest -o pid,ppid,stat,args; "
                "sudo journalctl -t seeddesk --no-pager -o cat | tail -c 32768", check=False)
            atomic_file.write_text(self._guest.work / "autostart-processes.txt",
                state.stdout[-65536:] + state.stderr[-8192:])
            diagnostics["processes"] = "autostart-processes.txt"
        capture_failure_diagnostics(
            self._guest, error, deadline,
            diagnostics_file="autostart-diagnostics.json",
            frame_prefix="autostart-failure",
            capture_frame=settle_frame,
            extra_steps=(("autostart fixture state unavailable", capture_processes),),
        )

    def _retire_observers(self, deadline):
        remaining = []
        failures = retire_owners(self._observer_owners, deadline, reserve=1, catch=Exception, failed_owners=remaining)
        self._observer_owners = remaining
        raise_cleanup_failures(failures, note_prefix="another autostart observer retirement failed: ")

    def retire_dependents(self, *, deadline):
        self._token.check()
        deadline.check("retiring autostart dependent resources")
        failures = []
        try:
            self._retire_observers(deadline)
        except Exception as error:
            failures.append(error)
        try:
            if self._companion_owner is not None and not self._companion_retired:
                self._companion_owner.retire(deadline=deadline)
                self._companion_retired = True
        except Exception as error:
            failures.append(error)
        raise_cleanup_failures(failures, note_prefix="another autostart dependent retirement failed: ")
        # The disposable broker remains available for the runner's native batch.

    def _stop_installed_session(self, deadline):
        if self._stop_dispatched:
            raise RuntimeError("the original installed stop cannot be replayed")
        failures = []
        admitted = stopped = False
        business = deadline.cap(deadline.remaining * 3 / 4, dilate=False)
        try:
            if self._installed_invocation is None:
                raise RuntimeError("autostart did not retain its original installed invocation")
            # Retain the inert observer before any fallible start. Unknown
            # admission still leaves stop and independent retirement required.
            self._login_scope = InstalledLoginScope(
                self._guest, self._installed_invocation, lifetime=deadline)
            self._login_scope.start(deadline=business.cap(business.remaining / 2, dilate=False))
            admitted = True
        except BaseException as error:
            failures.append(error)
        try:
            self._stop_dispatched = True
            with operation_scope(business, guest=self._guest):
                self._guest.ssh("sudo " + TRUSTED_CONTROLLER_PATH + " stop")
            stopped = True
            self._session_started = False
        except BaseException as error:
            failures.append(error)
        try:
            if admitted and stopped:
                self._login_scope.await_retired(deadline=business)
        except BaseException as error:
            failures.append(error)
        try:
            if self._login_scope is not None:
                self._login_scope.retire(deadline=deadline)
        except BaseException as error:
            failures.append(error)
        if failures:
            self._retirement_failure = failures[0]
            raise_cleanup_failures(failures, note_prefix="another installed-scope retirement failed: ")

    def restore_resources(self, *, deadline):
        self._check_not_retired("the autostart fixture was already retired")
        self._token.check()
        failures = []
        backup = (self._root or ROOT) + "/desktop.backup"
        if self._retirement_failure is not None:
            if self._login_scope is not None:
                try:
                    self._login_scope.retire(deadline=deadline)
                except BaseException as error:
                    self._retirement_failure.add_note("observer retirement still failed: " + str(error))
            raise self._retirement_failure
        with operation_scope(deadline, guest=self._guest):
            try:
                self._bridge.require_native_retired()
            except Exception as error:
                failures.append(error)
            try:
                self._retire_observers(deadline.cap(deadline.remaining / 4, dilate=False))
            except Exception as error:
                failures.append(error)
            try:
                if self._companion_owner is not None and not self._companion_retired:
                    # Reserve part of the independent cleanup budget for the
                    # installed session even if the companion's stop stalls.
                    self._companion_owner.retire(deadline=deadline.cap(deadline.remaining / 3, dilate=False))
                    self._companion_retired = True
            except Exception as error:
                failures.append(error)
            try:
                if self._session_started:
                    self._stop_installed_session(deadline.cap(deadline.remaining / 2, dilate=False))
            except Exception as error:
                failures.append(error)
            try:
                if self._probe_written:
                    # Re-read publications after stop: a startup racing the
                    # failure may have published after the last business read.
                    while self._remaining():
                        deadline.check("reaping the original autostart processes")
                        sleep_for(min(0.05, deadline.remaining), lane=DelayLane.OBSERVATION, deadline=deadline)
            except Exception as error:
                failures.append(error)
            if failures:
                # Retain scripts, service entries and the backup while any
                # original writer or process custody remains unproven.
                raise_cleanup_failures(failures, note_prefix="another autostart retirement failed: ")
            # Restore the desktop state before the tree that holds its backup goes.
            try:
                if self._state_backed_up and self._generation_written:
                    self._guest.ssh(
                        f"if test -f {shlex.quote(backup)}; then "
                        f"cp {shlex.quote(backup)} {DESKTOP_STATE_PATH}; "
                        f"else rm -f {DESKTOP_STATE_PATH}; fi")
            except Exception as error:
                failures.append(error)
            try:
                if self._files:
                    self._guest.ssh("rm -f " + " ".join(shlex.quote(p) for p in self._files))
                if self._root is not None and not failures:
                    self._guest.ssh(f"rm -rf {shlex.quote(self._root)}")
            except Exception as error:
                failures.append(error)
        raise_cleanup_failures(failures, note_prefix="another autostart retirement failed: ")
        self._retired = True
