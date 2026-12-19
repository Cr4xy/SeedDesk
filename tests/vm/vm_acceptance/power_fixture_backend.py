"""Runner-only owner of the disposable power fixture (private-bus logind/UPower oracle,
desktop-state backup, fault session, screencast), retiring each on an independent bounded budget
even on failure. Physical input (VT chord, menu launch, screencast approval) is refused at this
transport boundary and lives in `power_experiments`.
"""
from __future__ import annotations

from . import account_locations as locations

import json
import shlex
from pathlib import Path
import uuid

from .application_operations import ProcessIdentity
from .fixture_backend import (
    GuestFixtureBackend, await_value, capture_failure_notes, raise_cleanup_failures, run_cleanup_steps
)
from .guest_probe_process import GuestProbeProcess
from .journal import journal_snapshot, wait_for_journal
from .launch import launch_command
from .native_processes import native_process_status
from .operation import StaleObservation, operation_scope
from .portals import (
    application_bus_address, await_portal_client, begin_approved_screencast,
    prepare_portal_stream_teardown,
)
from .portal_stream import StreamObservations
from .power_fixtures import PowerCapture, PowerFrame, PowerSession
from .power_source import BUS_SOURCE, ORACLE_SOURCE, PowerService, has_event, power_boundaries
from .scheduling import sleep_for
from .visual import ppm_color_count, settle_frame
from .visual_constants import (
    DESKTOP_STATE_PATH, DESKTOP_STORE_SCHEMA, LOCK_CURTAIN_COLOR, MENU_BAR_COLOR,
    SEEDTERM_PROCESS_PATTERN, TRUSTED_CONTROLLER_PATH,
)
import atomic_file
import private_directories


# Oracle bus lives under `/var/tmp` because the broker sees a private `/tmp` while `/var/tmp` is
# shared across views. Only the fault build reads `DROPIN`; each preparation gets its own root.
ROOT = "/var/tmp/seeddesk-power-fixture"
DROPIN = "/home/seedtest/.local/share/seeddesk/runtime/vm-launch-settings.json"

_BIRTH = """import json, pathlib, sys
pid = int(sys.argv[1])
raw = pathlib.Path('/proc', str(pid), 'stat').read_text()
print(json.dumps({'pid': pid, 'start_ticks': int(raw[raw.rfind(')') + 2:].split()[19])}))
"""

_BACKUP = """import json, pathlib, shutil, sys
source, backup = map(pathlib.Path, sys.argv[1:])
present = source.exists()
if present:
    shutil.copy2(source, backup)
marker = pathlib.Path(str(backup) + '.ready')
temporary = pathlib.Path(str(marker) + '.new')
temporary.write_text(json.dumps(present))
temporary.replace(marker)
"""

_RESTORE = """import json, pathlib, shutil, sys
target, backup = map(pathlib.Path, sys.argv[1:])
marker = pathlib.Path(str(backup) + '.ready')
if marker.exists():
    present = json.loads(marker.read_text())
    if type(present) is not bool:
        raise RuntimeError('invalid power backup marker')
    if present:
        shutil.copy2(backup, target)
    else:
        target.unlink(missing_ok=True)
    marker.unlink()
"""

_FRAME_SPECS = {
    PowerFrame.MENU_BAR: (MENU_BAR_COLOR, 5000),
    PowerFrame.LOCK_CURTAIN: (LOCK_CURTAIN_COLOR, 100000),
}

# The generation the setup installs: every automatic idle deadline is disabled so
# the long capture scenario never races an automatic blank.
_BASE_GENERATION = {
    "hidden_bars": [], "pinned": [], "full_window_buttons": False, "lock_after_seconds": 0,
    "power": {"blank_battery_seconds": 0, "off_battery_seconds": 0,
              "blank_ac_seconds": 0, "off_ac_seconds": 0},
}


