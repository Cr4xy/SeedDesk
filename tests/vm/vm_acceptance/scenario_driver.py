"""Trusted VM adapter imported only by runner composition; scenarios receive facades, never Guest,
receiver readers, or dispatch adapter. Observations detect stale ownership without reserving
subsequent focus.
"""
from __future__ import annotations

from dataclasses import dataclass
from contextlib import contextmanager
from copy import deepcopy
import json
from typing import Callable

from .application_focus import focus_owned_window
from .application_operations import ApplicationObserver
from .authentication_types import AuthenticationInput, AuthenticationStep
from .authentication_touch import (
    AuthenticationTouchInput, prepare_authentication_touch, dispatch_authentication_touch,
    prepare_authentication_control,
)
from .interactive import (
    PickedTarget, _navigation_click, _point_confirmation, _position_control, _withdraw_pointer,
    semantic_ui_inventory,
)
from .keyboard import press_key, type_text
from .operation import Deadline, ObservationToken, StaleObservation, operation_scope
from .operation_executor import (
    CaseLedger, EnterText, GiveKeyboard, KeyChord, OperationExecutor, PreparedControlMoved, Press, SubmitLine,
)
from .native_leases import NativeLeaseTracker
from .semantic_operations import Navigator, PreparedPress, Selector
from .resource_observations import ResourceControl, discover_resource_control
from .scheduling import observation_pause
from .scenario_transport import AccessPurpose, transport_access
from .wait_evidence import waiting_for
from .touch_operations import (
    TouchPress, PreparedTouch, TouchOwner, InputSourceFence, dispatch_touch, touch_bounds,
)
from .ui_outcomes import (
    ControlRef, Evidence, EvaluationStatus, Observation, ReceiverObservation,
    ReceiverRef, ShellRef, WindowRef, UnsupportedOutcome, evaluate, receiver_references,
    FieldSnapshot, observe_field, WorkRef, observe_work, _work_identity,
)


@dataclass(frozen=True)
class _PreparedKeyboard:
    target: object


