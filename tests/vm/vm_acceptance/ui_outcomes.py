"""Closed semantic UI outcomes and their observations. Input acks, newer samples, or changed
transport sequences never prove a UI effect; missing facets remain unknown.
"""
from __future__ import annotations

from dataclasses import dataclass, replace
from enum import Enum
import copy
import json
from itertools import islice

from .application_operations import ApplicationInstance, ApplicationObserver
from .authentication_types import (
    AuthenticationCondition, AuthenticationPhase, AuthenticationRef, AuthenticationResult,
    AuthenticationStep, AuthenticationSnapshot, decode_authentication, _number,
)
from .operation import ObservationToken, StaleObservation
from .semantic_operations import Selector
from .resource_identity import ResourceKey, RESOURCE_ROLES, decode_resource


MAX_FIELD_TEXT_BYTES = 4096
MAX_UI_INVENTORY_SOURCES = 256
MAX_UI_INVENTORY_NODES = 512
MAX_PROVIDER_INVENTORY_NODES = 128
_TEXT_ROLES = {"text-field", "text_field"}


class UnsupportedOutcome(ValueError):
    """The requested result has no admitted truthful observation."""


class IncompleteWorkSnapshot(UnsupportedOutcome):
    """An admitted work outcome needs a complete owner reply before input."""


@dataclass(frozen=True)
class ControlRef:
    selector: Selector

    def __post_init__(self):
        if type(self.selector) is not Selector:
            raise TypeError("a control reference requires a real selector")

    @classmethod
    def from_node(cls, application: str, node: dict) -> ControlRef:
        return cls(Selector.from_node(application, node))


@dataclass(frozen=True)
class WindowRef:
    instance: ApplicationInstance

    def __post_init__(self):
        if type(self.instance) is not ApplicationInstance:
            raise TypeError("a window reference requires a canonical application instance")


@dataclass(frozen=True)
class ShellRef:
    token: ObservationToken
    session: str


@dataclass(frozen=True)
class ControlIntent:
    """Expected presence inside an owner, without inventing a saved leaf."""
    owner: WindowRef | ShellRef
    role: str
    label: str
    ancestor: tuple[str, str] | None = None


class ReceiverKind(Enum):
    STATE = "state"
    TERMINAL_READINESS = "terminal-readiness"
    TERMINAL_STARTED = "terminal-started"
    TERMINAL_COMMAND = "terminal-command"


_TERMINAL_PHASES = {
    ReceiverKind.TERMINAL_READINESS: "ready",
    ReceiverKind.TERMINAL_STARTED: "started",
    ReceiverKind.TERMINAL_COMMAND: "completed",
}

#: Count of typed terminal lines consumed by the shell without starting the submitted command (next
#: prompt arrived, no start receipt), e.g. when guest starvation delays key-release enough to repeat
#: keys.
LINES_WITHOUT_EFFECT = "lines_without_effect"


@dataclass(frozen=True)
class ReceiverRef:
    namespace: str
    identity: str
    nonce: str
    schema: str
    token: ObservationToken
    owner: WindowRef | None = None
    kind: ReceiverKind = ReceiverKind.STATE


@dataclass(frozen=True)
class ReceiverObservation:
    receiver: ReceiverRef
    sequence: int
    state: dict

    def __post_init__(self):
        if (type(self.receiver) is not ReceiverRef or type(self.sequence) is not int or self.sequence < 0
                or type(self.state) is not dict):
            raise ValueError("a receiver observation requires its typed identity, sequence and state")
        object.__setattr__(self, "state", copy.deepcopy(self.state))


@dataclass(frozen=True)
class Observation:
    token: ObservationToken
    inventory: dict | None = None
    desktop: dict | None = None
    receivers: tuple[ReceiverObservation, ...] = ()

    def __post_init__(self):
        if any(value is not None and type(value) is not dict for value in (self.inventory, self.desktop)):
            raise ValueError("observation domains must contain their typed object payload")
        if (type(self.receivers) is not tuple or len(self.receivers) > 128
                or any(type(item) is not ReceiverObservation for item in self.receivers)):
            raise ValueError("an observation requires a bounded tuple of typed receiver records")
        object.__setattr__(self, "inventory", copy.deepcopy(self.inventory))
        object.__setattr__(self, "desktop", copy.deepcopy(self.desktop))
        if type(self.token) is not ObservationToken:
            raise ValueError("an observation requires its owned lifetime token")
        if (self.inventory is not None and self.desktop is not None
                and self.inventory.get("session_id") != self.desktop.get("session_id")):
            raise StaleObservation("combined observation crossed a broker session")


@dataclass(frozen=True)
class ControlFlags:
    target: ControlRef
    enabled: bool | None = None
    focused: bool | None = None
    selected: bool | None = None
    checked: bool | None = None
    expanded: bool | None = None
    supports_press: bool | None = None


@dataclass(frozen=True)
class ControlPresent:
    target: ControlRef | ControlIntent
    present: bool = True


@dataclass(frozen=True)
class VisibleText:
    """An exact visible text child in the referenced control's parent scope."""
    target: ControlRef
    expected: str


@dataclass(frozen=True)
class TextContent:
    """Exact displayed text of one observed stable read-only slot, not model text."""
    target: ControlRef
    expected: str


@dataclass(frozen=True)
class ControlLabel:
    """Exact displayed label of one stable control; never its hidden model value."""
    target: ControlRef
    expected: str


@dataclass(frozen=True)
class ResourceIdentity:
    """Exact model resource currently accepted at one observed stable row."""
    target: ControlRef
    expected: ResourceKey


@dataclass(frozen=True)
class ModalPresent:
    target: ControlIntent
    subjects: tuple[str, ...]


class ContentState(Enum):
    PENDING = "pending"
    READY = "ready"
    FAILED = "failed"


@dataclass(frozen=True)
class LocationState:
    """Accepted provider content at an exact non-secret destination."""
    target: ControlRef
    address: str
    state: ContentState = ContentState.READY


@dataclass(frozen=True)
class ModalState:
    """Explicit whole-window modal state, independent of clipped child nodes."""
    target: ControlRef
    title: str | None = None
    identity: str | None = None


class WorkResult(Enum):
    SUCCEEDED = "succeeded"
    FAILED = "failed"


_WORK_REFERENCE_KEY = object()


@dataclass(frozen=True, init=False)
class WorkRef:
    """Observed work and its producer lifetime, without input or cleanup rights."""

    scope: ControlRef
    owner: ShellRef | WindowRef
    identity: str
    state: str

    def __init__(self, scope, owner, identity, state, *, _key=None):
        if _key is not _WORK_REFERENCE_KEY:
            raise UnsupportedOutcome("work references require a complete producer observation")
        for name, value in (("scope", scope), ("owner", owner),
                            ("identity", identity), ("state", state)):
            object.__setattr__(self, name, value)

    def check(self):
        _ref_token(self.scope).check()
        _ref_token(self.owner).check()


@dataclass(frozen=True)
class ObservedWorkCompleted:
    """Follow the same observed work without requiring another input action."""
    target: WorkRef
    result: WorkResult = WorkResult.SUCCEEDED


@dataclass(frozen=True)
class NewWorkCompleted:
    """Newly admitted work reaching its declared terminal result (pending/needs-input never complete
    it). Compares producer identity against the pre-action snapshot, so it does not rule out
    uncorrelated concurrent input.
    """
    target: ControlRef
    result: WorkResult = WorkResult.SUCCEEDED


@dataclass(frozen=True)
class PendingWorkCompleted:
    """Pre-action observation must hold pending/needs-input work whose exact identity reaches the
    declared result; a replacement, stale receipt, or unrelated new operation cannot satisfy this.
    """
    target: ControlRef
    result: WorkResult = WorkResult.SUCCEEDED


@dataclass(frozen=True)
class FieldValue:
    target: ControlRef
    expected: str
    #: Allow expected text with repeated runs (a loaded desktop can delay key-release by ~1s so the
    #: client's repeat timer fires). Only the field replacement chain sets this, then retypes the
    #: exact text over it.
    keys_may_repeat: bool = False


def collapse_repeated_keys(text: str) -> str:
    return "".join(character for index, character in enumerate(text)
                   if index == 0 or text[index - 1] != character)


def typed_with_repeated_keys(value: str, expected: str) -> bool:
    return (len(value) >= len(expected)
            and collapse_repeated_keys(value) == collapse_repeated_keys(expected))


@dataclass(frozen=True)
class TextSelection:
    """Selection offsets are UTF-8 bytes, matching the producer's editor."""
    target: ControlRef
    anchor: int
    cursor: int


@dataclass(frozen=True)
class ExclusiveSelection:
    target: ControlRef
    members: tuple[ControlRef, ...]