class GuestPowerFixtures(GuestFixtureBackend):
    """The runner owns this backend; ordinary code receives its finite Protocol."""

    def __init__(self, guest, bridge, observations, executor, receivers):
        self._init_backend(guest, bridge, observations, executor, receivers)
        self._session = None
        self._service = None
        self._generation = None
        self._processes = []
        self._backups = []
        self._broker = None
        self._broker_session = None
        self._sleep_cycle = None
        self._terminal_bus = None
        self._uid = None
        self._captures = {}
        self._session_started = False
        self._frame_index = 0


    def prepare(self, *, deadline) -> PowerSession:
        self._token.check()
        if self._session is not None or self._retired:
            raise RuntimeError("the power fixture is already allocated or retired")
        fixture = (Path(__file__).resolve().parents[1] / "power_service_fixture.py").read_text()
        with operation_scope(deadline, guest=self._guest) as bound:
            uid = int(self._guest.ssh("id -u seedtest").stdout.strip())
            if uid <= 0:
                raise RuntimeError("the power fixture requires an ordinary desktop account")
            allocation = uuid.uuid4().hex
            session = PowerSession(allocation, ROOT + "-" + allocation, uid)
            root = session.root
            # Arm every owner before dispatch. A lost SSH reply still leaves
            # the unique process owner or backup marker available to retirement.
            self._session = session
            self._service = PowerService(self._guest, session)
            self._guest.ssh(
                f"mkdir {root} && printf %s {shlex.quote(fixture)} > {root}/service.py")  # atomic-write: exempt run only by the oracle started after this ssh returned
            self._start_process("bus", BUS_SOURCE, bound)
            self._start_process("oracle", ORACLE_SOURCE, bound)
            ready = self._service.snapshot(bound)
            if not has_event(ready.events, "ready") or ready.command != 0:
                raise RuntimeError("the new power oracle did not acknowledge startup")
            dropin = json.dumps({"power_bus": root + "/bus"})
            self._guest.ssh(
                locations.expand(private_directories.private_directory_command("@STATE_DIRECTORY@")))
            for target, name in ((DROPIN, "power-dropin"), (DESKTOP_STATE_PATH, "desktop-state")):
                backup = root + "/" + name + ".backup"
                self._backups.append((target, backup))
                self._guest.ssh("python3 -c " + shlex.quote(_BACKUP) + " "
                                + shlex.join([target, backup]))
            self._guest.ssh(f"printf %s {shlex.quote(dropin)} | (umask 077; tee {DROPIN}.new) >/dev/null && mv {DROPIN}.new {DROPIN}")
            self._generation = json.loads(json.dumps(_BASE_GENERATION))
            self._write_store(self._generation)
            self._launch_session(bound)
        return session

    def _start_process(self, name, source, deadline):
        deadline.check("starting an owned power process")
        owner = GuestProbeProcess(self._guest, None, source,
                                  (self._session.root, self._session.allocation))
        self._processes.append(owner)
        owner.start(deadline=deadline)
        record = owner.read(deadline=deadline)
        if record != {"ready": name, "allocation": self._session.allocation}:
            raise StaleObservation("the power process acknowledged another allocation or role")
        owner.acknowledge(deadline=deadline)

    def _write_store(self, generation) -> None:
        store = json.dumps({"schema": DESKTOP_STORE_SCHEMA, "displays": [], "generation": generation})
        self._guest.ssh(f"printf %s {shlex.quote(store)} | tee {DESKTOP_STATE_PATH} >/dev/null")

    def _launch_session(self, deadline) -> None:
        deadline.check("launching the fault power session")
        self._session_started = True
        self._guest.ssh(launch_command(
            "/opt/seeddesk/seeddeskctl-fault", "/opt/seeddesk/seeddesk-fault",
            "/opt/seeddesk/seeddesk-desktop-fault", self._guest.application_ids))
        self._bridge.session_restarted()
        pid = self._guest.ssh("sudo /opt/seeddesk/account-session show --property=MainPID --value").stdout.strip()
        if not pid.isascii() or not pid.isdecimal() or int(pid) <= 0:
            raise RuntimeError("the fault power session has no live broker identity")
        birth = json.loads(self._guest.ssh("sudo python3 -c " + shlex.quote(_BIRTH)
                                          + " " + pid).stdout)
        self._broker = ProcessIdentity(birth["pid"], birth["start_ticks"])
        self._broker_session = self._guest.observe_desktop()["session_id"]

    def _same_broker(self, deadline):
        status, = native_process_status(self._guest, (self._broker,), deadline=deadline, terminate=False)
        if (status.state != "live"
                or self._guest.observe_desktop()["session_id"] != self._broker_session):
            raise StaleObservation("the power operation outlived its broker session")


    def require_session(self, session):
        self._require_session_of(
            session, PowerSession, "this power session is not the live fixture allocation",
            extra_missing=self._service is None,
        )
        return self._service

    def _live(self):
        self._token.check()
        if self._session is None or self._service is None or self._retired:
            raise StaleObservation("the power fixture is not an active allocation")
        return self._service

    def _await_state(self, service, deadline, label, predicate):
        """Read current descriptor custody; never infer it from old events."""
        return await_value(
            deadline, label,
            lambda: state if predicate(state := service.snapshot(deadline)) else None,
            interval=0.2, check_after=False, cap_interval=True, sleep=sleep_for,
        )

    def _drive_sleep(self, service, deadline, *, preparing):
        command = service.control(deadline, command="prepare-external" if preparing else "resume-external")
        state = self._await_state(service, deadline, "the power command acknowledgement",
                                  lambda state: state.command == command)
        if (state.preparing is not preparing or not has_event(state.events,
                "prepare" if preparing else "resume", command=command)):
            raise RuntimeError("the acknowledged power command produced the wrong sleep phase")
        return command

    def _await_journal(self, baseline, predicate, deadline, label):
        _, matched = wait_for_journal(self._guest, baseline,
                                      lambda log: predicate(log[len(baseline):]), deadline.remaining)
        if not matched:
            raise RuntimeError(label)

    def _await_boundary(self, baseline, epoch, *, preparing, deadline):
        result = None
        def completed(text):
            nonlocal result
            for fields in power_boundaries(text, pid=self._broker.pid):
                if (fields["epoch"] == epoch and fields.get("preparing") is preparing
                        and fields.get("resumed") is (not preparing)):
                    result = fields
                    return True
            return False
        self._await_journal(baseline, completed, deadline,
                            "the broker never completed this power boundary on real KMS")
        if result is None or result.get("secured") is not True:
            raise RuntimeError("the broker completed this power boundary without securing real KMS")


    def display_settled(self, session, frame: PowerFrame, name: str, deadline) -> None:
        self.require_session(session)
        self._settle(name, frame, deadline)
        self._same_broker(deadline)

    def record_terminal(self, session, *, deadline) -> None:
        self.require_session(session)
        with operation_scope(deadline, guest=self._guest):
            terminal = self._guest.ssh(
                f"pgrep -n -U seedtest -f {shlex.quote(SEEDTERM_PROCESS_PATTERN)}").stdout.strip()
            if not terminal.isdecimal():
                raise RuntimeError("SeedTerm did not start from the desktop menu")
            self._terminal_bus = application_bus_address(self._guest, SEEDTERM_PROCESS_PATTERN)
            self._uid = self._guest.ssh("id -u seedtest").stdout.strip()

    def begin_capture(self, session, *, deadline) -> PowerCapture:
        self.require_session(session)
        if self._terminal_bus is None or self._uid is None:
            raise RuntimeError("the screencast needs the launched terminal's bus and account")
        with operation_scope(deadline, guest=self._guest) as bound:
            self._same_broker(bound)
            client, streaming = begin_approved_screencast(
                self._guest, self._uid, self._terminal_bus, name="power-before-sleep",
                accept_transport_close=True, require_changing_pixels=False)
            frames = streaming.get("frames")
            if type(frames) is not int or frames <= 0:
                raise RuntimeError("the pre-sleep capture delivered no frames")
            observations = client.setdefault("stream_observations", StreamObservations())
            identity = observations.require_identity(streaming)
            producer = identity.producer
            draining = prepare_portal_stream_teardown(self._guest, client)
            if (draining.get("phase") != "streaming" or draining.get("draining") is not True
                    or (draining.get("pid"), draining.get("start_ticks"))
                    != (producer.pid, producer.start_ticks)
                    or type(draining.get("frames")) is not int or draining["frames"] < frames):
                raise RuntimeError("the pre-sleep capture did not retain its live consumer")
            if observations.require_identity(draining) != identity:
                raise StaleObservation("the draining capture changed its approved stream identity")
            status, = native_process_status(self._guest, (producer,), deadline=bound, terminate=False)
            if status.state != "live":
                raise RuntimeError("the pre-sleep capture producer was not alive")
            capture = PowerCapture(client["state"], draining["frames"])
            self._captures[client["state"]] = (client, identity, capture)
            self._same_broker(bound)
            return capture


    def await_inhibit(self, session, *, deadline) -> None:
        service = self.require_session(session)
        with operation_scope(deadline, guest=self._guest) as bound:
            self._await_state(service, bound, "the broker's held sleep-delay descriptor",
                              lambda state: state.sleep_delay() is not None and not state.preparing)
            self._same_broker(bound)

    def _settle(self, name, frame, deadline) -> None:
        color, threshold = _FRAME_SPECS[frame]
        self._frame_index += 1
        label = f"{name}-{self._frame_index}"
        result = settle_frame(self._guest, label,
                              lambda path: ppm_color_count(path, color, tolerance=2) > threshold,
                              deadline_seconds=deadline.remaining)
        if ppm_color_count(result, color, tolerance=2) <= threshold:
            raise RuntimeError(f"the session never painted the {frame.value} state")

    def await_frame(self, session, frame: PowerFrame, *, deadline) -> None:
        self.require_session(session)
        with operation_scope(deadline, guest=self._guest) as bound:
            self._settle(f"power-{frame.value}", frame, bound)
            self._same_broker(bound)

    def begin_external_sleep(self, session, *, deadline) -> None:
        """Prepares an external sleep and proves real KMS scanout was cleared: the secured journal
        boundary is logged only after every connector's scanout clears (delay-release ordering
        itself is tested in headless `power.rs`).
        """
        service = self.require_session(session)
        with operation_scope(deadline, guest=self._guest) as bound:
            self._same_broker(bound)
            if self._sleep_cycle is not None:
                raise RuntimeError("the previous external sleep has not resumed")
            state = service.snapshot(bound)
            initial = state.sleep_delay()
            if initial is None or state.preparing:
                raise RuntimeError("no delay inhibitor was held before the external sleep")
            baseline = journal_snapshot(self._guest)
            epochs = [entry["epoch"] for entry in power_boundaries(baseline, pid=self._broker.pid)]
            epoch = max(epochs, default=0) + 1
            command = self._drive_sleep(service, bound, preparing=True)
            self._await_boundary(baseline, epoch, preparing=True, deadline=bound)
            # The native test proves ordering while its clear is unfinished.
            # This wait only keeps the fixture honest: real logind cannot
            # finish sleeping and announce resume before its delay ends.
            self._await_state(service, bound, "the released sleep-delay descriptor",
                lambda state: state.command == command and state.preparing
                and state.sleep_delay() is None and has_event(state.events, "released",
                    serial=initial, what="sleep", mode="delay", command=command))
            self._same_broker(bound)
            self._sleep_cycle = (epoch, initial)

    def resume_external(self, session, *, deadline) -> None:
        service = self.require_session(session)
        with operation_scope(deadline, guest=self._guest) as bound:
            self._same_broker(bound)
            if self._sleep_cycle is None:
                raise RuntimeError("the fixture has no completed preparation to resume")
            epoch, initial = self._sleep_cycle
            baseline = journal_snapshot(self._guest)
            command = self._drive_sleep(service, bound, preparing=False)
            self._await_state(service, bound, "the acknowledged resume and new sleep delay",
                lambda state: state.command == command and not state.preparing
                and has_event(state.events, "resume", command=command)
                and state.sleep_delay() is not None and state.sleep_delay() > initial)
            self._await_boundary(baseline, epoch, preparing=False, deadline=bound)
            self._same_broker(bound)
            self._sleep_cycle = None

    def capture_frozen(self, capture, *, deadline) -> None:
        self._live()
        if type(capture) is not PowerCapture or capture.state not in self._captures:
            raise StaleObservation("this capture was not begun by the power fixture")
        client, identity, owned_capture = self._captures[capture.state]
        producer = identity.producer
        if capture != owned_capture:
            raise StaleObservation("the retained capture frame witness changed")

        def closed_successfully(state):
            return (type(state) is dict and state.get("phase") == "closed"
                    and state.get("closed") is True)

        def completed_frames(state):
            if not closed_successfully(state):
                raise RuntimeError("the protected capture client did not close successfully")
            if (state.get("pid"), state.get("start_ticks")) != (producer.pid, producer.start_ticks):
                raise StaleObservation("the protected capture changed its producer birth")
            frames = state.get("frames")
            if type(frames) is not int or frames < capture.frames:
                raise RuntimeError("the protected capture lost its delivered frame witness")
            try:
                current = client["stream_observations"].require_identity(state)
            except ValueError as error:
                raise RuntimeError("the protected capture lost its stream or frame witness") from error
            if current != identity:
                raise StaleObservation("the protected capture changed its approved stream identity")
            return frames

        with operation_scope(deadline, guest=self._guest) as bound:
            closed = await_portal_client(self._guest, client, closed_successfully,
                "the protected capture client reporting successful closure", timeout=bound.remaining)
            frames = completed_frames(closed)
            # Closed is published before media teardown. Observe the exact
            # producer's exit before accepting a final, immutable frame count.
            def producer_exited():
                status, = native_process_status(self._guest, (producer,), deadline=bound, terminate=False)
                if status.state in {"gone", "replaced"}:
                    return True
                if status.state != "live":
                    raise RuntimeError("the protected capture producer exit could not be observed")
                return None
            await_value(bound, "the protected capture producer finishing", producer_exited,
                        interval=0.2, check_after=False, cap_interval=True, sleep=sleep_for)
            # The streaming observer may still cache Closed while teardown
            # has published Failed. Read the finished producer's file anew.
            final = json.loads(self._guest.ssh("cat " + shlex.quote(client["state"])).stdout)
            if completed_frames(final) != frames:
                raise RuntimeError("the protected capture continued after its closure receipt")
            self._same_broker(bound)


    def capture_failure(self, error, *, deadline) -> None:
        self._token.check()
        def capture_oracle():
            if self._service is not None:
                state, log = self._service.collect_diagnostics(deadline)
                atomic_file.write_text(self._guest.work / "power-failure-service-state.json", state)
                atomic_file.write_text(self._guest.work / "power-failure-service.log", log)
        with operation_scope(deadline, guest=self._guest):
            capture_failure_notes(error, (
                ("power oracle state unavailable", capture_oracle),
                ("power failure frame unavailable", lambda: settle_frame(
                    self._guest, "power-failure-before-cleanup", lambda _: True,
                    deadline_seconds=min(2.0, deadline.remaining))),
            ))


    def retire_dependents(self, *, deadline) -> None:
        self._token.check()
        deadline.check("retiring power dependent resources")
        # The disposable session's broker stays available until native launches
        # are retired by the runner; nothing dependent to end first here.

    def restore_resources(self, *, deadline) -> None:
        self._check_not_retired("the power fixture was already retired")
        self._token.check()
        operations = []

        def collect(bound):
            # Retain the independent descriptor oracle beside the ordinary frames
            # and journals, including on assertion failure.
            try:
                if self._service is not None:
                    state, log = self._service.collect_diagnostics(bound)
                    atomic_file.write_text(self._guest.work / "power-service-state.json", state)
                    atomic_file.write_text(self._guest.work / "power-service.log", log)
            except Exception as error:
                atomic_file.write_text(self._guest.work / "power-service-collection.txt", str(error))

        def stop_session(_bound):
            if self._session_started:
                self._guest.ssh_ending_session(f"sudo {TRUSTED_CONTROLLER_PATH} stop")
                self._session_started = False

        operations.extend((collect, stop_session))
        # Each independent resource gets its own share of the runner's fresh
        # restoration budget. A broken oracle cannot spend the bus's budget,
        # and a missing backup marker never deletes an untouched original.
        for owner in reversed(self._processes):
            operations.append(lambda bound, owner=owner: owner.retire(deadline=bound))
        for target, backup in self._backups:
            operations.append(lambda _bound, target=target, backup=backup:
                self._guest.ssh("python3 -c " + shlex.quote(_RESTORE)
                                + " " + shlex.join([target, backup])))
        if self._backups:
            operations.append(lambda _bound: self._guest.ssh("sudo systemctl daemon-reload"))
        def scoped(operation):
            def run(bound):
                with operation_scope(bound, guest=self._guest):
                    bound.check("restoring an independently owned power resource")
                    operation(bound)
            return run
        failures = run_cleanup_steps([scoped(op) for op in operations], deadline)
        raise_cleanup_failures(failures, note_prefix="another power retirement failed: ")
        self._retired = True
