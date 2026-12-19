"""
Only trusted adapters see dispatch permits; acknowledged input never completes an operation until
its outcome is observed.
To prevent accidental harness misuse, runners must pass restricted facades and never expose raw
Guest or adapter to scenario code.
"""
from __future__ import annotations

from copy import deepcopy
from contextlib import contextmanager
from contextvars import ContextVar
from dataclasses import dataclass, field, replace
import math
from threading import RLock
from typing import Protocol

from .authentication_types import AuthenticationInput
from .authentication_touch import AuthenticationTouchInput
from .touch_operations import TouchPress

from .operation import (
    Deadline, ObservationToken, StaleObservation, current_deadline, operation_scope,
)
from .scheduling import ENSURE_REPEAT_PRESS_SECONDS, observation_pause
from .semantic_operations import AmbiguousControl
from .wait_evidence import MAX_EVIDENCE_CHARACTERS, waiting_for
from .ui_outcomes import (
    ControlRef, WindowRef, ShellRef, Observation, OutcomeSpec, Evaluation, EvaluationStatus,
    Evidence, UnsupportedOutcome, IncompleteWorkSnapshot, validate_outcome, action_ready, evaluate, changed, observe_authentication,
    AllOf, ControlFlags, FieldValue, TextSelection, FieldSnapshot, observe_field, MAX_FIELD_TEXT_BYTES,
    typed_with_repeated_keys, ControlPresent, ExclusiveSelection, LocationState, ModalPresent, ModalState,
    WindowGone, WindowState,
    NewApplication, NewWorkCompleted, ObservedWorkCompleted, PendingWorkCompleted, lines_without_effect,
)


class IncompleteOperation(RuntimeError):
    """An operation cannot be credited, or a preceding operation still owns input."""


class InvalidDispatch(RuntimeError):
    """A dispatch does not own this adapter, prepared action or live invocation."""


class PreparedControlMoved(RuntimeError):
    """The prepared control no longer held its confirmed point; nothing was sent.

    A control can stop matching for a moment between preparation and the
    press, just as it can between the baseline and preparation. That is
    unknown state, waited out by preparing the press again.
    """


@dataclass(frozen=True)
class Press:
    target: ControlRef
    button: str = "left"


@dataclass(frozen=True)
class KeyChord:
    target: ControlRef | WindowRef | ShellRef
    keys: tuple[str, ...]


@dataclass(frozen=True)
class EnterText:
    target: ControlRef
    text: str
    replace: bool = False


@dataclass(frozen=True)
class SubmitLine:
    """Submit once to an owned terminal shell with a registered nonce receipt."""

    target: WindowRef
    text: str


@dataclass(frozen=True)
class GiveKeyboard:
    """
    Program-requested launches only auto-focus within FOREGROUND_LAUNCH_MICROS
    (crates/seeddesk-desktop/src/desktop/foreground.rs), so `ensure` selects the switcher row
    (retrying if withheld, no-op if focused).
    `through` names the asker for file questions, which have no switcher row of their own.
    """

    target: WindowRef
    through: WindowRef | None = None


UiAction = (Press | TouchPress | KeyChord | EnterText | SubmitLine | GiveKeyboard | AuthenticationInput
            | AuthenticationTouchInput)


def _action_family(action: UiAction) -> str:
    if type(action) in (AuthenticationInput, AuthenticationTouchInput):
        return action.family()
    if type(action) is TouchPress:
        if type(action.target) is not ControlRef:
            raise UnsupportedOutcome("a touch requires an owned semantic control")
        return "touch_press"
    if type(action) is Press:
        if (type(action.target) is not ControlRef or type(action.button) is not str
                or action.button not in ("left", "right")):
            raise UnsupportedOutcome("a press requires an owned control and one physical button")
        return "press"
    if type(action) is KeyChord:
        if type(action.target) not in (ControlRef, WindowRef, ShellRef):
            raise UnsupportedOutcome("a key chord requires an owned receiver")
        if (type(action.keys) is not tuple or not 1 <= len(action.keys) <= 8
                or any(type(key) is not str or not key or not key.isascii()
                       or not key.replace("_", "").isalnum() for key in action.keys)
                or len(set(action.keys)) != len(action.keys)):
            raise UnsupportedOutcome("a key chord requires distinct named physical positions")
        return "key_chord"
    if type(action) is EnterText:
        if type(action.target) is not ControlRef:
            raise UnsupportedOutcome("text entry requires an owned field")
        if type(action.replace) is not bool or action.replace:
            raise UnsupportedOutcome(
                "replacement requires a separately observed text-selection operation")
        if type(action.text) is not str or not action.text or not action.text.isprintable():
            raise UnsupportedOutcome("text entry requires nonempty printable text")
        return "enter_text"
    if type(action) is GiveKeyboard:
        if type(action.target) is not WindowRef or (action.through is not None and (
                type(action.through) is not WindowRef or action.through == action.target
                or action.through.instance.session != action.target.instance.session)):
            raise UnsupportedOutcome("the keyboard is given to an owned window, through another of its session")
        return "give_keyboard"
    if type(action) is SubmitLine:
        if type(action.target) is not WindowRef:
            raise UnsupportedOutcome("terminal submission requires an owned window")
        if type(action.text) is not str or not action.text or not action.text.isprintable():
            raise UnsupportedOutcome("terminal submission requires one nonempty printable line")
        return "submit_line"
    raise UnsupportedOutcome("ordinary UI actions must use an admitted data-only action type")