class _OperationDiagnostic:
    """Bounded detached receipts, never an outcome or an input capability."""

    RECORD_BYTES = 8192
    CHANGES = 8
    NODES = 32
    TOTAL_BYTES = 131072

    def __init__(self, owner, scope, target, control_ids, namespaces):
        self.owner, self.scope, self.target = owner, scope, target
        self.control_ids, self.namespaces = frozenset(control_ids), frozenset(namespaces)
        self.dispatch = 'not-attempted'
        self.initial = self.first_postdispatch = self.last_complete = self.last = None
        self.changes = []
        self.signature = self.baseline_work = None
        self.baseline_known = False
        self.finished = False
        self.dropped = self.errors = 0

    def _record(self, observation):
        # Only detached values reach the JSON encoder. Its immutable result
        # is also all the retention codec receives; it cannot edit an outcome.
        instance = self.owner.instance
        inventory, desktop = observation.inventory, observation.desktop
        lineage_matches = (observation.token == instance.observation
                           and inventory.get('session_id') == instance.session
                           and desktop.get('session_id') == instance.session)
        sources = [s for s in inventory.get('sources', ())
                   if s.get('application_id') == instance.application and s.get('window') == instance.window]
        selected = sources[0] if len(sources) == 1 else None
        nodes, matching_nodes = [], 0
        if selected is not None:
            for index, node in enumerate(selected.get('nodes', ())):
                value = node.get('value')
                if (node.get('control_id') in self.control_ids
                        or node.get('control_id') in {self.scope.selector.control_id, self.target.selector.control_id}
                        or type(value) is dict and value.get('namespace') in self.namespaces):
                    matching_nodes += 1
                    if len(nodes) < self.NODES:
                        fields = ('id', 'parent', 'role', 'label', 'control_id', 'value', 'interaction', 'region')
                        nodes.append({'index': index, **{k: deepcopy(node[k]) for k in fields if k in node}})
        windows = [w for w in desktop.get('windows', ()) if w.get('id') == instance.window]
        launches = [p for p in desktop.get('launches', ()) if p.get('serial') == instance.launch_serial]
        process = lambda value: None if value is None else {'pid': value.pid, 'start_ticks': value.start_ticks}
        owner_current = None
        if (desktop.get('windows_complete') is True and desktop.get('launches_complete') is True
                and instance.process is not None and instance.client_process is not None):
            owner_current = (lineage_matches
                             and len(windows) == len(launches) == 1
                             and windows[0].get('application_id') == instance.application
                             and windows[0].get('launch_serial') == instance.launch_serial
                             and windows[0].get('client_process') == process(instance.client_process)
                             and launches[0].get('application_id') == instance.application
                             and launches[0].get('process') == process(instance.process))
        if owner_current is not True:
            nodes = []
        source = None if selected is None else {
            key: deepcopy(value) for key, value in selected.items() if key != 'nodes'}
        complete = (lineage_matches and owner_current is True
                    and selected is not None and selected.get('status') == 'complete'
                    and selected.get('nodes_complete') is True)
        record = {
            'dispatch': self.dispatch, 'token_generation': observation.token.generation,
            'token_matches_owner': observation.token == instance.observation,
            'owner_current': owner_current,
            'inventory_session': inventory.get('session_id'), 'desktop_session': desktop.get('session_id'),
            'sources_complete': inventory.get('sources_complete'), 'matching_sources': len(sources),
            'source': source, 'provider_complete': complete,
            'canonical': {'windows_complete': desktop.get('windows_complete'),
                          'launches_complete': desktop.get('launches_complete'),
                          'windows': deepcopy(windows[:2]), 'launches': deepcopy(launches[:2])},
            'nodes': nodes, 'nodes_omitted': max(0, matching_nodes - self.NODES),
        }
        encoded, size = [], 0
        for chunk in json.JSONEncoder(ensure_ascii=True, allow_nan=False).iterencode(record):
            part = chunk.encode('ascii')
            size += len(part)
            if size > self.RECORD_BYTES:
                return json.dumps({'dispatch': self.dispatch, 'unavailable': 'record byte limit',
                                   'provider_complete': False}).encode('ascii')
            encoded.append(part)
        return b''.join(encoded)

    def _accept(self, encoded):
        record = json.loads(encoded)
        scopes = [node.get('value') for node in record.get('nodes', ())
                  if node.get('control_id') == self.scope.selector.control_id]
        work = scopes[0].get('work') if len(scopes) == 1 and type(scopes[0]) is dict else None
        scope_known = (record.get('provider_complete') is True and record.get('owner_current') is True
                       and len(scopes) == 1 and type(scopes[0]) is dict
                       and set(scopes[0]) == {'kind', 'complete', 'modal', 'work'}
                       and scopes[0].get('kind') == 'scope' and scopes[0].get('complete') is True
                       and (work is None or type(work) is dict and set(work) == {'identity', 'state'}
                            and _work_identity(work.get('identity'))
                            and work.get('state') in {'pending', 'needs_input', 'succeeded', 'failed'}))
        signature = json.dumps({'dispatch': record.get('dispatch'), 'work': work,
                                'nodes': [{k: n.get(k) for k in ('control_id', 'label', 'interaction', 'value')}
                                          for n in record.get('nodes', ())
                                          if n.get('control_id') in self.control_ids
                                          or n.get('control_id') == self.scope.selector.control_id]}, sort_keys=True)
        if self.initial is None:
            self.initial = encoded
        if record.get('dispatch') == 'not-attempted' and scope_known:
            self.baseline_known, self.baseline_work = True, work
        if record.get('dispatch') == 'acknowledged' and self.first_postdispatch is None:
            self.first_postdispatch = encoded
        if signature != self.signature:
            if len(self.changes) < self.CHANGES:
                self.changes.append(encoded)
            else:
                self.dropped += 1
            self.signature = signature
        self.last = encoded
        if scope_known:
            self.last_complete = encoded
        if (record.get('dispatch') == 'acknowledged' and self.baseline_known and scope_known and type(work) is dict
                and work.get('state') in {'succeeded', 'failed'}
                and (self.baseline_work is None or work.get('identity') != self.baseline_work.get('identity'))):
            self.finished = True

    def snapshot(self):
        instance = self.owner.instance
        process = lambda value: None if value is None else {'pid': value.pid, 'start_ticks': value.start_ticks}
        result = {
            'owner': {'application': instance.application, 'session': instance.session,
                      'window': instance.window, 'launch_serial': instance.launch_serial,
                      'process': process(instance.process), 'client_process': process(instance.client_process),
                      'token_generation': instance.observation.generation},
            'scope_control_id': self.scope.selector.control_id, 'target_control_id': self.target.selector.control_id,
            'dispatch': self.dispatch, 'finished': self.finished, 'errors': self.errors, 'changes_omitted': self.dropped,
            'baseline_known': self.baseline_known, 'baseline_work': deepcopy(self.baseline_work),
            'initial': self.initial, 'first_postdispatch': self.first_postdispatch,
            'changes': self.changes, 'last_complete': self.last_complete, 'final': self.last,
        }
        for key in ('initial', 'first_postdispatch', 'last_complete', 'final'):
            result[key] = None if result[key] is None else json.loads(result[key])
        result['changes'] = [json.loads(value) for value in result['changes']]
        if len(json.dumps(result, ensure_ascii=True).encode('ascii')) > self.TOTAL_BYTES:
            return {'unavailable': 'capture byte limit', 'errors': self.errors}
        return result


