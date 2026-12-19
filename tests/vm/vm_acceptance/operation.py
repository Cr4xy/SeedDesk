"""
Operations own one unextendable wall-time deadline (host dilation applies only at the public
operation boundary; device watchdogs may be shorter).
Cleanup uses its own scope so expired actions never strand input or fixtures, and none of these
grants permission to repeat input.
"""
from __future__ import annotations

from collections.abc import Iterator
from contextlib import contextmanager
from contextvars import ContextVar
from dataclasses import dataclass
from functools import wraps
import math
import sys
from types import CodeType, FrameType
from typing import Callable, ParamSpec, TypeVar

from .causal_trace import ActionDeadline
from host_pressure import dilated, dilation
from .configuration import Clock, SYSTEM_CLOCK


class OperationExpired(ActionDeadline):
    """The whole operation's budget ended, including its nested observations."""


class StaleObservation(RuntimeError):
    """Evidence belongs to a different guest or an earlier observer lifetime."""


@dataclass(frozen=True)
class Deadline:
    expires: float
    clock: Clock = SYSTEM_CLOCK

    def __post_init__(self) -> None:
        if not math.isfinite(self.expires):
            raise ValueError("absolute operation deadlines must be finite")

    @classmethod
    def after(cls, seconds: float, *, dilate: bool = True, clock: Clock = SYSTEM_CLOCK) -> Deadline:
        """
        Creates a deadline `seconds` from now, dilated by default because time limits are hard-stall
        catchers.
        Pass `dilate=False` only for fixed settle windows observing an absence, where stretching
        just proves the same thing more slowly.
        """
        if not math.isfinite(seconds) or seconds <= 0:
            raise ValueError("operation budgets must be finite and positive")
        if dilate:
            seconds *= dilation()
        return cls(clock.monotonic() + seconds, clock)

    @property
    def remaining(self) -> float:
        return max(0.0, self.expires - self.clock.monotonic())

    @property
    def expired(self) -> bool:
        return self.clock.monotonic() >= self.expires

    def check(self, boundary: str) -> None:
        if self.expired:
            raise OperationExpired(f"operation deadline expired at {boundary}")

    def cap(self, seconds: float, *, dilate: bool = True) -> Deadline:
        """This deadline, shortened to at most `seconds` from now.

        Made generous by default like `after`, so a raw duration — a
        retirement's ten seconds — becomes a stall budget rather than a fixed
        floor a loaded host would trip. Pass `dilate=False` when `seconds` is
        already a final wall-time budget that must not be stretched twice: a
        settle window's literal amount, or another live deadline's `remaining`
        re-expressed against this one.
        """
        if not math.isfinite(seconds) or seconds < 0:
            raise ValueError("nested budgets must be finite and nonnegative")
        if dilate:
            seconds *= dilation()
        return Deadline(min(self.expires, self.clock.monotonic() + seconds), self.clock)


@dataclass(frozen=True)
class ObservationToken:
    authority: ObservationAuthority
    generation: int

    def check(self) -> None:
        self.authority.validate(self)


class ObservationAuthority:
    """A guest owns this identity; detachment invalidates all retained tokens."""

    def __init__(self) -> None:
        self.generation = 0

    def capture(self) -> ObservationToken:
        return ObservationToken(self, self.generation)

    def invalidate(self) -> None:
        self.generation += 1

    def validate(self, token: ObservationToken) -> None:
        if token.authority is not self or token.generation != self.generation:
            raise StaleObservation("observation belongs to a different guest or retired observer epoch")


@dataclass(frozen=True)
class _Operation:
    deadline: Deadline
    observations: tuple[ObservationToken, ...]


_CURRENT: ContextVar[_Operation | None] = ContextVar("vm_operation", default=None)
_RESOURCES: ContextVar[dict[object, Callable[[], None]] | None] = ContextVar(
    "vm_operation_resources", default=None
)
P = ParamSpec("P")
T = TypeVar("T")
_STEP_CODES: set[CodeType] = set()


def operation_step(function: Callable[P, T]) -> Callable[P, T]:
    """Check validity before side effects and before accepting their evidence."""
    @wraps(function)
    def checked(*args: P.args, **kwargs: P.kwargs) -> T:
        check_operation(function.__qualname__)
        result = function(*args, **kwargs)
        check_operation(function.__qualname__)
        return result
    _STEP_CODES.add(checked.__code__)
    return checked


def operation_caller() -> FrameType:
    """Keep observation identities at the call site across the validity guard."""
    frame = sys._getframe(2)
    while frame.f_code in _STEP_CODES and frame.f_back is not None:
        frame = frame.f_back
    return frame