def _repeatable_press(family: str, ensure: bool, outcome: OutcomeSpec) -> bool:
    """
    Only `ensure` presses (`press`, `give_keyboard`) toward pure state outcomes may repeat;
    launches/work events could start twice, and `perform` declares a one-shot transition.
    Covers SeedDesk withholding a switcher click until the window holds keyboard focus.
    """
    if not ensure or family not in ("press", "give_keyboard"):
        return False
    pending = [outcome]
    while pending:
        spec = pending.pop()
        if type(spec) in (NewApplication, NewWorkCompleted, PendingWorkCompleted,
                          ObservedWorkCompleted):
            return False
        members = getattr(spec, "outcomes", None)
        if isinstance(members, tuple):
            pending.extend(members)
    return True


#: Cap retries for lines the shell consumed without starting a command (mangled input): repeated
#: mangling is not transient load delay and fails instead of looping until deadline.
MAX_LINE_SUBMISSIONS = 4


def _line_without_effect(family: str, outcome: OutcomeSpec, observation: Observation,
                         submitted: int) -> bool:
    """Retry only on positive shell evidence that every typed line was consumed without starting a
    command, never on elapsed time (avoids re-typing queued or running commands).
    """
    if family != "submit_line" or lines_without_effect(outcome, observation) < submitted:
        return False
    if submitted >= MAX_LINE_SUBMISSIONS:
        raise IncompleteOperation(
            f"the shell consumed all {submitted} typed lines without starting the staged command: "
            "either the typed text arrives wrong (a key a starved guest desktop repeated or lost) "
            "or the command refuses its shell")
    return True


@dataclass(frozen=True)
class OperationRecord:
    identity: int
    state: str
    dispatched: bool
    detail: str | None = None
    parent: int | None = None
    dispatches: int = 0


_CASE_LEDGER: ContextVar[CaseLedger | None] = ContextVar("ordinary_case_ledger", default=None)


@contextmanager
def case_ledger_scope(ledger):
    """Runner-only ownership; no retained facade outlives this exact case."""
    if type(ledger) is not CaseLedger:
        raise TypeError("case execution requires its exact ledger")
    current = _CASE_LEDGER.get()
    if current is not None:
        error = IncompleteOperation("an ordinary case cannot enter another case's ownership scope")
        current._reject(error)
        raise error
    ledger._admit()
    reset = _CASE_LEDGER.set(ledger)
    try:
        yield
    finally:
        try:
            ledger._retire()
        finally:
            _CASE_LEDGER.reset(reset)


class CaseLedger:
    """One runner-owned, sticky accounting record for an ordinary scenario."""

    def __init__(self) -> None:
        self.__lock = RLock()
        self.__records: list[OperationRecord] = []
        self.__pending: int | None = None
        self.__failure: BaseException | None = None
        self.__retired = False
        self.__reservations: dict[int, _CompositeReservation] = {}

    @property
    def records(self) -> tuple[OperationRecord, ...]:
        with self.__lock:
            return tuple(self.__records)

    def assert_accepted(self) -> None:
        self._admit()
        with self.__lock:
            self._live()
            if self.__failure is not None:
                raise IncompleteOperation("the scenario contains a failed UI operation") from self.__failure
            if self.__pending is not None:
                raise IncompleteOperation("the scenario still owns an unfinished UI operation")

    def _live(self):
        if self.__retired:
            raise IncompleteOperation("the ordinary case has ended; its retained capabilities are retired")

    def _admit(self):
        current = _CASE_LEDGER.get()
        if current is not None and current is not self:
            error = IncompleteOperation("the retained capability belongs to another ordinary case")
            # Do not call _begin here: this is a refusal by the active owner,
            # including when that owner already has a pending operation.
            current._reject(error)
            raise error
        with self.__lock:
            self._live()

    def _reject(self, error):
        """Latch a boundary violation on every pending composite ancestor."""
        with self.__lock:
            if self.__retired or self.__failure is not None:
                return
            self.__failure = error
            if self.__pending is None:
                self.__records.append(OperationRecord(
                    len(self.__records) + 1, "failed", False, type(error).__name__))
            while self.__pending is not None:
                self._fail(self.__pending, error)

    def _retire(self):
        with self.__lock:
            error = (self.__failure if self.__failure is not None else
                     IncompleteOperation("the ordinary case ended with unfinished work"))
            while self.__pending is not None:
                self._fail(self.__pending, error)
            for reservation in self.__reservations.values():
                reservation.live = False
            self.__reservations.clear()
            self.__retired = True

    def _begin(self) -> int:
        self._admit()
        with self.__lock:
            self._live()
            if self.__pending is not None and self.__failure is None:
                self.__failure = IncompleteOperation("another UI operation still owns this scenario's input")
            self.assert_accepted()
            identity = len(self.__records) + 1
            self.__pending = identity
            self.__records.append(OperationRecord(identity, "pending", False))
            return identity

    def _reserve(self, parent=None):
        identity = self._begin() if parent is None else self._begin_child(parent)
        with self.__lock:
            reservation = _CompositeReservation(self, identity)
            self.__reservations[identity] = reservation
            return reservation

    def _begin_child(self, reservation) -> int:
        with self.__lock:
            self._require_reservation(reservation)
            identity = len(self.__records) + 1
            self.__records.append(OperationRecord(identity, "pending", False,
                                                  parent=reservation.identity))
            self.__pending = identity
            return identity

    def _require_reservation(self, reservation) -> None:
        self._admit()
        with self.__lock:
            if (type(reservation) is not _CompositeReservation or reservation.ledger is not self
                    or not reservation.live
                    or self.__reservations.get(reservation.identity) is not reservation):
                error = IncompleteOperation("the composite reservation is foreign or retired")
                self._reject(error)
                raise error
            if self.__failure is not None:
                raise IncompleteOperation("the scenario contains a failed UI operation") from self.__failure
            try:
                self._require_pending(reservation.identity)
            except BaseException as error:
                self._reject(error)
                raise

    def _release_reservation(self, reservation) -> None:
        with self.__lock:
            if self.__reservations.get(reservation.identity) is reservation:
                del self.__reservations[reservation.identity]
            reservation.live = False

    def _pending_invocation(self) -> int | None:
        """Return the current owner, including a parent after its child finishes."""
        self._admit()
        with self.__lock:
            return self.__pending

    def _dispatch(self, identity: int, *, repeat: bool = False) -> None:
        self._admit()
        with self.__lock:
            self._require_pending(identity)
            previous = self.__records[identity - 1]
            if previous.dispatched and not repeat:
                raise InvalidDispatch("the operation already consumed its action dispatch")
            if repeat and not previous.dispatched:
                raise InvalidDispatch("a repeated input belongs to an operation that already sent its first")
            self.__records[identity - 1] = replace(
                previous, dispatched=True, dispatches=previous.dispatches + 1)
            parent = previous.parent
            while parent is not None:
                record = self.__records[parent - 1]
                self.__records[parent - 1] = replace(record, dispatched=True)
                parent = record.parent

    def _complete(self, identity: int) -> None:
        self._admit()
        with self.__lock:
            self._require_pending(identity)
            previous = self.__records[identity - 1]
            self.__records[identity - 1] = replace(previous, state="completed")
            self.__pending = previous.parent

    def _fail(self, identity: int, failure: BaseException) -> None:
        with self.__lock:
            if self.__retired:
                return
            if self.__failure is None:
                self.__failure = failure
            previous = self.__records[identity - 1]
            if previous.state == "pending":
                self.__records[identity - 1] = replace(
                    previous, state="failed", detail=type(failure).__name__)
            if self.__pending == identity:
                self.__pending = previous.parent

    def _require_pending(self, identity: int) -> None:
        self._admit()
        with self.__lock:
            self._live()
            if self.__failure is not None or self.__pending != identity:
                raise InvalidDispatch("the dispatch belongs to an inactive operation")