class ReceiverRegistry:
    """Runner-only registry of lifetime-owned receiver codecs. Registration nonces identify
    allocations (not producer request nonces unless the codec checks one), and reads return the
    producer sequence (0 if unsequenced) without incrementing it.
    """

    def __init__(self, token: ObservationToken):
        self.__token = token
        self.__readers: dict[ReceiverRef, Callable[[Deadline], ReceiverObservation | None]] = {}

    def register(self, receiver: ReceiverRef,
                 reader: Callable[[Deadline], ReceiverObservation | None]) -> ReceiverRef:
        self.__token.check()
        if type(receiver) is not ReceiverRef or receiver.token != self.__token:
            raise StaleObservation("receiver registration belongs to another observation lifetime")
        if receiver in self.__readers or not callable(reader):
            raise ValueError("receiver registration must be unique and have a private reader")
        self.__readers[receiver] = reader
        return receiver

    def read(self, receiver: ReceiverRef, deadline: Deadline) -> ReceiverObservation | None:
        self.__token.check()
        if receiver not in self.__readers:
            raise UnsupportedOutcome("the receiver was not allocated by this scenario's runner")
        deadline.check("reading the owned receiver")
        value = self.__readers[receiver](deadline)
        self.__token.check()
        deadline.check("receiving the owned receiver")
        if value is not None and (type(value) is not ReceiverObservation or value.receiver != receiver):
            raise StaleObservation("the receiver reader returned another allocation's evidence")
        return value

    def snapshot(self, deadline: Deadline, references: tuple[ReceiverRef, ...]) -> tuple[ReceiverObservation, ...]:
        return tuple(value for receiver in dict.fromkeys(references)
                     if (value := self.read(receiver, deadline)) is not None)

    def retire(self, receiver: ReceiverRef) -> None:
        self.__token.check()
        if receiver not in self.__readers:
            raise UnsupportedOutcome("cannot retire an unregistered receiver")
        del self.__readers[receiver]

    def session_restarted(self) -> None:
        self.__token.check()
        self.__readers.clear()


