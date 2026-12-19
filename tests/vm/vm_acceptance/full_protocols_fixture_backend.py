"""
Runner-only owner of full-mode protocol fixtures; lends only ProtocolsFixtures and declared
experiments, without signaling the original terminal at success boundaries (transferred to the
continuity pool).
Network checks open and close a Task Manager window before scene checks while its background
recorder remains in the shared session.
"""
from __future__ import annotations
from .protocol_spawner_fixture_methods import ProtocolSpawnerFixtureBackend
from .protocol_x11_fixture_methods import ProtocolX11FixtureBackend
from .protocol_scene_fixture_methods import ProtocolSceneFixtureBackend

from .application_operations import ApplicationObserver
from .core import require
from .fixture_backend import GuestFixtureBackend, capture_failure_diagnostics, raise_cleanup_failures
from .interactive import semantic_ui_inventory
from .journal import journal_snapshot, wait_for_journal
from .mutator_ui import verify_canonical_desktop_observation
from .operation import StaleObservation, operation_scope
from .terminal import launch_seedterm_from_desktop_menu
from .ui_outcomes import WindowRef
from .visual import ppm_summary, settle_frame
from .visual_constants import SEEDTERM_APPLICATION_ID, SEEDTERM_PROCESS_PATTERN


class GuestProtocolsFixtures(ProtocolSceneFixtureBackend, ProtocolX11FixtureBackend, ProtocolSpawnerFixtureBackend, GuestFixtureBackend):

    def __init__(self, guest, bridge):
        self._init_backend(guest, bridge)
        self._terminal_log = None
        self._terminal_launch_baseline = None
        self._terminal_launch_attempted = False
        self._original_terminal = None
        self._terminal_observer = ApplicationObserver(guest)
        self._foreground_xlogo = None
        self._initial_observation = None
        self._spawn_probe = None
        self._color_picker = None
        self._network_observer = None


    def original_terminal(self, *, deadline):
        self._token.check()
        if self._retired or self._original_terminal is None:
            raise RuntimeError("the original terminal has no live acquired fixture")
        with operation_scope(deadline, guest=self._guest) as bound:
            self._bridge.require_native(self._original_terminal.instance, bound)
            if self._terminal_observer.refresh(self._original_terminal.instance, bound) is None:
                raise StaleObservation("the original terminal is no longer mapped")
        return self._original_terminal


    def record_canonical_observation(self, *, deadline):
        """The installed controller's observation names the terminal launch's live process."""
        with operation_scope(deadline, guest=self._guest):
            self._initial_observation = verify_canonical_desktop_observation(self._guest)

    def tray_bus_reachable(self, *, deadline):
        """
        Proves the desktop started a tray host, the launched app's session bus opened in the
        expected dir, and the shell connected/authenticated.
        No app needs to publish an icon; reaching the bus proves one would be seen.
        """
        with operation_scope(deadline, guest=self._guest) as bound:
            tray_log, _ = wait_for_journal(
                self._guest,
                journal_snapshot(self._guest, synchronized=False),
                lambda log: "tray_bus_joined" in log,
                bound.remaining,
            )
            require(
                "tray_host_started" in tray_log,
                "the desktop never started the tray host that reads programs' status icons",
                "prepare the session bus directory under the session's runtime directory",
                "journalctl -t seeddesk -o cat | grep -E 'tray_host|session_bus'",
            )
            bus_directory = self._guest.ssh(
                "sudo ls /run/user/$(id -u seedtest)/seeddesk/bus", check=False
            )
            # One round of this layer costs half an hour and an empty bus dir hides the cause, so
            # failures dump runtime root, env, and socket state to distinguish missing desktop
            # config, missing launch bus env, or wrong socket path.
            bus_state = (
                self._guest.ssh(
                    "uid=$(id -u seedtest);"
                    " echo '# seeddesk runtime root'; sudo ls -la /run/user/$uid/seeddesk 2>&1;"
                    " echo '# bus directory'; sudo ls -la /run/user/$uid/seeddesk/bus 2>&1;"
                    " echo '# bus configuration'; sudo cat /run/user/$uid/seeddesk/accepted-services/bus.conf 2>&1;"
                    " echo '# dbus command lines'; ps -U seedtest -o pid=,args= | grep -F dbus | head;"
                    " echo '# terminal environment';"
                    " sudo tr '\\0' '\\n'"
                    f" < /proc/$(pgrep -u seedtest -f '{SEEDTERM_PROCESS_PATTERN}' | head -1)/environ"
                    " | grep -E 'DBUS|XDG_RUNTIME|WAYLAND_DISPLAY|^DISPLAY' 2>&1;"
                    " echo '# launch tree'; ps -U seedtest -o pid=,ppid=,args= | head -30",
                    check=False,
                ).stdout
                if bus_directory.returncode != 0 or not bus_directory.stdout.split()
                else ""
            )
            require(
                bus_directory.returncode == 0 and bus_directory.stdout.split(),
                "the launched program's session bus opened no socket where the desktop"
                f" watches:\n{bus_state}",
                "pass the desktop's bus configuration to the session bus holder in front of every launched program",
                "ls -l /run/user/$(id -u seedtest)/seeddesk/bus; cat /run/user/$(id -u seedtest)/seeddesk/accepted-services/bus.conf",
            )
            require(
                "tray_bus_joined" in tray_log,
                "the desktop never joined the session bus of the program it launched",
                "connect and authenticate to every socket in the desktop's own bus directory",
                "journalctl -t seeddesk -o cat | grep tray_bus",
            )

    def terminal_scanout(self, dark, *, deadline):
        """The mapped terminal darkened its own scanout below the empty-desktop level."""
        with operation_scope(deadline, guest=self._guest) as bound:
            terminal = settle_frame(
                self._guest,
                "terminal",
                lambda frame: ppm_summary(frame)[1] < dark,
                deadline_seconds=bound.remaining,
            )
            _, terminal_dark, _ = ppm_summary(terminal)
            require(terminal_dark < dark, "mapped terminal did not alter scanout",
                    "inspect the retained terminal screenshot", f"open {terminal}")


    def launch_original_terminal(self, *, deadline, started_before):
        """Own startup and native lineage before the existing folder-menu trigger."""
        self._token.check()
        if self._retired or self._terminal_launch_attempted:
            raise RuntimeError("the original terminal launch was already attempted or retired")
        self._terminal_launch_attempted = True
        self._terminal_launch_baseline = started_before
        with operation_scope(deadline, guest=self._guest) as bound:
            with self._bridge.terminal_entry(deadline=bound) as startup:
                launch = self._bridge.native_launch(SEEDTERM_APPLICATION_ID, bound)
                launch.dispatching()
                # Keep Open Terminal Here, its selected directory, its original
                # cwd receipt and its return to the session home unchanged.
                launch_seedterm_from_desktop_menu(self._guest)
                instance = launch.await_instance(deadline=bound, require_window=True)
                terminal = WindowRef(self._bridge.await_keyboard_on_arrival(WindowRef(instance), bound))
                startup.attach(terminal, deadline=bound)
            self._original_terminal = terminal

    def terminal_launch_baseline(self):
        """The synchronized launch-event count taken before this terminal."""
        self._token.check()
        if self._terminal_launch_baseline is None:
            raise RuntimeError("the original terminal has no launch baseline")
        return self._terminal_launch_baseline

    def store_terminal_log(self, journal):
        """The declared launch and virtual-desktop experiments own this journal."""
        self._token.check()
        self._terminal_log = journal


    def terminal_log(self):
        self._token.check()
        if self._terminal_log is None:
            raise RuntimeError("the retained terminal journal has not been established")
        return self._terminal_log


    def initial_observation(self):
        self._token.check()
        if self._initial_observation is None:
            raise RuntimeError("the canonical desktop observation has not been recorded")
        return self._initial_observation


    def capture_failure(self, error, *, deadline):
        self._token.check()
        capture_failure_diagnostics(
            self._guest, error, deadline,
            diagnostics_file="protocols-diagnostics.json",
            frame_prefix="protocols-failure-before-cleanup",
            ui_file="protocols-failure-ui.json",
            capture_frame=settle_frame,
            capture_ui=semantic_ui_inventory,
        )

    def retire_dependents(self, *, deadline):
        self._token.check()
        deadline.check("retiring protocol dependent resources")
        failures = []
        for dependent in (self._color_picker, self._spawn_probe, self._foreground_xlogo):
            if dependent is not None:
                try:
                    dependent.retire(deadline=deadline)
                except Exception as error:
                    failures.append(error)
        raise_cleanup_failures(failures, note_prefix="Independent protocol cleanup also failed: ")
        # Startup's lexical owner retired its profile link; the runner transfers terminal
        # native/shell custody on success and retires partial launches on failure, including an
        # accounting observer whose startup/observation failed before ordinary close.

    def restore_resources(self, *, deadline):
        self._check_not_retired("the protocols fixture was already retired")
        self._token.check()
        deadline.check("restoring protocol resources")
        # Preserve the original terminal and input markers for the following
        # cases; the runner's continuity pool owns that terminal until shutdown.
        # Guest teardown still removes the disposable session and its files.
        self._retired = True