@dataclass
class _CompositeReservation:
    """Private executor grant, checked by identity against its ledger registry."""

    ledger: CaseLedger
    identity: int
    live: bool = True
    evidence: Evidence | None = None
    result: Observed | None = None
    deadline: Deadline | None = None


_PERMIT_KEY = object()
_OBSERVED_KEY = object()


class DispatchPermit:
    """
    Adapter-only one-use permit consumed right before physical input submission; ordinary scenarios
    never receive one.
    Cannot authorize preparation, control-plane I/O, unrelated commands, or a second action.
    """

    __slots__ = ("__adapter", "__action", "__prepared", "__token", "__deadline",
                 "__ledger", "__identity", "__used", "__live", "__outcome", "__baseline",
                 "__repeat")

    def __init__(self, adapter: OperationAdapter, action: UiAction, prepared: object,
                 token: ObservationToken, deadline: Deadline, ledger: CaseLedger,
                 identity: int, *, outcome=None, baseline=None, repeat: bool = False,
                 _key: object = None) -> None:
        if _key is not _PERMIT_KEY:
            raise InvalidDispatch("only the operation executor can issue an input permit")
        self.__adapter = adapter
        self.__action = action
        self.__prepared = prepared
        self.__token = token
        self.__deadline = deadline
        self.__ledger = ledger
        self.__identity = identity
        self.__used = False
        self.__live = True
        self.__outcome = outcome
        self.__baseline = baseline
        self.__repeat = repeat

    @property
    def consumed(self) -> bool:
        return self.__used

    def consume(self, adapter: OperationAdapter, action: UiAction, prepared: object):
        if not self.__live or self.__used:
            raise InvalidDispatch("this action's dispatch permit is no longer available")
        if (adapter is not self.__adapter or action is not self.__action
                or prepared is not self.__prepared):
            raise InvalidDispatch("the permit belongs to another adapter or prepared action")
        self.__token.check()
        self.__deadline.check("authorizing the one input submission")
        self.__ledger._dispatch(self.__identity, repeat=self.__repeat)
        self.__used = True
        return self.__outcome, self.__baseline

    def _retire(self) -> None:
        self.__live = False


class OperationAdapter(Protocol):
    """Trusted driver interface; never a surface passed to a scenario body.

    prepare may perform owned inspection/placement, but may not secretly focus,
    type, select or otherwise send the declared business action. dispatch must
    consume its permit immediately before that action, and must not replay it.
    Resource retirement remains owned by the surrounding operation scope.
    """

    def observe(self, deadline: Deadline, *, outcomes: tuple[OutcomeSpec, ...] = ()) -> Observation: ...

    def prepare(self, action: UiAction, baseline: Observation, deadline: Deadline) -> object: ...

    def dispatch(self, action: UiAction, prepared: object, permit: DispatchPermit,
                 deadline: Deadline) -> None: ...

    def complete_dispatch(self, permit: DispatchPermit, evidence: Evidence,
                          deadline: Deadline) -> None: ...


@dataclass(frozen=True, init=False)
class Observed:
    operation: int
    evidence: Evidence
    dispatched: bool

    def __init__(self, operation: int, evidence: Evidence, dispatched: bool,
                 *, _key: object = None) -> None:
        if _key is not _OBSERVED_KEY:
            raise IncompleteOperation("an observation result must come from its completed executor")
        object.__setattr__(self, "operation", operation)
        object.__setattr__(self, "evidence", evidence)
        object.__setattr__(self, "dispatched", dispatched)

    def check(self) -> None:
        self.evidence.token.check()



#: Outcomes whose facts are flags, presence, modal, location or work state,
#: never text a field or a page shows.
_STRUCTURAL_OUTCOMES = (ControlFlags, ControlPresent, ModalState, ModalPresent, LocationState,
                        WindowState, WindowGone, ExclusiveSelection, NewWorkCompleted,
                        PendingWorkCompleted, ObservedWorkCompleted)