class GuestOperationAdapter:
    """The sole ordinary-input owner; the runner keeps this object private."""

    def __init__(self, guest, receivers: ReceiverRegistry, ledger: CaseLedger, *, native_leases=None):
        if type(ledger) is not CaseLedger:
            raise TypeError("the operation adapter requires its case ledger")
        self.__guest = guest
        self.__ledger = ledger
        self.__token = guest.observation_authority.capture()
        self.__receivers = receivers
        self.__applications = ApplicationObserver(guest)
        if native_leases is None:
            native_leases = NativeLeaseTracker(guest, ledger, self.__token)
        if (type(native_leases) is not NativeLeaseTracker or native_leases.guest is not guest
                or native_leases.ledger is not ledger or native_leases.token != self.__token):
            raise StaleObservation("the native lease tracker belongs to another case or Guest")
        self.__native = native_leases
        self.__acquisitions = {}
        self.__touch_sources = {}
        self.__touch_tracking = 0
        self.__diagnostic = None
        self.__navigator = Navigator(self._inventory, observation=self.__token)
        # Whether the pointer rests where this adapter last placed it.
        self.__resting = False

    @property
    def token(self) -> ObservationToken:
        return self.__token

    @property
    def native_leases(self):
        return self.__native

    def session_restarted(self) -> None:
        self.__token.check()
        self.__diagnostic = None
        self.__applications = ApplicationObserver(self.__guest)
        self.__native.session_restarted()
        self.__navigator = Navigator(self._inventory, observation=self.__token)
        self.__receivers.session_restarted()

    def pausing(self) -> None:
        """Withdraw the resting pointer before wait pauses because apps (e.g. File Explorer's device
        list) freeze updates under a hovered pointer; subsequent preparation re-places it. Opens
        AccessPurpose.PREPARATION directly because pauses occur between adapter calls when no
        transport grant is active.
        """
        if self.__resting:
            self.__resting = False
            with transport_access(self.__guest, AccessPurpose.PREPARATION, owner=self.__ledger):
                _withdraw_pointer(self.__guest)

    def _inventory(self, deadline: Deadline) -> dict:
        if self.__native.has_continuity:
            # Navigator reads used by direct discovery/preparation also feed
            # retained canonical ownership before fallible inventory work.
            self.__continuity_desktop = self.__applications.accept_snapshot(
                self.__native.read(deadline), deadline)
        return semantic_ui_inventory(self.__guest, within_seconds=deadline.remaining)

    def observe(self, deadline: Deadline, *, outcomes=()) -> Observation:
        with transport_access(self.__guest, AccessPurpose.OBSERVATION, owner=self.__ledger), operation_scope(
                deadline, guest=self.__guest) as deadline:
            if self.__native.has_continuity:
                inventory = self.__navigator.snapshot(deadline)
                desktop = self.__continuity_desktop
            else:
                desktop = self.__applications.read(deadline)
                self.__native.ingest(desktop, deadline)
                inventory = self.__navigator.snapshot(deadline)
            requested = tuple(reference for outcome in outcomes for reference in receiver_references(outcome))
            receivers = self.__receivers.snapshot(deadline, requested)
            observed = Observation(self.__token, inventory, desktop, receivers)
            for receipt in self.__touch_sources.values():
                receipt.source.check(observed)
            capture = self.__diagnostic
            if capture is not None and not capture.finished:
                try:
                    capture._accept(capture._record(observed))
                except Exception:
                    capture.errors += 1
            return observed

    def _capture_operation(self, owner, scope, target, control_ids, namespaces):
        self.__ledger._admit()
        self.__token.check()
        if type(owner) is not WindowRef or any(type(ref) is not ControlRef for ref in (scope, target)):
            raise TypeError('diagnostic capture requires owned window and controls')
        instance = owner.instance
        if instance.observation != self.__token or any(
                ref.selector.observation != self.__token or ref.selector.window != instance.window
                or ref.selector.session != instance.session or ref.selector.application != instance.application
                for ref in (scope, target)):
            raise StaleObservation('diagnostic capture belongs to another observation owner')
        if any(type(ref.selector.control_id) is not str or not ref.selector.control_id for ref in (scope, target)):
            raise ValueError('diagnostic controls require observed stable identities')
        self.__diagnostic = _OperationDiagnostic(owner, scope, target, control_ids, namespaces)
        return self.__diagnostic

    def _retire_capture(self):
        self.__diagnostic = None

    def resolve_control(self, intent: Selector, deadline: Deadline) -> ControlRef:
        if type(intent) is not Selector:
            raise TypeError("control discovery requires a Selector")
        # Application names alone are not ownership. A shell query may resolve
        # its unique current output/modal scope; an app needs its exact window.
        if intent.application != "seeddesk-desktop" and (
                intent.window is None or intent.observation is None
                or not intent.session or not intent.from_observation):
            raise UnsupportedOutcome("application control discovery requires its owned window and session")
        if intent.observation is not None and intent.observation != self.__token:
            raise StaleObservation("control discovery belongs to another guest epoch")
        with transport_access(self.__guest, AccessPurpose.OBSERVATION, owner=self.__ledger), operation_scope(
                deadline, guest=self.__guest) as deadline:
            node = self.__navigator.control(intent, deadline)
            return ControlRef.from_node(intent.application, node)

    def complete_dispatch(self, permit, evidence, deadline):
        deadline.check("settling the acquired native launch")
        if permit not in self.__acquisitions:
            raise UnsupportedOutcome("the completed dispatch has no owned acquisition record")
        self.__native.complete(self.__acquisitions.pop(permit), evidence)
        self.__touch_sources.pop(permit, None)

    def prepare(self, action, baseline: Observation, deadline: Deadline) -> object:
        if baseline.token != self.__token:
            raise StaleObservation("action preparation received another guest's baseline")
        with transport_access(self.__guest, AccessPurpose.PREPARATION, owner=self.__ledger), operation_scope(
                deadline, guest=self.__guest) as deadline:
            if (type(action) is KeyChord and type(action.target) is ShellRef
                    and action.keys not in {("meta_l",), ("meta_l", "q"), ("meta_l", "l")}):
                raise UnsupportedOutcome("this chord has no declared global shell operation")
            if type(action) is AuthenticationTouchInput:
                return prepare_authentication_touch(action, baseline, self.__guest)
            if type(action) is TouchPress:
                return self._prepare_touch(action.target, baseline, deadline)
            if type(action) is Press:
                selector = action.target.selector
                picked = PickedTarget(self.__guest, selector.application, deadline, self.__navigator)
                prepared = self.__navigator.prepare_press(
                    selector, deadline,
                    position=lambda node: _position_control(self.__guest, node),
                    confirm=lambda node: picked.settled(node, _point_confirmation(
                        self.__guest, selector.application, node, deadline,
                        inventory=self.__navigator.latest)),
                    withdraw=lambda: _withdraw_pointer(self.__guest),
                )
                self.__resting = True
                return prepared
            if type(action) in (EnterText, KeyChord, SubmitLine, GiveKeyboard, AuthenticationInput):
                # Focus and selection are explicit preceding operations. This
                # preparation cannot secretly click, clear, select or type.
                return _PreparedKeyboard(action.target)
            raise UnsupportedOutcome("the VM adapter does not implement this action")

    def _touch_guest(self):
        return self.__guest

    def _next_touch_tracking(self):
        self.__touch_tracking += 1
        return self.__touch_tracking

    def _prepare_touch(self, target, baseline, deadline):
        with transport_access(self.__guest, AccessPurpose.PREPARATION, owner=self.__ledger):
            selector = target.selector
            picked = PickedTarget(self.__guest, selector.application, deadline, self.__navigator)
            prepared = self.__navigator.prepare_press(
                selector, deadline, position=lambda node: _position_control(self.__guest, node),
                confirm=lambda node: picked.settled(node, _point_confirmation(
                    self.__guest, selector.application, node, deadline,
                    inventory=self.__navigator.latest)),
                withdraw=lambda: _withdraw_pointer(self.__guest))
            self.__resting = True
            return PreparedTouch(prepared, InputSourceFence.capture(baseline),
                                 touch_bounds(self.__guest), TouchOwner.capture(self.__guest))

    def _prepare_authentication_touch(self, target, baseline, deadline):
        with transport_access(self.__guest, AccessPurpose.PREPARATION, owner=self.__ledger):
            deadline.check("preparing the owned authentication hit region")
            return prepare_authentication_control(target, baseline, self.__guest)

    def _confirm_touch(self, target, prepared, deadline):
        if type(prepared) is not PreparedTouch or prepared.press.selector != target.selector:
            raise UnsupportedOutcome("touch preparation belongs to another control")
        prepared.owner.check(self.__guest)
        with transport_access(self.__guest, AccessPurpose.OBSERVATION, owner=self.__ledger):
            observed = self.observe(deadline)
            prepared.source.check(observed)
            nodes = prepared.press.selector.matching(observed.inventory, enabled=True, supports_press=True)
            if (len(nodes) != 1 or not prepared.press.point.inside(nodes[0])
                    or nodes[0].get("region") != prepared.press.control.get("region")
                    or nodes[0].get("label") != prepared.press.control.get("label")
                    or touch_bounds(self.__guest) != prepared.bounds):
                raise PreparedControlMoved("the confirmed touch geometry changed before dispatch")
        return observed

    def dispatch(self, action, prepared, permit, deadline: Deadline) -> None:
        with operation_scope(deadline, guest=self.__guest) as deadline:
            if type(action) is AuthenticationTouchInput:
                outcome, baseline = permit.consume(self, action, prepared)
                self.__acquisitions[permit] = self.__native.dispatch(outcome, baseline, deadline)
                self.__touch_sources[permit] = dispatch_authentication_touch(
                    action, prepared, self, deadline, self.__ledger)
                return
            if type(action) is TouchPress:
                self._confirm_touch(action.target, prepared, deadline)
                outcome, baseline = permit.consume(self, action, prepared)
                self.__acquisitions[permit] = self.__native.dispatch(outcome, baseline, deadline)
                self.__touch_sources[permit] = dispatch_touch(
                    self.__guest, prepared, self._next_touch_tracking(), deadline, self.__ledger)
                return
            if type(action) is Press:
                if type(prepared) is not PreparedPress or prepared.selector != action.target.selector:
                    raise UnsupportedOutcome("the pointer preparation belongs to another control")
                # Recheck the current region after the executor's final outcome
                # and focus observations. A moved target cannot authorize input
                # at the formerly confirmed point.
                with transport_access(self.__guest, AccessPurpose.OBSERVATION, owner=self.__ledger):
                    nodes = prepared.selector.matching(self.__navigator.snapshot(deadline),
                                                        enabled=True, supports_press=True)
                if len(nodes) != 1 or not prepared.point.inside(nodes[0]):
                    raise PreparedControlMoved("the prepared control moved before its press")
                outcome, baseline = permit.consume(self, action, prepared)
                self.__acquisitions[permit] = self.__native.dispatch(outcome, baseline, deadline)
                with transport_access(self.__guest, AccessPurpose.DISPATCH, owner=self.__ledger):
                    capture = self.__diagnostic
                    if capture is not None and action.target == capture.target:
                        capture.dispatch = 'attempted'
                    _navigation_click(self.__guest, action.button, deadline)
                    if capture is not None and action.target == capture.target:
                        capture.dispatch = 'acknowledged'
                return
            if type(prepared) is not _PreparedKeyboard or prepared.target != action.target:
                raise UnsupportedOutcome("keyboard preparation belongs to another receiver")
            outcome, baseline = permit.consume(self, action, prepared)
            self.__acquisitions[permit] = self.__native.dispatch(outcome, baseline, deadline)
            with transport_access(self.__guest, AccessPurpose.DISPATCH, owner=self.__ledger):
                if type(action) is AuthenticationInput:
                    if action.step is AuthenticationStep.RESET:
                        press_key(self.__guest, "esc")
                    elif action.step is AuthenticationStep.BEGIN:
                        press_key(self.__guest, "ret")
                    else:
                        secret = action.credential._consume(action.target, self.__ledger)
                        try:
                            type_text(self.__guest, secret)
                            press_key(self.__guest, "ret")
                        finally:
                            secret = None
                elif type(action) is KeyChord:
                    press_key(self.__guest, "-".join(action.keys))
                elif type(action) is EnterText:
                    type_text(self.__guest, action.text)
                elif type(action) is SubmitLine:
                    # The shell nonce, rather than a packet acknowledgement,
                    # completes this one owned line submission.
                    press_key(self.__guest, "ctrl-u")
                    type_text(self.__guest, action.text)
                    press_key(self.__guest, "ret")
                elif type(action) is GiveKeyboard:
                    # Focus via the standing switcher row (not Alt+Tab) with one click—the executor
                    # re-tries if withheld. Navigator.press withdraws the pointer to neutral before
                    # and after clicking, so self.__resting is False afterwards.
                    focus_owned_window(self.__guest, action.target.instance, deadline=deadline,
                                       through=None if action.through is None else action.through.instance,
                                       await_focus=False)
                    self.__resting = False
                else:
                    raise UnsupportedOutcome("the VM adapter does not implement this action")


