"""
Runner-only reads and session lifecycle under the fixture transport, which refuses key/mouse input.
Reaches the guest only via guest.ssh reads, screendump frames, and controller launch/stop.
"""
from __future__ import annotations

import re
import shlex

from .application_operations import ApplicationObserver, ProcessIdentity
from .configuration import HOST_DESKTOP_ACTIVE_COMMAND, HOST_DESKTOP_STOP_MESSAGE
from .core import require
from .fixture_backend import GuestFixtureBackend, raise_cleanup_failures
from .mutator_session import launch_mutator_session
from .mutator_process import (
    mutator_guardian_pids,
    capture_mutator_session,
    wait_for_process_births_gone,
)
from .mutator_ui import verify_mutator_process_role_attribution
from .operation import operation_scope
from .optional_providers import ProviderInstallations
from .visual import (
    bar_clock_is_drawn,
    frames_differ_beyond_the_caret_and_clock,
    settle_frame,
)
from .visual_constants import ACTION_OUTCOME_TIMEOUT, TRUSTED_CONTROLLER_PATH


class GuestFocusedMutatorFixtures(GuestFixtureBackend):

    def __init__(self, guest, bridge, observations):
        self._init_backend(guest, bridge, observations)
        self._session_started = False
        self._session_id = None
        self._project_root = "/home/seedtest/SeedDesk"
        self._replacement_pending = False
        self._stop_dispatched = False
        self._forests = []
        self._retained_processes = set()
        self.providers = ProviderInstallations(guest)

    def remove_providers(self, *, deadline):
        self._token.check()
        with operation_scope(deadline, guest=self._guest):
            self.providers.hide()

    def launch_session(self, *, project_root, deadline):
        self._token.check()
        with operation_scope(deadline, guest=self._guest):
            # Mark the controller lifetime before the launch so a lost reply
            # still reaches retirement, exactly as the launch itself does.
            self._session_started = True
            self._project_root = project_root or "/home/seedtest/SeedDesk"
            launch_mutator_session(self._guest, project_root=project_root)
            self.adopt_session(deadline=deadline)

    def begin_replacement(self, *, project_root):
        """Retain possible acquisition before the fault controller can launch."""
        self._token.check()
        self._replacement_pending = True
        self._project_root = project_root
        self._session_started = True
        self._stop_dispatched = False

    def adopt_session(self, *, deadline):
        self._token.check()
        current = ApplicationObserver(self._guest).read(deadline)["session_id"]
        if self._replacement_pending and current == self._session_id:
            raise RuntimeError("the replacement controller left the original broker session active")
        self._session_id = current
        self._replacement_pending = False
        self._bridge.session_restarted()

    def settle_bar(self, *, deadline):
        self._token.check()
        with operation_scope(deadline, guest=self._guest):
            frame = settle_frame(
                self._guest,
                "mutator-bar-before",
                bar_clock_is_drawn,
                interval=0.25,
                deadline_seconds=min(ACTION_OUTCOME_TIMEOUT, deadline.remaining),
            )
            require(
                bar_clock_is_drawn(frame),
                "the bar of the focused Mutator layer's session never drew its clock",
                "inspect the generation bar composition and the broker's scanout",
                f"open {frame}",
            )
            return frame

    def settle_changed(self, previous, tag, *, deadline):
        """The next frame that differs from `previous` beyond caret and clock."""
        self._token.check()
        with operation_scope(deadline, guest=self._guest):
            frame = settle_frame(
                self._guest,
                tag,
                lambda current: frames_differ_beyond_the_caret_and_clock(current, previous),
                deadline_seconds=min(ACTION_OUTCOME_TIMEOUT, deadline.remaining),
            )
            require(
                frames_differ_beyond_the_caret_and_clock(frame, previous),
                "the focused Mutator layer drew no difference where one was expected",
                "inspect the Mutator's frames and the broker's scene composition",
                f"open {previous}; open {frame}",
            )
            return frame

    def verify_process_roles(self, *, deadline):
        self._token.check()
        with operation_scope(deadline, guest=self._guest):
            verify_mutator_process_role_attribution(self._guest)

    def retain_processes(self, processes):
        """Keep acquired births even if a later experiment or broker read fails."""
        self._token.check()
        if any(type(process) is not ProcessIdentity for process in processes):
            raise TypeError("focused Mutator custody requires exact process births")
        self._retained_processes.update(processes)

    def _capture_session(self, deadline):
        session = capture_mutator_session(
            self._guest, deadline=deadline, project_root=self._project_root,
        )
        if self._session_id is not None and session.session != self._session_id:
            raise RuntimeError("the captured Mutator forest belongs to another broker run")
        self._forests.append(session)
        return session

    def first_session(self, *, deadline):
        self._token.check()
        with operation_scope(deadline, guest=self._guest):
            return self._capture_session(deadline)

    def recovered_session(self, *, deadline):
        self._token.check()
        with operation_scope(deadline, guest=self._guest):
            return self._capture_session(deadline)

    def await_first_session_retired(self, processes, *, deadline):
        self._token.check()
        with operation_scope(deadline, guest=self._guest):
            require(processes.session != self._session_id,
                    "the fault launch did not establish a new broker session",
                    "finish the controller's replacement before checking the old forest",
                    "journalctl -t seeddesk -o cat")
            require(
                wait_for_process_births_gone(self._guest, processes.processes, deadline=deadline),
                "launching the fault bundle left the first session's original Mutator tree running",
                "make a launch retire and reap every process the previous session started",
                "ps -ef --forest; pgrep -af 'mutator|codex'",
            )

    def stop_session(self, *, deadline):
        self._token.check()
        with operation_scope(deadline, guest=self._guest):
            if self._stop_dispatched:
                raise RuntimeError("the controller stop was already dispatched; observe its result")
            observer = None
            if self._session_id is not None and not self._replacement_pending:
                observer = ApplicationObserver(self._guest)
                current = observer.read(deadline)["session_id"]
                if current != self._session_id:
                    raise RuntimeError("refusing to stop a broker run this fixture does not own")
            invocation = self._guest.ssh(
                "/opt/seeddesk/account-session show --property=InvocationID --value"
            ).stdout.strip()
            if re.fullmatch(r"[0-9a-f]{32}", invocation) is None:
                raise RuntimeError("the running session supplied no exact systemd invocation")
            if observer is not None:
                observer.read(deadline)
            self._stop_dispatched = True
            stopped = self._guest.ssh(
                'test "$(/opt/seeddesk/account-session show --property=InvocationID --value)" = '
                + shlex.quote(invocation) + f" && sudo {TRUSTED_CONTROLLER_PATH} stop", check=False,
            )
            require(
                stopped.returncode == 0 and HOST_DESKTOP_STOP_MESSAGE in stopped.stdout,
                "the focused Mutator layer could not stop the session it started: "
                f"{stopped.stdout} {stopped.stderr}",
                "inspect the controller's stop path",
                f"sudo {TRUSTED_CONTROLLER_PATH} stop",
            )
            self._require_stopped()
            self._session_started = False

    def _require_stopped(self):
        state = self._guest.ssh(
            "/opt/seeddesk/account-session show --property=ActiveState --value"
        ).stdout.strip()
        require(state == "inactive", "the focused Mutator session did not become inactive",
                "finish the controller's unit stop", "systemctl status seeddesk-login@seedtest.service")
        require(self._guest.ssh(HOST_DESKTOP_ACTIVE_COMMAND, check=False).returncode == 0,
                "stopping the focused Mutator session did not return to the launch VT",
                "complete the controller's selected-session return", "cat /sys/class/tty/tty0/active")

    def await_session_retired(self, processes, *, deadline):
        self._token.check()
        with operation_scope(deadline, guest=self._guest):
            gone = wait_for_process_births_gone(self._guest, processes.processes, deadline=deadline)
            require(
                gone and not mutator_guardian_pids(self._guest),
                "stopping the focused Mutator layer left an original process birth or guardian alive",
                "make a retired session take every program it launched with it and reap it",
                "ps -ef --forest; pgrep -af 'mutator|codex|claude|agent'",
            )

    def retire_dependents(self, *, deadline):
        """Use the independent cleanup budget even after an uncertain launch."""
        self._token.check()
        failures = []
        if self._session_started:
            try:
                census = deadline.cap(deadline.remaining / 3, dilate=False)
                with operation_scope(census, guest=self._guest):
                    snapshot = ApplicationObserver(self._guest).read(census)
                    if self._session_id is None or self._replacement_pending:
                        self._session_id = snapshot["session_id"]
                        self._replacement_pending = False
                    if any(launch["application_id"] == "mutator" for launch in snapshot["launches"]):
                        self._capture_session(census)
            except BaseException as error:
                failures.append(error)
            try:
                stop = deadline.cap(deadline.remaining / 2, dilate=False)
                with operation_scope(stop, guest=self._guest):
                    if self._stop_dispatched:
                        self._require_stopped()
                        self._session_started = False
                    else:
                        self.stop_session(deadline=stop)
            except BaseException as error:
                failures.append(error)
        processes = tuple(process for forest in self._forests for process in forest.processes)
        processes += tuple(sorted(self._retained_processes, key=lambda process: (process.pid, process.start_ticks)))
        try:
            if not wait_for_process_births_gone(self._guest, processes, deadline=deadline):
                raise RuntimeError("a retained Mutator forest did not retire during independent cleanup")
        except BaseException as error:
            failures.append(error)
        raise_cleanup_failures(failures, note_prefix="another Mutator cleanup failed: ")

    def restore_resources(self, *, deadline):
        self._check_not_retired("the focused Mutator fixture was already retired")
        self._token.check()
        with operation_scope(deadline, guest=self._guest):
            self.providers.restore(deadline=deadline)
        self._retired = True