def _structural(spec: OutcomeSpec) -> bool:
    if type(spec) is AllOf:
        return all(_structural(member) for member in spec.outcomes)
    return isinstance(spec, _STRUCTURAL_OUTCOMES)


def describe_outcomes(outcomes: tuple) -> str:
    """
    Format waited-for outcomes for expiry diagnostics so errors identify which wait timed out
    instead of a generic read failure.
    Controls use role, label, and identity rather than the full selector.
    """
    def name(value) -> str:
        selector = getattr(value, "selector", None)
        if selector is not None and hasattr(selector, "role") and hasattr(selector, "label"):
            text = f"{selector.role} {selector.label!r}"
            identity = getattr(selector, "control_id", None)
            return text + (f" #{identity}" if identity else "")
        return _bounded(repr(value), 80)

    def describe(outcome) -> str:
        members = getattr(outcome, "outcomes", None)
        if type(outcome).__name__ in {"AllOf", "AnyOf"} and isinstance(members, tuple):
            return type(outcome).__name__ + "[" + ", ".join(describe(member) for member in members[:6]) + "]"
        fields = getattr(outcome, "__dataclass_fields__", None)
        if not fields:
            return _bounded(repr(outcome), 200)
        parts = []
        for field_name in fields:
            value = getattr(outcome, field_name, None)
            if value is None or value == ():
                continue
            parts.append(f"{field_name}={name(value)}")
        return _bounded(type(outcome).__name__ + "(" + ", ".join(parts) + ")", 240)

    parts = [describe(outcome) for outcome in tuple(outcomes)[:4]]
    if len(outcomes) > 4:
        parts.append(f"and {len(outcomes) - 4} more")
    return "(" + "; ".join(parts) + ")"


def _bounded(text: str, limit: int) -> str:
    return text if len(text) <= limit else text[:limit - 3] + "..."