class ScenarioObservations:
    """Read-only typed evidence without transport or arbitrary predicate hooks."""

    __slots__ = ("__adapter", "__ledger", "__executor")

    def __init__(self, adapter: GuestOperationAdapter, executor: OperationExecutor):
        self.__adapter = adapter
        self.__ledger = executor.ledger
        self.__executor = executor

    def resolve_control(self, intent: Selector, *, deadline: Deadline) -> ControlRef:
        with self._read(deadline) as deadline:
            return self.__adapter.resolve_control(intent, deadline)

    def resolve_resource_control(self, owner, key, role, label, *, deadline: Deadline) -> ResourceControl:
        with self._read(deadline) as deadline:
            while True:
                observed, cost = _observed(self.__adapter, deadline)
                result = discover_resource_control(owner, key, role, label, observed)
                if result is not None:
                    return result
                self.__adapter.pausing()
                observation_pause(deadline, cost)

    @contextmanager
    def _read(self, deadline):
        invocation = self.__executor._begin()
        try:
            with operation_scope(deadline, own_resources=True) as deadline:
                yield deadline
            self.__ledger._complete(invocation)
        except BaseException as error:
            self.__ledger._fail(invocation, error)
            raise

    def wait(self, outcome, *, deadline: Deadline) -> Evidence:
        with self._read(deadline) as deadline:
            return await_outcome(self.__adapter, outcome, deadline)

    def work(self, scope: ControlRef, owner, *, deadline: Deadline) -> WorkRef:
        invocation = self.__executor._begin()
        try:
            with operation_scope(deadline, own_resources=True) as deadline:
                while True:
                    value, cost = _observed(self.__adapter, deadline)
                    observed = observe_work(scope, owner, value)
                    if observed is not None:
                        break
                    self.__adapter.pausing()
                    observation_pause(deadline, cost)
            observed.check()
            self.__ledger._complete(invocation)
            return observed
        except BaseException as error:
            self.__ledger._fail(invocation, error)
            raise

    def field(self, target: ControlRef, *, deadline: Deadline) -> FieldSnapshot:
        invocation = self.__executor._begin()
        try:
            with operation_scope(deadline, own_resources=True) as deadline:
                while True:
                    value, cost = _observed(self.__adapter, deadline)
                    observed = observe_field(target, value)
                    if observed is not None:
                        break
                    self.__adapter.pausing()
                    observation_pause(deadline, cost)
            observed.check()
            self.__ledger._complete(invocation)
            return observed
        except BaseException as error:
            self.__ledger._fail(invocation, error)
            raise

    def shell(self, *, deadline: Deadline) -> ShellRef:
        return self._shell_observation(deadline=deadline)[0]

    def _shell_observation(self, *, deadline: Deadline) -> tuple[ShellRef, Observation]:
        """Lend the runner the exact existing read for bounded diagnostics."""
        with self._read(deadline) as deadline:
            observed = self.__adapter.observe(deadline)
            return ShellRef(observed.token, observed.desktop["session_id"]), observed

    def _capture_operation(self, owner, scope, target, *, control_ids=(), resource_namespaces=()):
        """Private runner diagnostics; no read or input is performed here."""
        return self.__adapter._capture_operation(owner, scope, target, control_ids, resource_namespaces)

    def _retire_capture(self):
        self.__adapter._retire_capture()