@dataclass(frozen=True)
class WindowState:
    target: WindowRef
    mapped: bool | None = None
    focused: bool | None = None


@dataclass(frozen=True)
class WindowGone:
    target: WindowRef


@dataclass(frozen=True)
class WindowsOrdered:
    left: WindowRef
    right: WindowRef
    axis: str = "x"


@dataclass(frozen=True)
class NewApplication:
    """New launch of application (mapped window unless require_window=False); a launch never implies
    keyboard focus. App-requested launches only get focus within FOREGROUND_LAUNCH_MICROS
    (crates/seeddesk-desktop/src/desktop/foreground.rs), so call GiveKeyboard explicitly (enforced
    by scripts/launch_focus_check.py).
    """

    application: str
    require_window: bool = True


@dataclass(frozen=True)
class ReceiverState:
    receiver: ReceiverRef
    fields: tuple[tuple[str, object], ...]
    fresh: bool = True

    def __post_init__(self):
        # Accept JSON arrays at construction, but retain immutable expectations
        # while an input is pending. Callers cannot change its result midway.
        if type(self.fields) is tuple:
            object.__setattr__(self, "fields", tuple(
                (entry[0], _immutable_expected(entry[1])) if type(entry) is tuple and len(entry) == 2
                else entry for entry in self.fields))


@dataclass(frozen=True)
class AllOf:
    outcomes: tuple[OutcomeSpec, ...]


OutcomeSpec = (ControlFlags | ControlPresent | VisibleText | FieldValue | TextSelection
               | ExclusiveSelection | WindowState | WindowGone | WindowsOrdered
               | NewApplication | ReceiverState | ModalPresent | TextContent | ControlLabel | ResourceIdentity | LocationState | ModalState | NewWorkCompleted | PendingWorkCompleted | ObservedWorkCompleted | AuthenticationCondition | AllOf)


class EvaluationStatus(Enum):
    SATISFIED = "satisfied"
    PENDING = "pending"
    INVALID = "invalid"


@dataclass(frozen=True)
class Evidence:
    token: ObservationToken
    semantic: tuple[str, ...]
    domains: tuple[str, ...]
    windows: tuple[WindowRef, ...] = ()
    outcome: object = None
    applications: tuple[ApplicationInstance, ...] = ()
    authentications: tuple[AuthenticationSnapshot, ...] = ()


@dataclass(frozen=True)
class Evaluation:
    status: EvaluationStatus
    evidence: Evidence | None = None
    reason: str | None = None
    proves_not_satisfied: bool = False


_FIELD_SNAPSHOT_KEY = object()


@dataclass(frozen=True, init=False)
class FieldSnapshot:
    """One owned, complete field sample; no reservation of later editor state."""

    target: ControlRef
    text: str
    anchor: int
    cursor: int
    token: ObservationToken
    evidence: Evidence

    def __init__(self, target, text, anchor, cursor, token, evidence, *, _key=None):
        if _key is not _FIELD_SNAPSHOT_KEY:
            raise UnsupportedOutcome("field snapshots require a validated producer observation")
        for name, value in (("target", target), ("text", text), ("anchor", anchor),
                            ("cursor", cursor), ("token", token), ("evidence", evidence)):
            object.__setattr__(self, name, value)

    def check(self):
        self.token.check()


def observe_field(target: ControlRef, observation: Observation) -> FieldSnapshot | None:
    validate_outcome(FieldValue(target, ""), "observe", target, observation)
    nodes = _nodes(target, observation)
    if not nodes:
        return None
    value = _text_value(nodes[0], selection=True)
    selected = value["selection"]
    spec = AllOf((FieldValue(target, value["text"]),
                  TextSelection(target, selected["anchor"], selected["cursor"])))
    result = evaluate(spec, observation)
    if result.status is not EvaluationStatus.SATISFIED or result.evidence is None:
        raise UnsupportedOutcome("the current field does not have complete typed evidence")
    return FieldSnapshot(target, value["text"], selected["anchor"], selected["cursor"],
                         observation.token, result.evidence, _key=_FIELD_SNAPSHOT_KEY)


def receiver_references(spec: OutcomeSpec) -> tuple[ReceiverRef, ...]:
    result = []
    for atom in _atoms(spec):
        if type(atom) is ReceiverState:
            if type(atom.receiver) is not ReceiverRef:
                raise UnsupportedOutcome("receiver state requires a registered receiver identity")
            if atom.receiver not in result:
                result.append(atom.receiver)
    return tuple(result)


def validate_outcome(spec: OutcomeSpec, action_family: str, target: object,
                     observation: Observation) -> None:
    if action_family not in {"press", "touch_press", "key_chord", "enter_text", "submit_line", "give_keyboard",
                             "observe", "authentication_touch_submit",
                             *(step.value for step in AuthenticationStep)}:
        raise UnsupportedOutcome("unknown input action family")
    if action_family in {"press", "touch_press", "enter_text"} and type(target) is not ControlRef:
        raise UnsupportedOutcome("this input family requires an owned control")
    if action_family == "key_chord" and type(target) not in {ControlRef, WindowRef, ShellRef}:
        raise UnsupportedOutcome("a chord requires an owned control, window or shell")
    if action_family == "submit_line" and type(target) is not WindowRef:
        raise UnsupportedOutcome("a terminal line requires its owned canonical window")
    if action_family == "give_keyboard" and (
            type(target) is not WindowRef or type(spec) is not WindowState or spec.target != target
            or spec.focused is not True or spec.mapped is False):
        raise UnsupportedOutcome("giving the keyboard completes only on that owned window's own focus")
    _validate_ref(target, observation)
    atoms = _atoms(spec)
    if action_family != "observe" and any(type(atom) is ObservedWorkCompleted for atom in atoms):
        raise UnsupportedOutcome("observed work is passive evidence, not an input completion contract")
    if (action_family != "observe" and not action_family.startswith("authentication_")
            and any(type(atom) is AuthenticationCondition for atom in atoms)):
        raise UnsupportedOutcome("authentication requires its private closed operation")
    if action_family.startswith("authentication_"):
        if type(target) is not AuthenticationRef or len(atoms) != 1:
            raise UnsupportedOutcome("authentication requires one owned closed outcome")
        atom = atoms[0]
        if type(atom) is not AuthenticationCondition or atom.target != target:
            raise UnsupportedOutcome("authentication outcome names another conversation")
        admitted = {
            AuthenticationStep.RESET.value: atom.phase is AuthenticationPhase.IDLE
                and atom.reset_sequence is not None,
            AuthenticationStep.BEGIN.value: atom.phase is AuthenticationPhase.PROMPT
                and atom.masked is True and atom.reset_sequence is not None,
            "authentication_touch_submit": atom.phase is AuthenticationPhase.INACTIVE
                and atom.result is AuthenticationResult.ACCEPTED and atom.attempt is not None
                and atom.prompt is not None and atom.reset_sequence is not None,
            AuthenticationStep.SUBMIT.value: atom.phase is AuthenticationPhase.INACTIVE
                and atom.result is AuthenticationResult.ACCEPTED and atom.attempt is not None
                and atom.prompt is not None and atom.reset_sequence is not None,
        }[action_family]
        if not admitted:
            raise UnsupportedOutcome("authentication input lacks its exact completion condition")
    for atom in atoms:
        _validate_atom(atom, observation)
        for reference in _references(atom):
            _validate_ref(reference, observation)
            if (action_family != "observe" and not isinstance(atom, ModalPresent)
                    and not (isinstance(atom, WindowsOrdered) and
                             any(_scope(target) == _scope(item) for item in (atom.left, atom.right)))
                    and not _compatible(target, reference)):
                raise UnsupportedOutcome("the outcome belongs to a different input scope")
        if isinstance(atom, (ControlFlags, FieldValue, TextSelection, ExclusiveSelection)):
            controls = atom.members if isinstance(atom, ExclusiveSelection) else (atom.target,)
            for control in controls:
                if isinstance(atom, (FieldValue, TextSelection)) and control.selector.control_id is None:
                    raise UnsupportedOutcome("text outcomes require a stable provider control identity")
                nodes = _nodes(control, observation)
                if not nodes:
                    continue  # The executor waits; absent evidence authorizes no input.
                interaction = nodes[0].get("interaction", {})
                if (isinstance(atom, (ControlFlags, ExclusiveSelection))
                        and interaction.get("interactive") is False):
                    # A present control with interactive=False (e.g. listing rows reloading after a
                    # paste) publishes no flags; treat as unknown/pending so the executor waits
                    # rather than failing the contract.
                    continue
                if isinstance(atom, ControlFlags):
                    for name, _ in _flags(atom):
                        if type(interaction.get(name)) is not bool:
                            raise UnsupportedOutcome(f"the control does not publish {name}")
                elif isinstance(atom, ExclusiveSelection):
                    if type(interaction.get("selected")) is not bool:
                        raise UnsupportedOutcome("the group does not publish every selected flag")
                else:
                    _text_value(nodes[0], selection=isinstance(atom, TextSelection))
    if action_family != "observe":
        for atom in atoms:
            if isinstance(atom, (NewWorkCompleted, PendingWorkCompleted)):
                state = _scope_value(atom.target, observation)
                if state is None:
                    raise IncompleteWorkSnapshot("work requires a complete current owner snapshot before input")
                work = state["work"]
                pending = work is not None and work["state"] in {"pending", "needs_input"}
                if isinstance(atom, PendingWorkCompleted):
                    if not pending:
                        raise UnsupportedOutcome("confirmation requires an already pending unit of work")
                elif pending:
                    raise UnsupportedOutcome("another admitted unit of work is already pending")
    if action_family == "enter_text" and not any(
            isinstance(atom, FieldValue) and atom.target == target for atom in atoms):
        raise UnsupportedOutcome("text input requires the exact field value outcome; focus is insufficient")
    if action_family == "submit_line":
        receipts = tuple(atom for atom in atoms if type(atom) is ReceiverState)
        launches = tuple(atom for atom in atoms if type(atom) is NewApplication)
        if len(receipts) != 1 or len(launches) > 1 or len(atoms) != len(receipts) + len(launches):
            raise UnsupportedOutcome("terminal submission requires one shell receipt and at most one native launch")
        receipt = receipts[0]
        if (receipt.receiver.owner != target or not receipt.fresh
                or receipt.receiver.kind not in _TERMINAL_PHASES):
            raise UnsupportedOutcome("terminal submission requires its exact registered shell receiver")
        fields = dict(receipt.fields)
        phase = _TERMINAL_PHASES[receipt.receiver.kind]
        if fields.get("phase") != phase or fields.get("nonce") != receipt.receiver.nonce:
            raise UnsupportedOutcome("terminal submission requires the exact phase and producer nonce")
        if receipt.receiver.kind is not ReceiverKind.TERMINAL_COMMAND:
            if launches:
                raise UnsupportedOutcome("terminal readiness or admission cannot acquire a business launch")
            if set(fields) != {"phase", "nonce"}:
                raise UnsupportedOutcome("terminal readiness or admission has no business completion fields")
        elif (type(fields.get("status")) is not int or fields["status"] != 0
                or fields.get("business_present") is not True):
            raise UnsupportedOutcome("terminal command completion requires success and its business result")
        if launches:
            current = _receiver(receipt.receiver, observation)
            if current is None or current.state["phase"] != "pending":
                raise UnsupportedOutcome("terminal launch requires its uncompleted matching command receipt before input")