class OperationExecutor:

    def __init__(self, adapter: OperationAdapter, *, observation: ObservationToken,
                 ledger: CaseLedger | None = None) -> None:
        if type(observation) is not ObservationToken:
            raise TypeError("an executor requires its guest's observation token")
        observation.check()
        self.__adapter = adapter
        self.__observation = observation
        self.__ledger = ledger if ledger is not None else CaseLedger()
        self.__observation_cost = 0.0
        # Only the runner's private fixture executor receives an experiment
        # reservation. The ordinary UI executor shares the ledger, not this
        # context, and still refuses any interleaved public operation.
        self.__parent = ContextVar("fixture_operation_parent", default=None)

    @property
    def ledger(self) -> CaseLedger:
        return self.__ledger

    def facade(self) -> UiOperations:
        return UiOperations(self)

    def _admit(self) -> None:
        parent = self.__parent.get()
        if parent is None:
            self.__ledger.assert_accepted()
        else:
            try:
                self.__ledger._require_reservation(parent)
                self.__observation.check()
                parent.deadline.check("admitting an experiment's fixture operation")
            except BaseException as error:
                # This refusal precedes a child record. It still belongs to
                # the parent, even when a private handler catches the error.
                self.__ledger._reject(error)
                raise

    def _begin(self) -> int:
        parent = self.__parent.get()
        if parent is None:
            return self.__ledger._begin()
        self._admit()
        return self.__ledger._begin_child(parent)

    @contextmanager
    def _fixture_scope(self, reservation):
        """Lend only this private executor the exact live experiment parent."""
        self.__ledger._require_reservation(reservation)
        if self.__parent.get() is not None or type(reservation.deadline) is not Deadline:
            error = IncompleteOperation("fixture composition needs one bounded experiment parent")
            self.__ledger._reject(error)
            raise error
        reset = self.__parent.set(reservation)
        try:
            yield
        finally:
            self.__parent.reset(reset)

    def perform(self, action: UiAction, outcome: OutcomeSpec, *, deadline: Deadline,
                requires: OutcomeSpec | None = None) -> Observed:
        return self._execute(action, outcome, deadline=deadline, ensure=False, requires=requires)

    def ensure(self, action: UiAction, outcome: OutcomeSpec, *, deadline: Deadline,
               requires: OutcomeSpec | None = None) -> Observed:
        return self._execute(action, outcome, deadline=deadline, ensure=True, requires=requires)

    @contextmanager
    def _composite(self, deadline: Deadline):
        """Private common ownership for finite, closed operation chains."""
        parent = self.__parent.get()
        if parent is not None:
            self._admit()
        reservation = self.__ledger._reserve(parent)
        try:
            if type(deadline) is not Deadline:
                raise TypeError("a composite operation requires one absolute deadline")
            with operation_scope(deadline, own_resources=True) as owned_deadline:
                reservation.deadline = owned_deadline
                yield reservation
                if type(reservation.evidence) is not Evidence:
                    raise IncompleteOperation("the composite ended without its observed outcome")
            self.__observation.check()
            reservation.evidence.token.check()
            if reservation.evidence.token != self.__observation:
                raise StaleObservation("the composite result belongs to another observation owner")
            self.__ledger._complete(reservation.identity)
            record = self.__ledger.records[reservation.identity - 1]
            reservation.result = Observed(reservation.identity, reservation.evidence,
                                          record.dispatched, _key=_OBSERVED_KEY)
        except BaseException as error:
            self.__ledger._fail(reservation.identity, error)
            raise
        finally:
            self.__ledger._release_reservation(reservation)

    def _authentication(self, deadline, reservation, target=None):
        identity = self.__ledger._begin_child(reservation)
        try:
            with operation_scope(deadline, own_resources=True):
                while True:
                    observed = self._observe(deadline, ())
                    value = observe_authentication(observed, target)
                    if value is not None:
                        break
                    self._pause(deadline)
            value.check()
            self.__ledger._complete(identity)
            return value, observed
        except BaseException as error:
            self.__ledger._fail(identity, error)
            raise

    def _field(self, target: ControlRef, deadline: Deadline, reservation) -> FieldSnapshot:
        identity = self.__ledger._begin_child(reservation)
        try:
            with operation_scope(deadline, own_resources=True) as deadline:
                while True:
                    value = observe_field(target, self._observe(deadline, ()))
                    if value is not None:
                        break
                    self._pause(deadline)
            value.check()
            self.__ledger._complete(identity)
            return value
        except BaseException as error:
            self.__ledger._fail(identity, error)
            raise

    def replace_text(self, target: ControlRef, text: str, *, deadline: Deadline) -> Observed:
        """
        Execute get-value, focus, select, and replace as one closed chain using distinct one-use
        permits while denying public interleaving.
        Observations catch changed preparation, but cannot reserve future focus or rule out
        unobserved concurrent edits between samples.
        """
        with self._composite(deadline) as reservation:
            deadline = reservation.deadline
            if (type(target) is not ControlRef or type(text) is not str
                    or len(text.encode("utf-8")) > MAX_FIELD_TEXT_BYTES
                    or (text and not text.isprintable())):
                raise UnsupportedOutcome("field replacement requires an owned field and bounded printable text")
            if type(deadline) is not Deadline:
                raise TypeError("field replacement requires one absolute deadline")
            original = self._field(target, deadline, reservation)
            if original.text != text:
                self._execute(Press(target), ControlFlags(target, focused=True),
                              deadline=deadline, ensure=True,
                              requires=FieldValue(target, original.text), _reservation=reservation)
                current = self._field(target, deadline, reservation)
                if current.text != original.text:
                    raise IncompleteOperation("the field value changed while focus was acquired")
                if current.text:
                    self._execute(KeyChord(target, ("ctrl", "a")),
                                  TextSelection(target, 0, len(current.text.encode("utf-8"))),
                                  deadline=deadline, ensure=True,
                                  requires=FieldValue(target, current.text), _reservation=reservation)
                selection = TextSelection(target, 0, len(current.text.encode("utf-8")))
                guard = AllOf((FieldValue(target, current.text), selection))
                action = EnterText(target, text) if text else KeyChord(target, ("backspace",))
                self._execute(action, FieldValue(target, text, keys_may_repeat=True), deadline=deadline,
                              ensure=False, requires=guard, _reservation=reservation)
                current = self._field(target, deadline, reservation)
                # Under load, late key-release delivery causes client key repeat (doubled letters);
                # re-select and re-type until deadline rather than accepting them.
                while current.text != text:
                    deadline.check("typing a field's text without repeated keys")
                    if not typed_with_repeated_keys(current.text, text):
                        raise IncompleteOperation("the replaced field changed before the chain completed")
                    typed = FieldValue(target, current.text)
                    self._execute(KeyChord(target, ("ctrl", "a")),
                                  TextSelection(target, 0, len(current.text.encode("utf-8"))),
                                  deadline=deadline, ensure=True, requires=typed, _reservation=reservation)
                    self._execute(KeyChord(target, ("backspace",)), FieldValue(target, ""), deadline=deadline,
                                  ensure=False, requires=AllOf((typed, TextSelection(
                                      target, 0, len(current.text.encode("utf-8"))))),
                                  _reservation=reservation)
                    self._execute(EnterText(target, text), FieldValue(target, text, keys_may_repeat=True),
                                  deadline=deadline, ensure=False, requires=FieldValue(target, ""),
                                  _reservation=reservation)
                    current = self._field(target, deadline, reservation)
            else:
                current = original
            reservation.evidence = current.evidence
        return reservation.result

    def _observe(self, deadline: Deadline, outcomes: tuple[OutcomeSpec, ...]) -> Observation:
        self.__observation.check()
        deadline.check("reading an operation observation for " + describe_outcomes(outcomes))
        started = deadline.clock.monotonic()
        value = self.__adapter.observe(deadline, outcomes=outcomes)
        # What this reading cost the guest is what the next poll leaves it
        # idle for: the provider being observed answers the application
        # it is driving on the same path.
        self.__observation_cost = max(0.0, deadline.clock.monotonic() - started)
        deadline.check("receiving an operation observation")
        self.__observation.check()
        if type(value) is not Observation or type(value.token) is not ObservationToken:
            raise UnsupportedOutcome("the adapter did not return an owned observation")
        value.token.check()
        if value.token != self.__observation:
            raise StaleObservation("the observation belongs to another guest or observer epoch")
        # Keep the armed baseline independent of mutable buffers a driver may
        # reuse. Observation owners/receiver identities retain their real tokens.
        return replace(
            value, inventory=deepcopy(value.inventory), desktop=deepcopy(value.desktop),
            receivers=tuple(replace(item, state=deepcopy(item.state)) for item in value.receivers))

    def _evaluation(self, value: Evaluation) -> Evaluation:
        if type(value) is not Evaluation:
            raise UnsupportedOutcome("the outcome evaluator did not return a typed evaluation")
        if value.status is EvaluationStatus.INVALID:
            raise UnsupportedOutcome(value.reason or "the declared outcome is invalid")
        if value.status not in (EvaluationStatus.PENDING, EvaluationStatus.SATISFIED):
            raise UnsupportedOutcome("the outcome evaluator returned an unknown status")
        if value.evidence is not None:
            if type(value.evidence) is not Evidence or value.evidence.token != self.__observation:
                raise StaleObservation("the outcome evidence belongs to another observation owner")
            value.evidence.token.check()
        if value.status is EvaluationStatus.SATISFIED and value.evidence is None:
            raise UnsupportedOutcome("a satisfied outcome requires real observation evidence")
        return value

    def _pause(self, deadline: Deadline) -> None:
        # An adapter that rests the pointer on what it prepared takes it away
        # before the next look (GuestOperationAdapter.pausing): every pause
        # here leads back to a new preparation before any input.
        pausing = getattr(self.__adapter, "pausing", None)
        if pausing is not None:
            pausing()
        observation_pause(deadline, self.__observation_cost)

    def _observe_for_action(self, action, outcome, deadline, demands):
        """
        Wait for missing work evidence while still refusing malformed contracts.
        Returns whether any reply was missed so callers discard prior preparation and never base a
        permit on an incomplete owner reply.
        """
        unanswered = False
        while True:
            observation = self._observe(deadline, demands)
            try:
                validate_outcome(outcome, _action_family(action), action.target, observation)
            except IncompleteWorkSnapshot:
                unanswered = True
                self._pause(deadline)
            else:
                return observation, unanswered

    def _seen(self, spec: OutcomeSpec, outcome: Evaluation, requires: OutcomeSpec | None,
              observation: Observation) -> str:
        """
        Summarize the last observation's outcome/precondition facts for expiry diagnostics (e.g.
        menu still open vs closed) without altering the failure.
        Reports only structural facts—never text, which may contain typed secrets.
        """
        def facts(value: Evaluation) -> str:
            semantic = value.evidence.semantic if value.evidence is not None else ()
            return "; ".join(str(fact) for fact in semantic) or str(value.reason)

        withheld = "not recorded, since it reads text"
        seen = "outcome: " + (facts(outcome) if _structural(spec) else withheld)
        if requires is not None:
            try:
                seen += " | precondition: " + (
                    facts(evaluate(requires, observation, baseline=observation))
                    if _structural(requires) else withheld)
            except Exception as error:
                seen += f" | precondition: unreadable ({type(error).__name__})"
        return seen

    def _requirements(self, action: UiAction, requires: OutcomeSpec | None,
                      observation: Observation) -> bool:
        if requires is None:
            return True
        validate_outcome(requires, "observe", action.target, observation)
        guard = self._evaluation(evaluate(requires, observation, baseline=observation))
        return guard.status is EvaluationStatus.SATISFIED

    def _guard_diagnostic(self, guard: OutcomeSpec, observation: Observation) -> str:
        """Name each guard's availability without recording its values or labels."""
        try:
            return self._format_guard_diagnostic(guard, observation)
        except AmbiguousControl:
            return "diagnostic=ambiguous"
        except Exception:
            # Diagnostic evaluation and lookup cannot replace the operation's
            # failure. Exception messages may contain private labels or values.
            return "diagnostic=unavailable"

    def _format_guard_diagnostic(self, guard: OutcomeSpec, observation: Observation) -> str:
        atoms = list(guard.outcomes) if type(guard) is AllOf else [guard]
        details = []
        while atoms:
            atom = atoms.pop(0)
            if type(atom) is AllOf:
                atoms[0:0] = atom.outcomes
                continue
            value = evaluate(atom, observation, baseline=observation)
            detail = (f"{type(atom).__name__}(state={value.status.value}, "
                      f"known_false={value.proves_not_satisfied}")
            target = getattr(atom, "target", None)
            if type(target) is ControlRef:
                selector = target.selector
                inventory = observation.inventory
                controls = [] if inventory is None else selector.matching(inventory)
                providers = [] if inventory is None else [source for source in inventory["sources"]
                    if source.get("application_id") == selector.application
                    and source.get("window") == selector.window]
                status = ("missing" if not providers else "multiple" if len(providers) > 1
                          else providers[0].get("status"))
                if (type(status) is not str
                        or status not in {"missing", "multiple", "complete", "truncated", "unavailable"}):
                    status = "other"
                detail += f", matching_controls={len(controls)}, provider={status}"
            details.append(detail + ")")
        return "; ".join(details)

    def _guard_may_settle(self, guard: OutcomeSpec, observation: Observation) -> bool:
        if type(guard) is AllOf:
            return all(self._guard_may_settle(item, observation) for item in guard.outcomes)
        value = self._evaluation(evaluate(guard, observation, baseline=observation))
        if value.status is EvaluationStatus.SATISFIED:
            return True
        # Only an existing control's temporarily absent interaction flags have
        # the picker-return race. Missing text, resources or scope evidence
        # cannot be distinguished from a changed identity and must refuse.
        return (type(guard) is ControlFlags and not value.proves_not_satisfied
                and observation.inventory is not None
                and len(guard.target.selector.matching(observation.inventory)) == 1)

    def _provider_unanswered(self, guard: OutcomeSpec, observation: Observation) -> bool:
        return bool(self._unanswered_providers(guard, observation))

    def _unanswered_providers(self, guard: OutcomeSpec, observation: Observation) -> tuple[tuple[str, int], ...]:
        """
        Return windows whose inventory provider gave no answer (missed the inventory window,
        reporting 0 nodes), regardless of condition.
        A truncated provider did answer, so absence or a false condition remains a refusal.
        """
        if observation.inventory is None:
            return ()
        atoms = [guard]
        providers: set[tuple[str, int]] = set()
        while atoms:
            atom = atoms.pop()
            if type(atom) is AllOf:
                atoms.extend(atom.outcomes)
                continue
            value = self._evaluation(evaluate(atom, observation, baseline=observation))
            if value.status is EvaluationStatus.SATISFIED:
                continue
            target = getattr(atom, "target", None)
            if value.proves_not_satisfied or type(target) is not ControlRef:
                return ()
            selector = target.selector
            sources = [source for source in observation.inventory["sources"]
                       if source.get("application_id") == selector.application
                       and source.get("window") == selector.window]
            if len(sources) != 1 or sources[0].get("status") != "unavailable" or sources[0]["nodes"]:
                return ()
            providers.add((selector.application, selector.window))
        return tuple(sorted(providers, key=str))

    def _unanswered_evidence(self, spec: OutcomeSpec, outcome: Evaluation, requires: OutcomeSpec,
                             observation: Observation) -> str:
        """Format last-seen evidence ending with the silent application window, never a label or
        value.
        """
        named = "no inventory answer from " + ", ".join(
            f"{application} window {window}"
            for application, window in self._unanswered_providers(requires, observation))
        seen = self._seen(spec, outcome, requires, observation)
        room = MAX_EVIDENCE_CHARACTERS - len(named) - len(" | ")
        if len(seen) > room:
            seen = seen[:max(0, room - 1)] + "…"
        return seen + " | " + named

    def _ready(self, family: str, action: UiAction, observation: Observation) -> bool:
        ready = self._evaluation(action_ready(family, action.target, observation))
        return ready.status is EvaluationStatus.SATISFIED

    def _dispatch(self, action: UiAction, prepared: object, baseline: Observation,
                  outcome: OutcomeSpec, deadline: Deadline, identity: int, *,
                  repeat: bool) -> DispatchPermit:
        """Send the prepared action once through a permit that dies with the send."""
        permit = DispatchPermit(
            self.__adapter, action, prepared, self.__observation, deadline,
            self.__ledger, identity, outcome=outcome, baseline=baseline, repeat=repeat,
            _key=_PERMIT_KEY)
        try:
            self.__adapter.dispatch(action, prepared, permit, deadline)
            self.__observation.check()
            deadline.check("receiving the action acknowledgement")
            if not permit.consumed:
                raise InvalidDispatch("the adapter returned without consuming its input permit")
        finally:
            permit._retire()
        return permit

    def _execute(self, action: UiAction, outcome: OutcomeSpec, *, deadline: Deadline,
                 ensure: bool, requires: OutcomeSpec | None,
                 _reservation=None) -> Observed:
        identity = (self._begin() if _reservation is None else
                    self.__ledger._begin_child(_reservation))
        permits: list[DispatchPermit] = []
        try:
            family = _action_family(action)
            if type(deadline) is not Deadline:
                raise TypeError("an operation requires an explicit absolute deadline")
            demands = (outcome,) if requires is None else (outcome, requires)
            with operation_scope(deadline, own_resources=True) as deadline, waiting_for(
                    type(action).__name__ + " for " + describe_outcomes(demands),
                    family="operation", deadline=deadline) as waiting:
                # Unknown baseline state never authorizes a gratuitous action.
                # A fresh partial sample is not proof that an ensure goal is false.
                while True:
                    while True:
                        while True:
                            baseline, _ = self._observe_for_action(action, outcome, deadline, demands)
                            before = self._evaluation(evaluate(outcome, baseline, baseline=baseline))
                            requirements = self._requirements(action, requires, baseline)
                            waiting.evidence = self._seen(outcome, before, requires, baseline)
                            if before.status is EvaluationStatus.SATISFIED:
                                if not ensure:
                                    raise IncompleteOperation(
                                        "the outcome already holds; declare an ensure or a distinguishable transition")
                                if requirements:
                                    break
                            elif (before.proves_not_satisfied and requirements
                                  and self._ready(family, action, baseline)):
                                break
                            self._pause(deadline)
                        if before.status is EvaluationStatus.SATISFIED:
                            break
                        self.__observation.check()
                        deadline.check("starting the action's owned preparation")
                        prepared = self.__adapter.prepare(action, baseline, deadline)
                        self.__observation.check()
                        deadline.check("finishing the action's owned preparation")
                        current, unanswered = self._observe_for_action(action, outcome, deadline, demands)
                        if requires is not None:
                            # A loaded app can miss one inventory answer right after the picker;
                            # re-read without dispatching so a changed guard still refuses
                            # immediately.
                            while self._provider_unanswered(requires, current):
                                unanswered = True
                                waiting.evidence = self._unanswered_evidence(outcome, before, requires, current)
                                self._pause(deadline)
                                current, _ = self._observe_for_action(action, outcome, deadline, demands)
                            guard = self._evaluation(evaluate(requires, current, baseline=current))
                            if (guard.proves_not_satisfied
                                    or not self._guard_may_settle(requires, current)):
                                raise IncompleteOperation(
                                    "the declared precondition changed during preparation: "
                                    f"{type(action).__name__} requires {type(requires).__name__}"
                                    + (f" ({guard.reason})" if guard.reason else "")
                                    + f" [{self._guard_diagnostic(requires, current)}]")
                            if guard.status is not EvaluationStatus.SATISFIED or unanswered:
                                # A provider still answering after the picker released focus is
                                # unknown, not a changed guard; re-observe and re-aim without
                                # dispatching on a point confirmed before the wait.
                                self._pause(deadline)
                                continue
                        if unanswered:
                            # Re-aim even without an explicit guard: an owner
                            # which answered late may have moved the target.
                            self._pause(deadline)
                            continue
                        prepared_outcome = self._evaluation(evaluate(outcome, current, baseline=baseline))
                        if (prepared_outcome.status is EvaluationStatus.SATISFIED
                                or (prepared_outcome.proves_not_satisfied
                                    and self._ready(family, action, current))):
                            break
                        # After the point picker releases input, a control (e.g. listing rows after
                        # a window closes) may transiently lack flags or refuse input until its app
                        # answers again.
                        # Treat as unknown state and re-prepare because the target may have moved.
                        self._pause(deadline)
                    if before.status is EvaluationStatus.SATISFIED:
                        break
                    if prepared_outcome.status is EvaluationStatus.SATISFIED:
                        if not ensure:
                            raise IncompleteOperation("the outcome became true before its action was submitted")
                        before = prepared_outcome
                        break
                    # Capture the last complete negative state before the
                    # one action; a concurrently completed goal cannot
                    # authorize a second, potentially non-idempotent click.
                    baseline = current
                    before = prepared_outcome
                    try:
                        permits.append(self._dispatch(
                            action, prepared, baseline, outcome, deadline, identity, repeat=False))
                    except PreparedControlMoved:
                        # Nothing was sent. The control stopped holding its confirmed
                        # point after preparation, as it can before it: wait that out
                        # and prepare the press again.
                        self._pause(deadline)
                        continue
                    break
                if permits:
                    repeatable = _repeatable_press(family, ensure, outcome)
                    attempted_at = deadline.clock.monotonic()
                    while True:
                        observed = self._observe(deadline, demands)
                        after = self._evaluation(evaluate(outcome, observed, baseline=baseline))
                        if after.status is EvaluationStatus.SATISFIED:
                            if not changed(before, after):
                                raise IncompleteOperation(
                                    "the later state does not establish the declared semantic transition")
                            before = after
                            break
                        # What the input left standing: whether the press was
                        # consumed with its precondition still in place or the
                        # state moved elsewhere is what a failure has to say.
                        waiting.evidence = "after the input: " + self._seen(outcome, after, requires, observed)
                        # A shell-consumed line that didn't start its command arrived mangled and
                        # can never complete; re-type immediately (its staged command claims its
                        # body before running).
                        if ((_line_without_effect(family, outcome, observed, len(permits))
                             or (repeatable
                                 and deadline.clock.monotonic() - attempted_at
                                 >= ENSURE_REPEAT_PRESS_SECONDS))
                                and after.proves_not_satisfied
                                and self._requirements(action, requires, observed)
                                and self._ready(family, action, observed)):
                            # SeedDesk withholds clicks on a just-moved control rather than hitting
                            # the wrong target, leaving the press consumed without effect.
                            # When the goal state stays absent after a complete observation and the
                            # control is ready, `ensure` repeats based on state, never lost
                            # acknowledgement.
                            prepared = self.__adapter.prepare(action, observed, deadline)
                            self.__observation.check()
                            deadline.check("finishing the repeated input's owned preparation")
                            current, unanswered = self._observe_for_action(action, outcome, deadline, demands)
                            if unanswered:
                                self._pause(deadline)
                                continue
                            repeated = self._evaluation(evaluate(outcome, current, baseline=baseline))
                            if repeated.status is EvaluationStatus.SATISFIED:
                                if not changed(before, repeated):
                                    raise IncompleteOperation(
                                        "the later state does not establish the declared semantic transition")
                                before = repeated
                                break
                            if (repeated.proves_not_satisfied
                                    and (family != "submit_line"
                                         or _line_without_effect(family, outcome, current, len(permits)))
                                    and self._requirements(action, requires, current)
                                    and self._ready(family, action, current)):
                                try:
                                    permits.append(self._dispatch(
                                        action, prepared, current, outcome, deadline, identity,
                                        repeat=True))
                                except PreparedControlMoved:
                                    pass  # Nothing was sent; the next repeat looks again.
                                else:
                                    baseline = current
                                    before = repeated
                            attempted_at = deadline.clock.monotonic()
                            continue
                        self._pause(deadline)
                evidence = before.evidence
                assert evidence is not None
                for permit in permits:
                    self.__adapter.complete_dispatch(permit, evidence, deadline)
                result = Observed(identity, evidence, bool(permits), _key=_OBSERVED_KEY)
            # Resource cleanup and the operation scope's final deadline check
            # must finish before either a result or a completed ledger record exists.
            result.check()
            self.__ledger._complete(identity)
            return result
        except BaseException as failure:
            self.__ledger._fail(identity, failure)
            raise
        finally:
            for permit in permits:
                permit._retire()