def own_resource(identity: object, cleanup: Callable[[], None]) -> None:
    """Arm retirement before dispatching a possibly successful acquisition."""
    resources = _RESOURCES.get()
    if resources is not None:
        from .scenario_transport import retain_cleanup
        resources.setdefault(identity, retain_cleanup(cleanup))


def release_resource(identity: object) -> None:
    resources = _RESOURCES.get()
    if resources is not None:
        resources.pop(identity, None)


def _retire_resources(resources: dict[object, Callable[[], None]],
                      failure: BaseException | None) -> None:
    original_failure = failure
    with suspend_operation():
        while resources:
            _identity, cleanup = resources.popitem()
            try:
                cleanup()
            except BaseException as error:
                if failure is None:
                    failure = error
                else:
                    failure.add_note(f"resource cleanup also failed: {error}")
    if failure is not None and original_failure is None:
        raise failure


def current_deadline() -> Deadline | None:
    operation = _CURRENT.get()
    return operation.deadline if operation is not None else None


def check_observations() -> None:
    """Refuse evidence from a replaced guest or a retired observer, whatever the deadline says."""
    operation = _CURRENT.get()
    if operation is not None:
        for token in operation.observations:
            token.check()


def operation_ended() -> bool:
    deadline = current_deadline()
    return deadline is not None and deadline.expired


def check_operation(boundary: str) -> None:
    operation = _CURRENT.get()
    if operation is not None:
        check_observations()
        operation.deadline.check(boundary)


def bounded_seconds(seconds: float, boundary: str, *, negative: bool = False) -> float:
    """Cap a watchdog; never turn a truncated quiet window into success."""
    if not math.isfinite(seconds) or seconds < 0:
        raise ValueError("wait budgets must be finite and nonnegative")
    check_operation(boundary)
    deadline = current_deadline()
    if deadline is None:
        return seconds
    remaining = deadline.remaining
    if negative and remaining < seconds:
        raise OperationExpired(f"operation has insufficient time for the complete quiet window at {boundary}")
    return min(seconds, remaining)


def event_seconds(nominal: float, boundary: str) -> float:
    """
    Returns `deadline.remaining` inside an operation or `dilated(nominal)` outside one as a hang
    guard.
    Never applies a fixed cap inside an operation, because a slow event there is not a stalled one.
    """
    check_operation(boundary)
    deadline = current_deadline()
    return dilated(nominal) if deadline is None else deadline.remaining


@contextmanager
def operation_scope(deadline: Deadline, *, guest: object | None = None,
                    own_resources: bool = False) -> Iterator[Deadline]:
    """
    Borrows timing/observation bounds, optionally owning a distinct resource lifetime
    (`own_resources=True`) so a UI operation finishes cleanup before returning.
    The parent keeps its own resources and retires them only at its existing boundary.
    """
    parent = _CURRENT.get()
    observations = parent.observations if parent is not None else ()
    if parent is not None:
        check_operation("nested operation")
        # The parent's clock stays authoritative. A helper may have constructed
        # its local budget through the observation proxy or a different clock origin;
        # comparing absolute timestamps from those domains would be meaningless.
        deadline = parent.deadline.cap(deadline.remaining, dilate=False)
    authority = getattr(guest, "observation_authority", None)
    if authority is not None:
        observations += (authority.capture(),)
    resources = _RESOURCES.get()
    resource_reset = None
    if resources is None or own_resources:
        resources = {}
        resource_reset = _RESOURCES.set(resources)
    reset = _CURRENT.set(_Operation(deadline, observations))
    failure = None
    try:
        check_operation("operation start")
        yield deadline
        check_operation("operation completion")
    except BaseException as error:
        failure = error
        raise
    finally:
        try:
            if resource_reset is not None:
                _retire_resources(resources, failure)
        finally:
            _CURRENT.reset(reset)
            if resource_reset is not None:
                _RESOURCES.reset(resource_reset)


@contextmanager
def suspend_operation() -> Iterator[None]:
    """Leave an action's expired scope only for bounded, unconditional cleanup."""
    reset = _CURRENT.set(None)
    try:
        yield
    finally:
        _CURRENT.reset(reset)


@contextmanager
def cleanup_on_failure(cleanup: Callable[[], None]) -> Iterator[None]:
    """
    Retires a possibly acquired resource even when its acknowledgement is lost; `cleanup` must be
    idempotent and bounded by its own device watchdog.
    Preserves the original action failure over cleanup failures so uncertain delivery never looks
    like a pre-action failure inviting replay.
    """
    try:
        yield
    except BaseException as error:
        try:
            with suspend_operation():
                cleanup()
        except BaseException as cleanup_error:
            error.add_note(f"operation cleanup also failed: {cleanup_error}")
        raise