def action_ready(action_family: str, target: object, observation: Observation) -> Evaluation:
    """Mandatory current-state input readiness (not a focus reservation; preparing a target must not
    secretly focus or select text). ShellRef names only the global route; the adapter admits the
    exact global chord.
    """
    try:
        _validate_ref(target, observation)
        if action_family.startswith("authentication_"):
            if type(target) is not AuthenticationRef:
                raise UnsupportedOutcome("authentication requires an owned conversation")
            value = observe_authentication(observation, target)
            if value is None:
                return _result(observation, "authentication", ("missing",), None)
            ready = {
                AuthenticationStep.RESET.value: value.phase is not AuthenticationPhase.INACTIVE,
                AuthenticationStep.BEGIN.value: value.phase is AuthenticationPhase.IDLE and value.can_begin,
                "authentication_touch_submit": value.phase is AuthenticationPhase.PROMPT
                    and value.masked is True and value.input_ready,
                AuthenticationStep.SUBMIT.value: value.phase is AuthenticationPhase.PROMPT
                    and value.masked is True and value.input_ready,
            }.get(action_family)
            if ready is None:
                raise UnsupportedOutcome("unknown authentication input family")
            return _result(observation, "authentication", (action_family, ready), ready)
        if action_family not in {"press", "touch_press", "key_chord", "enter_text", "submit_line", "give_keyboard"}:
            raise UnsupportedOutcome("unknown input action family")
        if type(target) is ShellRef:
            if action_family != "key_chord":
                raise UnsupportedOutcome("only a registered global chord targets the shell route")
            return _result(observation, "shell", ("global_route", target.session), True)
        if type(target) is WindowRef:
            if action_family == "give_keyboard":
                # The window switcher reaches a mapped window, whoever holds the keyboard.
                return evaluate(WindowState(target, mapped=True), observation)
            if action_family not in {"key_chord", "submit_line"}:
                raise UnsupportedOutcome("this input family requires a control")
            return evaluate(WindowState(target, mapped=True, focused=True), observation)
        if type(target) is not ControlRef:
            raise UnsupportedOutcome("input requires an owned destination")
        if action_family == "submit_line":
            raise UnsupportedOutcome("terminal line submission requires an owned window")
        flags = (ControlFlags(target, enabled=True, supports_press=True) if action_family in {"press", "touch_press"}
                 else ControlFlags(target, enabled=True, focused=True))
        validate_outcome(flags, "observe", target, observation)
        result = evaluate(flags, observation)
        if action_family == "enter_text":
            if target.selector.control_id is None:
                raise UnsupportedOutcome("text input requires a stable provider control identity")
            nodes = _nodes(target, observation)
            if nodes:
                _text_value(nodes[0], selection=True)
        if action_family not in {"press", "touch_press"} and target.selector.window is not None:
            desktop = _desktop(observation)
            window = None if desktop is None else next((row for row in desktop["windows"]
                if row["id"] == target.selector.window), None)
            if window is not None and window.get("application_id") != target.selector.application:
                raise StaleObservation("the input window changed its application")
            focused = (window.get("mapped") is True and window.get("focused") is True
                       if window is not None else False if desktop is not None
                       and desktop.get("windows_complete") is True else None)
            window_result = _result(observation, "desktop", ("input_window", target.selector.window, focused), focused)
            return _combine(observation, (result, window_result), ("action_ready", action_family, target))
        return result
    except (ValueError, TypeError, KeyError, RuntimeError) as error:
        return Evaluation(EvaluationStatus.INVALID, reason=str(error))


def evaluate(spec: OutcomeSpec, observation: Observation, *,
             baseline: Observation | None = None) -> Evaluation:
    try:
        observation.token.check()
        atoms = _atoms(spec)
        results = []
        for atom in atoms:
            _validate_atom(atom, observation)
            for reference in _references(atom):
                _validate_ref(reference, observation)
            results.append(_evaluate_atom(atom, observation, baseline))
        return _combine(observation, results, spec)
    except (ValueError, TypeError, KeyError, RuntimeError) as error:
        return Evaluation(EvaluationStatus.INVALID, reason=str(error))


def changed(before: Evaluation, after: Evaluation) -> bool:
    """A later observation is not, by itself, a semantic transition witness."""
    if before.evidence is not None:
        before.evidence.token.check()
    if after.evidence is not None:
        after.evidence.token.check()
    return (after.status is EvaluationStatus.SATISFIED and before.proves_not_satisfied
            and before.evidence is not None and after.evidence is not None
            and before.evidence.token == after.evidence.token
            and before.evidence.outcome is not None
            and before.evidence.outcome == after.evidence.outcome)


def _combine(observation, results, outcome):
    results = tuple(islice(results, 33))
    if not 1 <= len(results) <= 32:
        raise UnsupportedOutcome("combined evidence requires a bounded nonempty set of facts")
    invalid = next((result for result in results if result.status is EvaluationStatus.INVALID), None)
    if invalid is not None:
        return invalid
    evidence = Evidence(observation.token,
                        tuple(fact for result in results for fact in result.evidence.semantic),
                        tuple(dict.fromkeys(domain for result in results for domain in result.evidence.domains)),
                        tuple(window for result in results for window in result.evidence.windows), outcome,
                        tuple(instance for result in results for instance in result.evidence.applications),
                        tuple(value for result in results for value in result.evidence.authentications))
    satisfied = all(result.status is EvaluationStatus.SATISFIED for result in results)
    return Evaluation(EvaluationStatus.SATISFIED if satisfied else EvaluationStatus.PENDING,
                      evidence, None if satisfied else "the declared outcome is not yet established",
                      any(result.proves_not_satisfied for result in results))


_ATOMIC = {ControlFlags, ControlPresent, VisibleText, FieldValue, TextSelection,
           ExclusiveSelection, WindowState, WindowGone, WindowsOrdered, NewApplication, ReceiverState,
           ModalPresent, TextContent, ControlLabel, ResourceIdentity, LocationState, ModalState, NewWorkCompleted, PendingWorkCompleted, ObservedWorkCompleted, AuthenticationCondition}
_FLAG_NAMES = ("enabled", "focused", "selected", "checked", "expanded", "supports_press")