class UiOperations:
    """The normal scenario's complete UI surface: no raw input or callbacks."""

    __slots__ = ("__executor",)

    def __init__(self, executor: OperationExecutor) -> None:
        self.__executor = executor

    def perform(self, action: UiAction, outcome: OutcomeSpec, *, deadline: Deadline,
                requires: OutcomeSpec | None = None) -> Observed:
        return self.__executor.perform(action, outcome, deadline=deadline, requires=requires)

    def ensure(self, action: UiAction, outcome: OutcomeSpec, *, deadline: Deadline,
               requires: OutcomeSpec | None = None) -> Observed:
        return self.__executor.ensure(action, outcome, deadline=deadline, requires=requires)

    def replace_text(self, target: ControlRef, text: str, *, deadline: Deadline) -> Observed:
        return self.__executor.replace_text(target, text, deadline=deadline)


class BudgetFactory(Protocol):
    def __call__(self, seconds: float, *, dilate: bool) -> Deadline: ...


@dataclass(frozen=True)
class ScenarioContext:
    """
    Runner-only composition of restricted facades, deliberately not forwarding unknown attributes to
    Guest.
    The runner retains the executor and ledger to check acceptance after the case.
    """

    ui: UiOperations
    observations: object
    fixtures: object
    experiments: object
    _budget_factory: BudgetFactory = field(repr=False, kw_only=True)
    continuity: object = field(default=None, repr=False, kw_only=True)

    def deadline(self, seconds: float, *, dilate: bool = True) -> Deadline:
        if (type(seconds) not in (int, float) or not math.isfinite(seconds)
                or seconds <= 0 or type(dilate) is not bool):
            raise ValueError("operation budgets must be finite and positive with an explicit dilation mode")
        budget = self._budget_factory(float(seconds), dilate=dilate)
        if type(budget) is not Deadline:
            raise TypeError("the scenario budget factory must return an absolute deadline")
        parent = current_deadline()
        return parent.cap(budget.remaining, dilate=False) if parent is not None else budget