def _observed(adapter, deadline: Deadline, **request) -> tuple[Observation, float]:
    """Return an observation and its guest duration so polling sleeps at least as long as the read
    took, avoiding starving the app on the shared UI provider path.
    """
    started = deadline.clock.monotonic()
    value = adapter.observe(deadline, **request)
    return value, max(0.0, deadline.clock.monotonic() - started)


def outcome_name(outcome) -> str:
    """A short name for an outcome, without the observation tokens its fields hold."""
    name = type(outcome).__name__
    target = getattr(outcome, "target", None)
    target = getattr(target, "selector", target)
    named = tuple(getattr(target, key, None) for key in ("application", "role", "label"))
    if named[1] is not None and named[2] is not None:
        name += " of " + " ".join(str(part) for part in named[:2] if part is not None) + f" {named[2]!r}"
    subjects = getattr(outcome, "subjects", None)
    if isinstance(subjects, tuple) and subjects:
        name += " showing " + ", ".join(repr(subject) for subject in subjects)
    return name


def await_outcome(adapter, outcome, deadline: Deadline) -> Evidence:
    """Observe a closed outcome within work already owned by the caller's ledger."""
    with waiting_for(outcome_name(outcome), family="outcome", deadline=deadline) as frame:
        while True:
            observed, cost = _observed(adapter, deadline, outcomes=(outcome,))
            value = evaluate(outcome, observed)
            if value.status is EvaluationStatus.INVALID:
                raise UnsupportedOutcome(value.reason)
            if value.status is EvaluationStatus.SATISFIED:
                assert value.evidence is not None
                value.evidence.token.check()
                return value.evidence
            # The facts the pending evaluation read are what the wait last saw.
            facts = value.evidence.semantic if value.evidence is not None else ()
            frame.evidence = "; ".join(str(fact) for fact in facts) or value.reason
            pausing = getattr(adapter, "pausing", None)
            if pausing is not None:
                pausing()
            observation_pause(deadline, cost)