def _atoms(spec, depth=0):
    if depth > 8:
        raise UnsupportedOutcome("outcome nesting exceeds its bound")
    if type(spec) in _ATOMIC:
        return (spec,)
    if type(spec) is not AllOf or not isinstance(spec.outcomes, tuple) or not 1 <= len(spec.outcomes) <= 32:
        raise UnsupportedOutcome("outcomes must be nonempty closed records, never callbacks")
    atoms = tuple(atom for child in spec.outcomes for atom in _atoms(child, depth + 1))
    if len(atoms) > 32:
        raise UnsupportedOutcome("too many outcome facts")
    return atoms


def _flags(spec):
    return tuple((name, getattr(spec, name)) for name in _FLAG_NAMES if getattr(spec, name) is not None)


def _references(spec):
    if type(spec) is ObservedWorkCompleted:
        if type(spec.target) is not WorkRef:
            raise UnsupportedOutcome("passive completion requires observed work")
        return spec.target.scope, spec.target.owner
    if isinstance(spec, ExclusiveSelection):
        return (spec.target, *spec.members)
    if isinstance(spec, WindowsOrdered):
        return (spec.left, spec.right)
    if isinstance(spec, ReceiverState):
        return (spec.receiver,)
    return (spec.target,) if hasattr(spec, "target") else ()


def _ref_token(reference):
    if type(reference) is ControlIntent:
        return _ref_token(reference.owner)
    if type(reference) is ControlRef:
        return reference.selector.observation
    if type(reference) is WindowRef:
        return reference.instance.observation
    if type(reference) in {ShellRef, ReceiverRef, AuthenticationRef}:
        return reference.token
    raise UnsupportedOutcome("an input reference must be an owned closed record")


def _validate_ref(reference, observation):
    token = _ref_token(reference)
    if token is None or not isinstance(token, ObservationToken):
        raise UnsupportedOutcome("the input reference has no observation lifetime")
    token.check()
    observation.token.check()
    if token != observation.token:
        raise StaleObservation("the input reference belongs to another guest or observer epoch")
    if type(reference) is ControlIntent:
        if type(reference.owner) not in {WindowRef, ShellRef}:
            raise UnsupportedOutcome("future presence requires an owned window or shell")
        _validate_ref(reference.owner, observation)
        if any(type(value) is not str or not value or len(value) > 96
               for value in (reference.role, reference.label)) or (
                reference.ancestor is not None and (type(reference.ancestor) is not tuple
                    or len(reference.ancestor) != 2 or any(type(value) is not str or not value
                        or len(value) > 96 for value in reference.ancestor))):
            raise UnsupportedOutcome("future presence requires bounded exact role, label and optional dialog")
    elif type(reference) is ControlRef:
        selector = reference.selector
        if (type(selector) is not Selector or not selector.from_observation or not selector.build
                or not selector.session or (selector.sources is None and not selector.ancestry)):
            raise UnsupportedOutcome("a control must retain its observed provider and leaf or parent scope")
        if observation.inventory is not None and observation.inventory.get("session_id") != selector.session:
            raise StaleObservation("the control belongs to another desktop session")
    elif type(reference) is WindowRef:
        if type(reference.instance) is not ApplicationInstance or reference.instance.window is None:
            raise UnsupportedOutcome("a window reference cannot name a headless launch")
        if observation.desktop is not None and observation.desktop.get("session_id") != reference.instance.session:
            raise StaleObservation("the window belongs to another desktop session")
    elif type(reference) is AuthenticationRef:
        if (type(reference.session) is not str or not reference.session
                or type(reference.build) is not str or not reference.build
                or type(reference.scope) is not str or len(reference.scope) != 32
                or any(c not in "0123456789abcdef" for c in reference.scope)):
            raise UnsupportedOutcome("authentication reference has invalid ownership")
        observe_authentication(observation, reference)
    elif type(reference) is ShellRef:
        if not reference.session:
            raise UnsupportedOutcome("a shell reference requires its broker session")
        for source in (observation.inventory, observation.desktop):
            if source is not None and source.get("session_id") != reference.session:
                raise StaleObservation("the shell belongs to another desktop session")
    else:
        if any(not isinstance(value, str) or not value or len(value) > 256 for value in
               (reference.namespace, reference.identity, reference.nonce, reference.schema)):
            raise UnsupportedOutcome("a receiver requires a bounded schema and owned nonce identity")
        if type(reference.kind) is not ReceiverKind:
            raise UnsupportedOutcome("a receiver requires a registered closed codec kind")
        if reference.owner is not None:
            if type(reference.owner) is not WindowRef:
                raise UnsupportedOutcome("a receiver window must be an owned canonical instance")
            _validate_ref(reference.owner, observation)
        elif reference.kind in _TERMINAL_PHASES:
            raise UnsupportedOutcome("a terminal receiver must belong to its exact window")


def _scope(reference):
    if type(reference) is ControlIntent:
        return _scope(reference.owner)
    if type(reference) is ControlRef:
        selector = reference.selector
        return selector.session, selector.application, selector.window
    if type(reference) is WindowRef:
        instance = reference.instance
        return instance.session, instance.application, instance.window
    if type(reference) in {ShellRef, AuthenticationRef}:
        return reference.session, "seeddesk-desktop", None
    return None


def _compatible(target, reference):
    # Registered external state is explicitly a different receiver. Other
    # windows require their own closed cross-owner outcome, never an arbitrary
    # condition that happens to hold in a background application.
    if type(reference) is ReceiverRef:
        return True
    wanted, actual = _scope(target), _scope(reference)
    return wanted is not None and actual is not None and wanted == actual


