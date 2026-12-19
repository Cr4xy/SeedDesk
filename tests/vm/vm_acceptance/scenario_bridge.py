"""Private fixture bridge over the completed-operation executor for finite fixture backends;
ordinary scenarios must not import it or submit shell commands through their facade.
"""
from __future__ import annotations

from contextlib import contextmanager
import json

import atomic_file

from .application_operations import ApplicationInstance, ApplicationObserver, ProcessIdentity
from .authentication_operations import AuthenticationOperations
from .operation import Deadline, StaleObservation, operation_scope
from .shortcut_source import ShortcutSource
from .portal_source import PortalSource
from .operation_executor import GiveKeyboard, KeyChord
from .terminal_operations import TerminalOperations
from .scenario_driver import GuestOperationAdapter, ReceiverRegistry, ScenarioObservations
from .scenario_transport import AccessPurpose, transport_access
from .semantic_operations import Selector
from .ui_outcomes import (
    ControlIntent, ControlPresent, FieldValue, NewApplication,
    ReceiverObservation, ReceiverRef, ShellRef, WindowRef, WindowState,
)


class GuestScenarioBridge:

    def __init__(self, guest, adapter: GuestOperationAdapter, executor,
                 observations: ScenarioObservations, receivers: ReceiverRegistry,
                 budget_factory):
        self.__guest = guest
        self.__adapter = adapter
        self.__executor = executor
        self.__observations = observations
        self.__receivers = receivers
        self.__budget = budget_factory
        self.__portals: dict[ReceiverRef, PortalSource | ShortcutSource] = {}
        self.__terminals = TerminalOperations(guest, executor, receivers)
        self.__authentication = AuthenticationOperations(executor)

    def require_native(self, instance, deadline):
        with transport_access(self.__guest, AccessPurpose.OBSERVATION, owner=self.__executor.ledger), \
                operation_scope(deadline, guest=self.__guest):
            self.__adapter.native_leases.require(instance, deadline)

    def await_native_exit(self, instance, deadline):
        with transport_access(self.__guest, AccessPurpose.OBSERVATION, owner=self.__executor.ledger), \
                operation_scope(deadline, guest=self.__guest):
            self.__adapter.native_leases.await_exit(instance, deadline)

    def require_native_ended(self, instance):
        self.__adapter.native_leases.require_ended(instance)

    def finish_native_terminal(self, terminal, deadline):
        """Close local terminal custody once its exact acquired launch and Bash receipt births exit;
        read-only join never discovers peers or asks an ended broker to republish (unknown
        acquisitions keep their own cleanup).
        """
        shell = self.__terminals.transfer_record(terminal)
        tracker = self.__adapter.native_leases
        native = tracker.transfer_record(terminal.instance)
        with transport_access(self.__guest, AccessPurpose.OBSERVATION, owner=self.__executor.ledger), \
                operation_scope(deadline, guest=self.__guest):
            tracker.await_retained_reaped(native, deadline, additional=(
                ProcessIdentity(shell.receipt.shell.pid, shell.receipt.shell.start_ticks),))
            self.__terminals.finish_record(shell, deadline)

    def finish_native(self, instance, deadline):
        """Prove an acquired launch's own births reaped from process state alone so retirement never
        queries its broker and the case may end the session afterwards.
        """
        tracker = self.__adapter.native_leases
        native = tracker.transfer_record(instance)
        with transport_access(self.__guest, AccessPurpose.OBSERVATION, owner=self.__executor.ledger), \
                operation_scope(deadline, guest=self.__guest):
            tracker.await_retained_reaped(native, deadline)

    def require_native_retired(self):
        self.__adapter.native_leases.require_retired()

    def retire_dependents(self, deadline):
        self.__terminals.retire_allocations(deadline)

    def native_launch(self, application, deadline):
        with transport_access(self.__guest, AccessPurpose.OBSERVATION, owner=self.__executor.ledger), \
                operation_scope(deadline, guest=self.__guest):
            tracker = self.__adapter.native_leases
            return tracker.begin(application, tracker.read(deadline), deadline)

    def transfer_terminal_record(self, terminal):
        return self.__terminals.transfer_record(terminal)

    def terminal_custody_record(self, terminal):
        return self.__terminals.custody_record(terminal)

    def detach_terminal_records(self, records):
        self.__terminals.detach_records(records)

    def bind_terminal_record(self, record, *, borrowed):
        self.__terminals.bind_record(record, borrowed=borrowed)

    def retire_terminal_record(self, record, deadline):
        self.__terminals.retire_record(record, deadline)

    def finish_terminal_record(self, record, deadline):
        return self.__terminals.finish_record(record, deadline)

    def ensure_unlocked(self, *, deadline: Deadline) -> None:
        self.__authentication.ensure_unlocked(deadline=deadline)

    def unlock_with_touchscreen(self, *, deadline: Deadline) -> None:
        from .pam_unlock_operations import unlock_with_touchscreen
        unlock_with_touchscreen(self.__executor, deadline=deadline)

    def shell(self) -> ShellRef:
        return self.__observations.shell(deadline=self.__budget(30, dilate=True))

    @contextmanager
    def terminal_entry(self, *, deadline: Deadline):
        """Allocate SeedTerm login-shell readiness before the single press that launches it, then
        attach the acquired window.
        """
        with self.__terminals.launch_readiness(deadline=deadline) as launch:
            yield launch

    def give_keyboard(self, window: WindowRef, deadline: Deadline, *,
                      through: WindowRef | None = None) -> ApplicationInstance:
        """Focus a program-launched window (via switcher, or through its asker for a file question),
        since such launches only auto-focus if arriving within FOREGROUND_LAUNCH_MICROS
        (crates/seeddesk-desktop/src/desktop/foreground.rs); no-op if already focused.
        """
        self.__executor.ensure(GiveKeyboard(window, through=through),
                               WindowState(window, mapped=True, focused=True), deadline=deadline)
        return self._current(window, deadline)

    def await_keyboard_on_arrival(self, window: WindowRef, deadline: Deadline) -> ApplicationInstance:
        """Wait for a desktop-initiated launch (menu, Meta+Q, Meta+A) to receive focus
        asynchronously after mapping (handle_window_arrival in
        crates/seeddesk-desktop/src/desktop/migration.rs), sending no input.
        """
        self.__observations.wait(WindowState(window, mapped=True, focused=True), deadline=deadline)
        return self._current(window, deadline)

    def _current(self, window: WindowRef, deadline: Deadline) -> ApplicationInstance:
        with transport_access(self.__guest, AccessPurpose.OBSERVATION, owner=self.__executor.ledger), \
                operation_scope(deadline, guest=self.__guest):
            current = ApplicationObserver(self.__guest).refresh(window.instance, deadline)
        if current is None:
            raise StaleObservation("the window closed just after it held the keyboard")
        return current

    def new_terminal(self, deadline: Deadline) -> WindowRef:
        with self.__terminals.launch_readiness(deadline=deadline) as launch:
            result = self.__executor.perform(
                KeyChord(self.shell(), ("meta_l", "q")),
                NewApplication("seedterm"), deadline=deadline)
            if len(result.evidence.windows) != 1:
                raise RuntimeError("terminal launch did not retain its one canonical window")
            terminal = WindowRef(self.await_keyboard_on_arrival(result.evidence.windows[0], deadline))
            launch.attach(terminal, deadline=deadline)
            return terminal

    def menu_entry(self, label: str, application: str, require_window: bool,
                   deadline: Deadline, *, terminal_launch=None) -> ApplicationInstance:
        with operation_scope(deadline, guest=self.__guest) as deadline:
            if application == "seedterm":
                if not require_window:
                    raise ValueError("an owned terminal launch requires its actual window")
                if terminal_launch is not None:
                    instance = self._launch_menu_entry(label, application, require_window, deadline)
                    terminal_launch.attach(WindowRef(instance), deadline=deadline)
                    return instance
                with self.__terminals.launch_readiness(deadline=deadline) as launch:
                    instance = self._launch_menu_entry(label, application, require_window, deadline)
                    launch.attach(WindowRef(instance), deadline=deadline)
                    return instance
            if terminal_launch is not None:
                raise ValueError("a terminal startup allocation cannot own another application")
            return self._launch_menu_entry(label, application, require_window, deadline)

    def _launch_menu_entry(self, label, application, require_window, deadline):
        shell, initial = self.__observations._shell_observation(deadline=deadline)
        # Failure capture may happen only after an idle lock replaced the
        # original unknown menu baseline. Retain this existing read, without
        # another guest query or any change to the operation's strict verdict.
        work = getattr(self.__guest, "work", None)
        if work is not None:
            document = json.dumps({'schema': 1, 'application': application,
                                   'inventory': initial.inventory, 'desktop': initial.desktop})
            if len(document.encode()) <= 4 * 1024 * 1024:
                try:
                    atomic_file.write_text(work / 'menu-launch-initial.json', document + '\n')
                except OSError as error:
                    print('Note: initial menu inventory diagnostic could not be retained: ' + type(error).__name__)
            else:
                print('Note: initial menu inventory diagnostic exceeded its finite byte bound')
        field_intent = ControlIntent(shell, "text_field", "Search programs",
                                     ancestor=("menu", "Start menu"))
        self.__executor.ensure(KeyChord(shell, ("meta_l",)),
                               ControlPresent(field_intent), deadline=deadline)
        field = self.__observations.resolve_control(
            Selector("seeddesk-desktop", "text_field", "Search programs",
                     ancestor=("menu", "Start menu")), deadline=deadline)
        # Ensure may reuse an already open menu, whose query is not necessarily
        # empty. The same owned field operation handles both fresh and old text.
        self.__executor.replace_text(field, label, deadline=deadline)
        launched = self.__executor.perform(
            KeyChord(field, ("ret",)),
            NewApplication(application, require_window=require_window),
            deadline=deadline, requires=FieldValue(field, label))
        instances = launched.evidence.applications
        if len(instances) != 1:
            raise RuntimeError("menu launch did not retain one exact application instance")
        if not require_window:
            return instances[0]
        return self.await_keyboard_on_arrival(WindowRef(instances[0]), deadline)

    def register_portal(self, allocation_nonce: str, state_path: str,
                        log_path: str, owner: ApplicationInstance, *, process_source=None) -> ReceiverRef:
        owner.check(self.__guest)
        if (len(allocation_nonce) != 32 or any(c not in "0123456789abcdef" for c in allocation_nonce)
                or not state_path.endswith(f"seeddesk-portal-vm-{allocation_nonce}.json")):
            raise ValueError("portal receiver must use its unique allocated state filename")
        reference = ReceiverRef("shortcut-portal", allocation_nonce, allocation_nonce,
                                "global-shortcuts-v2" if process_source is not None else "global-shortcuts-v1",
                                self.__adapter.token)
        if process_source is None:
            allocation = PortalSource(self.__guest, state_path, log_path, owner)
        else:
            if process_source.owner != owner or process_source.allocation != allocation_nonce:
                raise ValueError("shortcut source requires this exact held process allocation")
            allocation = ShortcutSource(self.__guest, state_path, process_source)
        if reference in self.__portals:
            raise ValueError("portal allocation was already registered")
        self.__portals[reference] = allocation

        def read(deadline):
            value = self._read_portal(reference, deadline)
            sequence = 0 if process_source is None else value["sequence"] if value is not None else 0
            return None if value is None else ReceiverObservation(reference, sequence, value)

        return self.__receivers.register(reference, read)

    def _read_portal(self, reference: ReceiverRef, deadline: Deadline) -> dict | None:
        reference.token.check()
        allocation = self.__portals.get(reference)
        if allocation is None:
            raise StaleObservation("portal receiver belongs to an ended fixture session")
        return allocation.read(deadline)

    def read_portal(self, reference: ReceiverRef) -> dict:
        return self._read_portal(reference, self.__budget(30, dilate=True)) or {}

    def submit_terminal(self, terminal: WindowRef, command: str, marker: str,
                        *, deadline: Deadline, launch: NewApplication | None = None):
        return self.__terminals.submit(terminal, command, marker, deadline=deadline, launch=launch)

    def submit_terminal_pending(self, terminal: WindowRef, command: str, *, deadline: Deadline):
        """Hold a foreground command between admission and completion; finite fixtures own each
        child separately, and the returned shell receipt cannot authorize killing that child or the
        borrowed terminal.
        """
        return self.__terminals.submit_pending(terminal, command, deadline=deadline)

    def retire_portal(self, reference: ReceiverRef) -> None:
        allocation = self.__portals[reference]
        allocation.retire(self.__budget(30, dilate=True))
        self.__receivers.retire(reference)

    def terminate_portal(self, reference: ReceiverRef, *, deadline: Deadline) -> None:
        allocation = self.__portals[reference]
        allocation.terminate(deadline)
        try:
            reference.token.check()
        except StaleObservation:
            # An ended business observation cannot undo exact process cleanup.
            # Its old receiver registry is already unusable by every caller.
            return
        self.__receivers.retire(reference)

    def session_restarted(self) -> None:
        self.__executor._admit()
        self.__terminals.assert_restartable()
        self.__adapter.session_restarted()
        self.__portals.clear()