def _validate_atom(spec, observation):
    if type(spec) not in _ATOMIC:
        raise UnsupportedOutcome("unknown outcome record")
    for reference in _references(spec):
        _validate_ref(reference, observation)
    if type(spec) is ObservedWorkCompleted:
        if type(spec.result) is not WorkResult:
            raise UnsupportedOutcome("passive completion requires a declared terminal result")
        spec.target.check()
    if isinstance(spec, (ControlFlags, VisibleText, TextContent, ControlLabel, FieldValue, TextSelection, ExclusiveSelection, ResourceIdentity, LocationState, ModalState, NewWorkCompleted, PendingWorkCompleted)):
        if type(spec.target) is not ControlRef:
            raise UnsupportedOutcome("this outcome requires an actually observed control scope")
    if isinstance(spec, (WindowGone, WindowState)) and type(spec.target) is not WindowRef:
        raise UnsupportedOutcome("window outcomes require an owned canonical instance")
    if isinstance(spec, WindowsOrdered) and any(type(item) is not WindowRef for item in (spec.left, spec.right)):
        raise UnsupportedOutcome("window ordering requires two owned canonical instances")
    if isinstance(spec, ReceiverState) and type(spec.receiver) is not ReceiverRef:
        raise UnsupportedOutcome("receiver state requires a registered receiver identity")
    if isinstance(spec, AuthenticationCondition):
        if (type(spec.target) is not AuthenticationRef or type(spec.phase) is not AuthenticationPhase
                or any(value is not None and not _number(value)
                       for value in (spec.reset_sequence, spec.attempt))
                or (spec.prompt is not None and not _number(spec.prompt, positive=True))
                or (spec.masked is not None and type(spec.masked) is not bool)
                or (spec.result is not None and type(spec.result) is not AuthenticationResult)):
            raise UnsupportedOutcome("authentication condition has invalid typed ownership")
    if isinstance(spec, ControlFlags):
        if not _flags(spec) or any(type(value) is not bool for _, value in _flags(spec)):
            raise UnsupportedOutcome("control flags require explicit Boolean facts")
    elif isinstance(spec, ControlPresent):
        if type(spec.present) is not bool:
            raise UnsupportedOutcome("presence requires an explicit Boolean")
    elif isinstance(spec, (VisibleText, TextContent, ControlLabel, FieldValue)):
        if not isinstance(spec.expected, str) or len(spec.expected.encode("utf-8")) > MAX_FIELD_TEXT_BYTES:
            raise UnsupportedOutcome("text outcomes require bounded plain text")
        if isinstance(spec, (VisibleText, TextContent, ControlLabel)) and (not spec.expected or len(spec.expected) > 96):
            raise UnsupportedOutcome("visible text must fit the provider's exact label bound")
        if isinstance(spec, FieldValue) and (spec.target.selector.control_id is None
                or spec.target.selector.role not in _TEXT_ROLES):
            raise UnsupportedOutcome("field value requires a plain-text role and stable provider control identity")
        if isinstance(spec, FieldValue) and type(spec.keys_may_repeat) is not bool:
            raise UnsupportedOutcome("a field value's repeated-key allowance must be an explicit Boolean")
        if isinstance(spec, TextContent) and (spec.target.selector.control_id is None
                or spec.target.selector.role != "text"):
            raise UnsupportedOutcome("displayed text requires a stable read-only text slot")
        if isinstance(spec, ControlLabel) and spec.target.selector.control_id is None:
            raise UnsupportedOutcome("a displayed control label requires a stable provider control identity")
    elif isinstance(spec, ResourceIdentity):
        if (type(spec.expected) is not ResourceKey or spec.target.selector.control_id is None
                or spec.target.selector.role not in RESOURCE_ROLES
                or not spec.target.selector.ancestry):
            raise UnsupportedOutcome("resource identity requires its exact stable row and complete key")
    elif isinstance(spec, LocationState):
        if (type(spec.address) is not str or not spec.address
                or len(spec.address.encode("utf-8")) > MAX_FIELD_TEXT_BYTES
                or type(spec.state) is not ContentState
                or spec.target.selector.control_id is None
                or spec.target.selector.role not in {"list", "tree", "table", "document"}):
            raise UnsupportedOutcome("location state requires a bounded address and stable content container")
    elif isinstance(spec, (ModalState, NewWorkCompleted, PendingWorkCompleted)):
        if (spec.target.selector.role not in {"window", "output"}
                or spec.target.selector.control_id is None):
            raise UnsupportedOutcome("window state requires an observed stable root control")
        if isinstance(spec, (NewWorkCompleted, PendingWorkCompleted)) and type(spec.result) is not WorkResult:
            raise UnsupportedOutcome("work completion requires an explicit supported terminal result")
        if isinstance(spec, ModalState):
            if (spec.title is not None and (type(spec.title) is not str
                    or not spec.title or len(spec.title) > 96)):
                raise UnsupportedOutcome("modal title must be exact bounded displayed text")
            if spec.identity is not None and (spec.title is None or not _modal_identity(spec.identity)):
                raise UnsupportedOutcome("a modal identity requires its exact title and producer identity")
    elif isinstance(spec, ModalPresent):
        if (type(spec.subjects) is not tuple or not 1 <= len(spec.subjects) <= 8
                or any(type(text) is not str or not text or len(text) > 96 for text in spec.subjects)
                or len(set(spec.subjects)) != len(spec.subjects)):
            raise UnsupportedOutcome("a modal requires a bounded distinct set of visible subject labels")
        if type(spec.target) is not ControlIntent or spec.target.role != "dialog":
            raise UnsupportedOutcome("a modal requires an exact dialog intent inside an owned window or shell")
    elif isinstance(spec, TextSelection):
        if any(type(value) is not int or value < 0 for value in (spec.anchor, spec.cursor)):
            raise UnsupportedOutcome("text selection requires nonnegative UTF-8 byte offsets")
        if spec.target.selector.control_id is None or spec.target.selector.role not in _TEXT_ROLES:
            raise UnsupportedOutcome("text selection requires a plain-text role and stable provider control identity")
    elif isinstance(spec, ExclusiveSelection):
        if (not isinstance(spec.members, tuple) or not 2 <= len(spec.members) <= 16
                or any(type(member) is not ControlRef for member in spec.members)
                or spec.target not in spec.members or len(set(spec.members)) != len(spec.members)):
            raise UnsupportedOutcome("exclusive selection requires a closed distinct member set")
        selected = spec.target.selector
        if not selected.ancestry:
            raise UnsupportedOutcome("an exclusive group must have an observed parent")
        if any(member.selector.role != selected.role or member.selector.ancestry != selected.ancestry
               or _scope(member) != _scope(spec.target) for member in spec.members):
            raise UnsupportedOutcome("exclusive members must share one role, parent and provider")
    elif isinstance(spec, WindowState):
        flags = (spec.mapped, spec.focused)
        if all(flag is None for flag in flags) or any(flag is not None and type(flag) is not bool for flag in flags):
            raise UnsupportedOutcome("window state requires explicit Boolean facts")
    elif isinstance(spec, WindowsOrdered):
        if spec.axis not in {"x", "y"} or spec.left == spec.right:
            raise UnsupportedOutcome("window ordering requires two windows and a declared axis")
    elif isinstance(spec, NewApplication):
        if (not isinstance(spec.application, str) or not spec.application or len(spec.application) > 256
                or type(spec.require_window) is not bool):
            raise UnsupportedOutcome("a new application requires a valid launch/window request")
    elif isinstance(spec, ReceiverState):
        if (not isinstance(spec.fields, tuple) or not 1 <= len(spec.fields) <= 32
                or type(spec.fresh) is not bool):
            raise UnsupportedOutcome("receiver state requires bounded exact schema fields")
        names = []
        for field in spec.fields:
            if (not isinstance(field, tuple) or len(field) != 2 or not isinstance(field[0], str)
                    or not field[0] or len(field[0]) > 128):
                raise UnsupportedOutcome("receiver fields must name exact top-level schema properties")
            names.append(field[0])
            _json(field[1])
        if len(set(names)) != len(names):
            raise UnsupportedOutcome("receiver state repeats a field")
        if spec.fresh and ("nonce", spec.receiver.nonce) not in spec.fields:
            raise UnsupportedOutcome("fresh receiver evidence requires its exact producer nonce field")


def _json(value):
    encoded = json.dumps(value, sort_keys=True, ensure_ascii=True, allow_nan=False, separators=(",", ":"))
    if len(encoded) > 32768:
        raise UnsupportedOutcome("an outcome fact exceeds its bound")
    return encoded


def _immutable_expected(value, depth=0):
    if depth > 8:
        raise UnsupportedOutcome("receiver field nesting exceeds its bound")
    if value is None or type(value) in {str, bool, int, float}:
        _json(value)
        return value
    if type(value) in {tuple, list} and len(value) <= 128:
        return tuple(_immutable_expected(item, depth + 1) for item in value)
    raise UnsupportedOutcome("receiver field expectations must be immutable scalars or bounded arrays")


def _ui(observation):
    inventory = observation.inventory
    if inventory is None:
        return None
    if (not isinstance(inventory, dict) or not isinstance(inventory.get("session_id"), str)
            or not isinstance(inventory.get("sources"), list)
            or len(inventory["sources"]) > MAX_UI_INVENTORY_SOURCES):
        raise ValueError("semantic observation has no bounded provider inventory")
    for source in inventory["sources"]:
        if (not isinstance(source, dict) or not isinstance(source.get("nodes"), list)
                or len(source["nodes"]) > MAX_PROVIDER_INVENTORY_NODES):
            raise ValueError("semantic observation has no bounded node collection")
        if any(type(node) is not dict or type(node.get("role")) is not str
               or type(node.get("label")) is not str or type(node.get("interaction", {})) is not dict
               for node in source["nodes"]):
            raise ValueError("semantic observation contains an invalid node")
    if sum(len(source["nodes"]) for source in inventory["sources"]) > MAX_UI_INVENTORY_NODES:
        raise ValueError("semantic observation exceeds its aggregate node bound")
    return inventory


def _nodes(reference, observation):
    inventory = _ui(observation)
    return [] if inventory is None else _selector(reference, observation).matching(inventory)


def _selector(reference, observation):
    if type(reference) is ControlRef:
        return reference.selector
    if type(reference) is not ControlIntent:
        raise UnsupportedOutcome("presence requires a bound control or an owned future intent")
    owner = reference.owner
    build = None
    if type(owner) is WindowRef:
        _window(owner, observation)  # Reject a reported reused canonical identity.
        application, window, session = owner.instance.application, owner.instance.window, owner.instance.session
    else:
        application, window, session = "seeddesk-desktop", None, owner.session
    inventory = _ui(observation)
    sources = [] if inventory is None else [source for source in inventory["sources"]
        if source.get("application_id") == application and source.get("window") == window]
    if len(sources) == 1:
        build = sources[0].get("build_id")
    # Both owners name one provider scope. Its positively observed build allows
    # local completeness, including when unrelated sources were clipped.
    # This intent resolves anew in each observation; only ControlRef pins build.
    return Selector(application, reference.role, reference.label, window=window,
                    build=build,
                    observation=_ref_token(reference), session=session,
                    ancestor=reference.ancestor)


def _complete_absence(selector, observation):
    inventory = _ui(observation)
    return inventory is not None and selector.absent(inventory)


def _text_value(node, *, selection=False):
    value = node.get("value")
    if (node.get("role") not in _TEXT_ROLES or not isinstance(value, dict) or value.get("kind") != "text"
            or value.get("complete") is not True or not isinstance(value.get("text"), str)
            or len(value["text"].encode("utf-8")) > MAX_FIELD_TEXT_BYTES):
        raise UnsupportedOutcome("the field has no complete observable plain-text value")
    selected = value.get("selection")
    if selection:
        if not isinstance(selected, dict) or set(selected) != {"anchor", "cursor"}:
            raise UnsupportedOutcome("the field does not publish its text selection")
        boundaries = {0}
        offset = 0
        for character in value["text"]:
            offset += len(character.encode("utf-8"))
            boundaries.add(offset)
        if any(type(selected[name]) is not int or selected[name] not in boundaries for name in selected):
            raise ValueError("field selection is not at valid UTF-8 byte boundaries")
    return value


def _result(observation, domain, fact, satisfied=None, *, windows=(), applications=(), authentications=()):
    return Evaluation(EvaluationStatus.SATISFIED if satisfied is True else EvaluationStatus.PENDING,
                      Evidence(observation.token, (_json(fact),), (domain,), tuple(windows),
                               applications=tuple(applications), authentications=tuple(authentications)),
                      None if satisfied is True else "outcome unknown" if satisfied is None else "outcome not yet satisfied",
                      satisfied is False)


def _desktop(observation):
    value = observation.desktop
    if value is None:
        return None
    if (not isinstance(value, dict) or type(value.get("schema")) is not int or value["schema"] != 1
            or not isinstance(value.get("session_id"), str) or not value["session_id"]):
        raise ValueError("canonical observation has no supported session")
    for kind in ("windows", "launches"):
        rows = value.get(kind)
        total = value.get(kind + "_total")
        if (not isinstance(rows, list) or len(rows) > 4096 or type(total) is not int
                or total < len(rows) or (value.get(kind + "_complete") is True and total != len(rows))):
            raise ValueError("canonical observation has an invalid collection")
    launches = {}
    for launch in value["launches"]:
        if (type(launch) is not dict or type(launch.get("serial")) is not int or launch["serial"] <= 0
                or type(launch.get("application_id")) is not str or not launch["application_id"]):
            raise ValueError("canonical observation has invalid launch identity")
        ApplicationObserver.process(launch)
        launches[launch["serial"]] = launch["application_id"]
    for window in value["windows"]:
        if (type(window) is not dict or type(window.get("id")) is not int or window["id"] <= 0
                or any(type(window.get(flag)) is not bool for flag in ("mapped", "focused"))):
            raise ValueError("canonical observation has invalid window identity or state")
        serial = window.get("launch_serial")
        if serial is not None and (type(serial) is not int or serial <= 0
                or (serial in launches and launches[serial] != window.get("application_id"))
                or (value.get("launches_complete") is True and serial not in launches)):
            raise ValueError("canonical window has no matching application launch")
        ApplicationObserver.process(window, field="client_process")
    if len({row.get("id") for row in value["windows"]}) != len(value["windows"]):
        raise ValueError("canonical observation repeats a window")
    if len({row.get("serial") for row in value["launches"]}) != len(value["launches"]):
        raise ValueError("canonical observation repeats a launch")
    return value


def _window(reference, observation):
    value = _desktop(observation)
    if value is None:
        return None, False
    instance = reference.instance
    found = next((window for window in value["windows"] if window.get("id") == instance.window), None)
    if found is not None and (found.get("launch_serial") != instance.launch_serial
                              or found.get("application_id") != instance.application):
        raise StaleObservation("the canonical window was reused for another launch")
    if found is not None:
        client = ApplicationObserver.process(found, field="client_process")
        if client is not None and instance.client_process is not None and client != instance.client_process:
            raise StaleObservation("the canonical window changed its native peer process")
    return found, value.get("windows_complete") is True


def _receiver(reference, observation):
    matches = [item for item in observation.receivers if item.receiver == reference]
    if len(matches) > 1:
        raise ValueError("a receiver observation repeats its owned identity")
    if not matches:
        return None
    value = matches[0]
    if type(value.sequence) is not int or value.sequence < 0 or not isinstance(value.state, dict):
        raise ValueError("receiver observation has invalid typed state")
    _json(value.state)
    if reference.kind in _TERMINAL_PHASES:
        phase = value.state.get("phase")
        expected = _TERMINAL_PHASES[reference.kind]
        if value.state.get("nonce") != reference.nonce or phase not in {"pending", expected}:
            raise ValueError("terminal receiver has a foreign request or unsupported phase")
        if LINES_WITHOUT_EFFECT in value.state and (
                phase != "pending" or type(value.state[LINES_WITHOUT_EFFECT]) is not int
                or value.state[LINES_WITHOUT_EFFECT] < 1):
            raise ValueError("terminal receiver counts lines without effect outside a pending submission")
        if reference.kind is ReceiverKind.TERMINAL_STARTED:
            keys = {"phase", "nonce"} if phase == "pending" else {
                "phase", "nonce", "shell_pid", "shell_start_ticks", "tty"}
            if set(value.state) - {LINES_WITHOUT_EFFECT} != keys:
                raise ValueError("terminal admission has unexpected completion fields")
        if phase == expected:
            if (type(value.state.get("shell_pid")) is not int or value.state["shell_pid"] <= 0
                    or type(value.state.get("shell_start_ticks")) is not int or value.state["shell_start_ticks"] < 0
                    or type(value.state.get("tty")) is not int or value.state["tty"] == 0):
                raise ValueError("terminal receiver has no complete shell identity")
            if reference.kind is ReceiverKind.TERMINAL_COMMAND and (
                    type(value.state.get("status")) is not int or not 0 <= value.state["status"] <= 255
                    or type(value.state.get("business_present")) is not bool):
                raise ValueError("terminal receiver has no exact status and business observation")
    return value


def lines_without_effect(spec: OutcomeSpec, observation: Observation) -> int:
    """Count of shell-consumed lines that did not start the command (0 if none reported). Only these
    may be retyped: a started line claims its body first (never double-runs), and a still-waiting
    line is never retyped.
    """
    for atom in _atoms(spec):
        if type(atom) is ReceiverState and atom.receiver.kind in _TERMINAL_PHASES:
            current = _receiver(atom.receiver, observation)
            return 0 if current is None else current.state.get(LINES_WITHOUT_EFFECT, 0)
    return 0


def observe_authentication(observation, target=None):
    """Read an explicit provider snapshot; truncated node absence proves nothing."""
    inventory = _ui(observation)
    if inventory is None:
        return None
    sources = [source for source in inventory["sources"]
               if source.get("application_id") == "seeddesk-desktop" and source.get("window") is None]
    if len(sources) != 1:
        raise UnsupportedOutcome("authentication requires the exact shell provider")
    source = sources[0]
    if source.get("status") not in {"complete", "truncated"}:
        return None
    wire = source.get("authentication")
    if wire is None:
        return None
    build, session = source.get("build_id"), inventory.get("session_id")
    if (type(build) is not str or not build or build != inventory.get("desktop_build_id")
            or type(session) is not str or not session):
        raise UnsupportedOutcome("authentication observation has no exact shell ownership")
    if target is None:
        if type(wire) is not dict:
            raise UnsupportedOutcome("authentication observation has no typed producer snapshot")
        target = AuthenticationRef(observation.token, session, build, wire.get("scope"))
    if (type(target) is not AuthenticationRef or target.token != observation.token
            or target.session != session or target.build != build):
        raise StaleObservation("authentication observation changed its provider or epoch")
    target.token.check()
    return decode_authentication(target, wire)


def _authentication_condition(spec, observation):
    value = observe_authentication(observation, spec.target)
    if value is None:
        return _result(observation, "authentication", ("missing",), None)
    attempt, prompt = value.attempt, value.prompt
    result = None
    if value.completion is not None:
        done_attempt, done_prompt, result = value.completion
        if spec.result is not None:
            attempt, prompt = done_attempt, done_prompt
            if (spec.result is AuthenticationResult.ACCEPTED and done_attempt == spec.attempt
                    and result is not AuthenticationResult.ACCEPTED):
                raise UnsupportedOutcome("the owned authentication attempt was not accepted")
    matched = (value.phase is spec.phase
        and (spec.reset_sequence is None or value.reset_sequence == spec.reset_sequence)
        and (spec.attempt is None or attempt == spec.attempt)
        and (spec.prompt is None or prompt == spec.prompt)
        and (spec.masked is None or value.masked is spec.masked)
        and (spec.result is None or result is spec.result))
    return _result(observation, "authentication", (
        value.target.scope, value.phase.value, value.reset_sequence, value.attempt,
        value.prompt, value.masked, value.input_ready, value.can_begin,
        None if value.completion is None else
        (value.completion[0], value.completion[1], value.completion[2].value)), matched,
        authentications=(value,))


def _modal_identity(value):
    return (type(value) is str and bool(value) and len(value.encode("utf-8")) <= 128
            and all(ord(char) >= 32 and not 127 <= ord(char) <= 159 for char in value))


def _work_identity(value):
    return (type(value) is str and value.isascii() and value.isdigit()
            and len(value) <= 20 and 0 < int(value) <= (1 << 64) - 1
            and str(int(value)) == value)


def _scope_value(target, observation):
    nodes = _nodes(target, observation)
    if not nodes or nodes[0].get("value") is None:
        return None
    value = nodes[0]["value"]
    if (type(value) is not dict or set(value) != {"kind", "complete", "modal", "work"}
            or value["kind"] != "scope" or type(value["complete"]) is not bool):
        raise UnsupportedOutcome("invalid whole-window observation")
    modal, work = value["modal"], value["work"]
    if modal is not None and (type(modal) is not dict or set(modal) != {"identity", "title"}
            or not _modal_identity(modal["identity"]) or type(modal["title"]) is not str
            or not modal["title"] or len(modal["title"]) > 96):
        raise UnsupportedOutcome("invalid modal lifetime observation")
    if work is not None and (type(work) is not dict or set(work) != {"identity", "state"}
            or not _work_identity(work["identity"])
            or work["state"] not in {"pending", "succeeded", "failed", "needs_input"}):
        raise UnsupportedOutcome("invalid accepted-work observation")
    if not value["complete"]:
        if modal is not None or work is not None:
            raise UnsupportedOutcome("an incomplete window snapshot must carry no invented facts")
        return None
    return value


def _owned_work_scope(scope, owner, observation):
    if type(scope) is not ControlRef or type(owner) not in {ShellRef, WindowRef}:
        raise UnsupportedOutcome("work observation requires its actual root and producer owner")
    _validate_ref(scope, observation)
    _validate_ref(owner, observation)
    if _scope(scope) != _scope(owner) or scope.selector.control_id is None:
        raise UnsupportedOutcome("work observation crossed its root's producer scope")
    expected_role = "output" if type(owner) is ShellRef else "window"
    if scope.selector.role != expected_role:
        raise UnsupportedOutcome("work observation requires a stable producer root")
    if type(owner) is WindowRef:
        instance = owner.instance
        if instance.client_process is None:
            raise UnsupportedOutcome("native work observation requires its actual client birth")
        window, _ = _window(owner, observation)
        if window is None or window.get("mapped") is not True:
            return None
        client = ApplicationObserver.process(window, field="client_process")
        if client is None:
            return None
        # _window rejects a different launch or client. Retain the launch root
        # too, even though it may exit while the same native client stays live.
        desktop = _desktop(observation)
        launch = next((row for row in desktop["launches"]
                       if row["serial"] == instance.launch_serial), None)
        if launch is None:
            return None
        root = ApplicationObserver.process(launch)
        if launch["application_id"] != instance.application or (
                root is not None and instance.process is not None and root != instance.process):
            raise StaleObservation("the observed work's native launch was replaced")
    return _scope_value(scope, observation)


def observe_work(scope, owner, observation):
    """Mint only from positively published work in one complete owned scope."""
    value = _owned_work_scope(scope, owner, observation)
    if value is None or value["work"] is None:
        return None
    work = value["work"]
    return WorkRef(scope, owner, work["identity"], work["state"], _key=_WORK_REFERENCE_KEY)


def _evaluate_atom(spec, observation, baseline):
    if type(spec) is ObservedWorkCompleted:
        reference = spec.target
        current = _owned_work_scope(reference.scope, reference.owner, observation)
        domain = f"observed-work:{reference.scope.selector.window}:{reference.scope.selector.control_id}"
        work = None if current is None else current["work"]
        if work is None:
            return _result(observation, domain, ("work", "unavailable"))
        if work["identity"] != reference.identity:
            raise StaleObservation("the observed unit of work was replaced")
        if reference.state in {"succeeded", "failed"} and work["state"] != reference.state:
            raise StaleObservation("the observed terminal work result changed")
        if work["state"] in {"succeeded", "failed"} and work["state"] != spec.result.value:
            raise UnsupportedOutcome("the observed work completed with a different terminal result")
        return _result(observation, domain, ("work", _json(work)), work["state"] == spec.result.value)
    if isinstance(spec, (ModalState, NewWorkCompleted, PendingWorkCompleted)):
        current = _scope_value(spec.target, observation)
        domain = f"window-state:{spec.target.selector.window}:{spec.target.selector.control_id}"
        if current is None:
            return _result(observation, domain, ("window", "unavailable"))
        if isinstance(spec, ModalState):
            modal = current["modal"]
            expected = (modal is None if spec.title is None else modal is not None
                        and modal["title"] == spec.title
                        and (spec.identity is None or modal["identity"] == spec.identity))
            return _result(observation, domain, ("modal", _json(modal)), expected)
        if baseline is None:
            raise UnsupportedOutcome("work completion requires the retained action baseline")
        before = _scope_value(spec.target, baseline)
        if before is None:
            return _result(observation, domain, ("work", "baseline_unavailable"))
        old, work = before["work"], current["work"]
        if isinstance(spec, PendingWorkCompleted):
            if old is None or old["state"] not in {"pending", "needs_input"}:
                raise UnsupportedOutcome("confirmation requires an already pending unit of work")
            if work is not None and work["identity"] != old["identity"]:
                raise StaleObservation("the pending unit of work was replaced")
            return _result(observation, domain, ("work", _json(work)),
                           work is not None and work["state"] == spec.result.value)
        if old is not None and old["state"] in {"pending", "needs_input"}:
            raise UnsupportedOutcome("another admitted unit of work is already pending")
        if old is not None and work is not None and int(work["identity"]) < int(old["identity"]):
            raise StaleObservation("the producer's accepted-work identity moved backwards")
        new = work is not None and (old is None or work["identity"] != old["identity"])
        return _result(observation, domain, ("work", _json(work)),
                       new and work["state"] == spec.result.value)
    if type(spec) is AuthenticationCondition:
        return _authentication_condition(spec, observation)
    if isinstance(spec, ModalPresent):
        nodes = _nodes(spec.target, observation)
        if not nodes:
            absent = _complete_absence(_selector(spec.target, observation), observation)
            return _result(observation, "modal", ("modal", spec.target.label, "absent"), False if absent else None)
        modal = nodes[0]
        if type(spec.target.owner) is ShellRef and not any(
                ancestor.get("role") == "output" and ancestor.get("region") is not None
                for ancestor in modal["provider_ancestors"]):
            raise ValueError("the shell modal has no observed output scope")
        owner_selector = _selector(spec.target, observation)
        # The observed dialog itself supplies the exact output/provider scope.
        # Text is matched beneath this node, never elsewhere in the same app.
        from .semantic_operations import _ancestor_identity
        ancestry = [*modal["provider_ancestors"], {key: modal.get(key) for key in ("role", "label", "sources")}]
        text_scope = replace(owner_selector, role="text", build=modal["provider_build_id"],
                             ancestry=_ancestor_identity(ancestry), ancestor=None)
        results = []
        for subject in spec.subjects:
            selector = replace(text_scope, label=subject)
            matched = selector.matching(_ui(observation))
            absent = _complete_absence(selector, observation) if not matched else False
            results.append(_result(observation, "modal", ("subject", subject, bool(matched)),
                                   bool(matched) if matched or absent else None))
        return _combine(observation, results, spec)
    if isinstance(spec, ResourceIdentity):
        nodes = _nodes(spec.target, observation)
        domain = f"resource:{spec.target.selector.application}:{spec.target.selector.window}:{spec.target.selector.control_id}"
        if not nodes or nodes[0].get("value") is None:
            return _result(observation, domain, ("resource", "unavailable"))
        if nodes[0].get("parent") is None:
            raise UnsupportedOutcome("resource identity has no actual row parent")
        key = decode_resource(nodes[0]["value"])
        if key is None:
            return _result(observation, domain, ("resource", "incomplete"))
        return _result(observation, domain, ("resource", key.namespace, key.identity, key.incarnation),
                       key == spec.expected)
    if isinstance(spec, LocationState):
        nodes = _nodes(spec.target, observation)
        domain = f"location:{spec.target.selector.window}:{spec.target.selector.control_id}"
        if not nodes or nodes[0].get("value") is None:
            return _result(observation, domain, ("location", "unavailable"))
        value = nodes[0]["value"]
        if (type(value) is not dict or set(value) != {"kind", "address", "complete", "state"}
                or value["kind"] != "location" or type(value["address"]) is not str
                or type(value["complete"]) is not bool
                or len(value["address"].encode("utf-8")) > MAX_FIELD_TEXT_BYTES
                or type(value["state"]) is not str
                or value["state"] not in {state.value for state in ContentState}
                or (value["complete"] and not value["address"])
                or (not value["complete"] and value["address"])):
            raise UnsupportedOutcome("invalid provider location observation")
        if not value["complete"]:
            return _result(observation, domain, ("location", "incomplete"))
        return _result(observation, domain, ("location", value["address"], value["state"]),
                       value["address"] == spec.address and value["state"] == spec.state.value)
    if isinstance(spec, (ControlFlags, ControlPresent, FieldValue, TextSelection, VisibleText, TextContent, ControlLabel)):
        reference = spec.target
        selector = _selector(reference, observation)
        if isinstance(spec, VisibleText):
            selector = replace(selector, role="text", label=spec.expected, sources=None, control_id=None)
            inventory = _ui(observation)
            nodes = [] if inventory is None else selector.matching(inventory)
        else:
            nodes = _nodes(reference, observation)
        absent = _complete_absence(selector, observation) if not nodes else False
        domain = f"ui:{selector.application}:{selector.window}:{selector.build}"
        if isinstance(spec, (ControlPresent, VisibleText)):
            present = bool(nodes)
            wanted = spec.present if isinstance(spec, ControlPresent) else True
            satisfied = present == wanted if present or absent else None
            return _result(observation, domain, (type(spec).__name__, selector.label, present if present or absent else None), satisfied)
        if not nodes:
            return _result(observation, domain, (type(spec).__name__, "missing"),
                           False if absent and not isinstance(spec, (TextContent, ControlLabel)) else None)
        if isinstance(spec, (TextContent, ControlLabel)):
            content = nodes[0].get("label")
            if type(content) is not str or len(content) > 96:
                raise ValueError("the text slot exceeds its displayed label bound")
            kind = "control_label" if isinstance(spec, ControlLabel) else "text_content"
            return _result(observation, domain, (kind, selector.control_id, content),
                           content == spec.expected)
        if isinstance(spec, ControlFlags):
            flags = tuple((name, nodes[0].get("interaction", {}).get(name)) for name, _ in _flags(spec))
            satisfied = None if any(type(value) is not bool for _, value in flags) else all(
                value is expected for (_, value), (_, expected) in zip(flags, _flags(spec)))
            return _result(observation, domain, ("flags", selector.label, flags), satisfied)
        value = _text_value(nodes[0], selection=isinstance(spec, TextSelection))
        if isinstance(spec, FieldValue):
            reached = value["text"] == spec.expected or (
                spec.keys_may_repeat and typed_with_repeated_keys(value["text"], spec.expected))
            return _result(observation, domain, ("field", selector.label, value["text"]), reached)
        selected = value["selection"]
        return _result(observation, domain, ("text_selection", selected["anchor"], selected["cursor"]),
                       (selected["anchor"], selected["cursor"]) == (spec.anchor, spec.cursor))
    if isinstance(spec, ExclusiveSelection):
        observed = []
        resolved = []
        for member in spec.members:
            nodes = _nodes(member, observation)
            flag = nodes[0].get("interaction", {}).get("selected") if nodes else None
            if type(flag) is not bool:
                return _result(observation, "ui-group", ("exclusive", "incomplete"))
            observed.append(flag)
            resolved.append(nodes[0])
        inventory = _ui(observation)
        wanted = spec.target.selector
        def leaf(node):
            return node.get("label"), node.get("control_id"), json.dumps(node.get("sources", []), sort_keys=True)
        reported = {leaf(node) for source in inventory["sources"]
                  if source.get("application_id") == wanted.application and source.get("window") == wanted.window
                  for node in source["nodes"] if node.get("role") == wanted.role}
        declared = {leaf(node) for node in resolved}
        for label, control_id, sources in reported - declared:
            if replace(wanted, label=label, sources=sources, control_id=control_id).matching(inventory):
                raise ValueError("the declared selection group reports an unknown member")
        selected = tuple(member == spec.target for member in spec.members)
        return _result(observation, f"ui-group:{wanted.application}:{wanted.window}",
                       ("exclusive", tuple(observed)), tuple(observed) == selected)
    if isinstance(spec, (WindowState, WindowGone)):
        window, complete = _window(spec.target, observation)
        if isinstance(spec, WindowGone):
            gone = window is None or window.get("mapped") is False
            known = complete or window is not None
            return _result(observation, "desktop", ("window_gone", spec.target.instance.window, gone), gone if known else None)
        if window is None:
            return _result(observation, "desktop", ("window_state", "missing"), False if complete else None)
        actual = tuple((name, window.get(name)) for name in ("mapped", "focused") if getattr(spec, name) is not None)
        satisfied = None if any(type(value) is not bool for _, value in actual) else all(
            value is getattr(spec, name) for name, value in actual)
        return _result(observation, "desktop", ("window_state", spec.target.instance.window, actual), satisfied)
    if isinstance(spec, WindowsOrdered):
        left, left_complete = _window(spec.left, observation)
        right, right_complete = _window(spec.right, observation)
        if left is None or right is None:
            return _result(observation, "desktop", ("window_order", "missing"), False if left_complete and right_complete else None)
        rectangles = (ApplicationObserver.rectangle(left), ApplicationObserver.rectangle(right))
        index = 0 if spec.axis == "x" else 1
        mapped = left.get("mapped") is True and right.get("mapped") is True
        return _result(observation, "desktop", ("window_order", rectangles), mapped and rectangles[0][index] < rectangles[1][index])
    if isinstance(spec, NewApplication):
        before = _desktop(baseline) if baseline is not None else None
        current = _desktop(observation)
        if before is None or current is None or any(
                value.get(kind + "_complete") is not True for value in (before, current) for kind in ("windows", "launches")):
            return _result(observation, "desktop", ("new_application", "incomplete"))
        if baseline.token != observation.token or before["session_id"] != current["session_id"]:
            raise StaleObservation("new application evidence crossed an observer or broker lifetime")
        old_windows = {row["id"]: row for row in before["windows"]}
        old_launches = {row["serial"]: row for row in before["launches"]}
        for row in current["windows"]:
            prior = old_windows.get(row["id"])
            if prior is not None and any(prior.get(key) != row.get(key)
                                         for key in ("application_id", "launch_serial")):
                raise StaleObservation("the canonical window identity changed across the launch")
        for row in current["launches"]:
            prior = old_launches.get(row["serial"])
            if prior is not None:
                old_process, process = ApplicationObserver.process(prior), ApplicationObserver.process(row)
                if prior["application_id"] != row["application_id"] or (
                        old_process is not None and process is not None and old_process != process):
                    raise StaleObservation("the canonical launch identity changed across the operation")
        excluded = {launch["serial"] for launch in before["launches"]}
        candidates = []
        for launch in current["launches"]:
            if launch["application_id"] != spec.application or launch["serial"] in excluded:
                continue
            windows = [window for window in current["windows"] if window.get("launch_serial") == launch["serial"]
                       and window.get("application_id") == spec.application and window.get("mapped") is True]
            for window in windows if spec.require_window else [None]:
                instance = ApplicationInstance(spec.application, current["session_id"], launch["serial"],
                    ApplicationObserver.process(launch), window["id"] if window else None, observation.token,
                    ApplicationObserver.rectangle(window), window.get("focused") is True if window else False,
                    ApplicationObserver.process(window, field="client_process") if window else None)
                candidates.append(instance)
        if len(candidates) > 1:
            raise ValueError("more than one new application instance matches")
        return _result(observation, "desktop", ("new_application", tuple((item.launch_serial, item.window) for item in candidates)),
                       bool(candidates), windows=tuple(WindowRef(item) for item in candidates if item.window is not None),
                       applications=candidates)
    if isinstance(spec, ReceiverState):
        current = _receiver(spec.receiver, observation)
        before = _receiver(spec.receiver, baseline) if baseline is not None else None
        if current is None:
            return _result(observation, "receiver", ("receiver", "missing"))
        if before is not None and current.sequence < before.sequence:
            raise StaleObservation("the owned receiver sequence moved backwards")
        fields = tuple((name, current.state.get(name)) for name, _ in spec.fields)
        exact = all(name in current.state and _json(current.state[name]) == _json(expected) for name, expected in spec.fields)
        mismatch = any(name in current.state and _json(current.state[name]) != _json(expected)
                       for name, expected in spec.fields)
        # A request already satisfied on entry stays satisfied; never invent a negative baseline
        # just because its sequence did not advance. Only an observed semantic negative requires
        # sequence progression (bound by producer nonce, not host read count).
        if spec.fresh and before is not None and exact and not all(
                name in before.state and _json(before.state[name]) == _json(expected)
                for name, expected in spec.fields) and current.sequence <= before.sequence:
            return _result(observation, "receiver:" + spec.receiver.schema,
                           ("receiver", spec.receiver.identity, "sequence_not_advanced"))
        return _result(observation, "receiver:" + spec.receiver.schema,
                       ("receiver", spec.receiver.identity, current.sequence, fields),
                       True if exact else False if mismatch else None)
    raise UnsupportedOutcome("unknown outcome record")
