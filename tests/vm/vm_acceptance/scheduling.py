"""Own deliberate timing perturbations, independently of observation wrappers."""
from __future__ import annotations

from collections import deque
from contextlib import contextmanager
from dataclasses import dataclass
from enum import Enum
import hashlib
import math
import threading
from typing import Callable, Iterator

from .causal_trace import active_identity
from .configuration import Clock, SYSTEM_CLOCK
from .operation import Deadline, check_operation, current_deadline


class DelayLane(str, Enum):
    OBSERVATION = "observation"
    NAVIGATION = "navigation"
    INPUT = "input"
    LEGACY_SAMPLE = "legacy_sample"


@dataclass(frozen=True)
class DelayChoice:
    boundary: tuple[str, str, str, str]
    occurrence: int
    seconds: float


class RepetitionJitter:
    """Independent deterministic delay streams per semantic boundary; seed controls assigned delays
    (not host scheduling or guest delivery), and the bounded trace omits command arguments, UI
    labels, file paths, and scenario content.
    """

    TRACE_LIMIT = 256

    def __init__(self, seed: str, milliseconds: int) -> None:
        self.seed = seed
        self.milliseconds = max(0, milliseconds)
        self._lock = threading.Lock()
        self._occurrences: dict[tuple[str, str, str, str], int] = {}
        self._trace: deque[dict[str, object]] = deque(maxlen=self.TRACE_LIMIT)
        self._recorded = 0
        self.draws = 0

    def choose(self, lane: DelayLane) -> DelayChoice:
        identity = active_identity()
        key = (identity.case_id, identity.helper_id, identity.call_site_id, lane.value)
        with self._lock:
            occurrence = self._occurrences.get(key, 0) + 1
            self._occurrences[key] = occurrence
            if self.milliseconds <= 0:
                return DelayChoice(key, occurrence, 0.0)
            self.draws += 1
        # Length-delimited fields keep distinct identities distinct, without
        # allowing another lane's polling to consume this lane's next value.
        digest = hashlib.sha256()
        for field in (self.seed, *key, str(occurrence)):
            encoded = field.encode("utf-8")
            digest.update(len(encoded).to_bytes(8, "big"))
            digest.update(encoded)
        fraction = int.from_bytes(digest.digest()[:8], "big") / (1 << 64)
        return DelayChoice(key, occurrence, fraction * self.milliseconds / 1000.0)

    def seconds(self) -> float:
        """Sample the explicit legacy lane; production delays use sleep_for."""
        return self.choose(DelayLane.LEGACY_SAMPLE).seconds

    def pause(self) -> None:
        sleep_for(0.0, lane=DelayLane.INPUT, scheduler=self)

    def record(self, choice: DelayChoice, *, requested: float, scheduled: float,
               elapsed: float, remaining: float | None, completed: bool) -> None:
        with self._lock:
            self._recorded += 1
            self._trace.append({
                "sequence": self._recorded,
                "case_id": choice.boundary[0],
                "helper_id": choice.boundary[1],
                "call_site_id": choice.boundary[2],
                "lane": choice.boundary[3],
                "occurrence": choice.occurrence,
                "requested_seconds": requested,
                "assigned_jitter_seconds": choice.seconds,
                "scheduled_seconds": scheduled,
                "elapsed_seconds": elapsed,
                "remaining_before_sleep_seconds": remaining,
                "sleep_completed": completed,
            })

    def document(self) -> dict[str, object]:
        with self._lock:
            return {"schema": 1, "seed": self.seed, "draws": self.draws,
                    "recorded": self._recorded, "omitted": self._recorded - len(self._trace),
                    "delays": list(self._trace)}


# One worker process runs one repetition. Follower threads may observe its
# schedule, so process ownership is intentional; each semantic lane is separate.
_ACTIVE_JITTER: RepetitionJitter | None = None
_JITTER_LOCK = threading.Lock()


def active_jitter() -> RepetitionJitter | None:
    return _ACTIVE_JITTER


@contextmanager
def injecting_jitter(jitter: RepetitionJitter) -> Iterator[RepetitionJitter]:
    global _ACTIVE_JITTER
    with _JITTER_LOCK:
        if _ACTIVE_JITTER is not None:
            raise RuntimeError("two repetitions cannot inject jitter in one process")
        _ACTIVE_JITTER = jitter
    try:
        yield jitter
    finally:
        with _JITTER_LOCK:
            _ACTIVE_JITTER = None


def sleep_for(seconds: float, *, lane: DelayLane,
              clock: Clock | None = None, deadline: Deadline | None = None,
              remaining: Callable[[], float] | None = None,
              scheduler: RepetitionJitter | None = None) -> None:
    """Assigns and clamps a delay; omitted clock uses the active deadline (else system clock), raw
    legacy sleeps skip the light observer's time proxy, and remaining() may use another clock origin
    so only remaining durations (never cross-clock instants) are compared.
    """
    if not math.isfinite(seconds) or seconds < 0:
        raise ValueError("a deliberate delay must be finite and nonnegative")
    if not isinstance(lane, DelayLane):
        raise TypeError("a deliberate delay requires a typed lane")
    check_operation("scheduling a deliberate delay")
    deadline = deadline or current_deadline()
    clock = clock or (deadline.clock if deadline is not None else SYSTEM_CLOCK)
    if deadline is not None:
        deadline.check("scheduling a deliberate delay")
    scheduler = scheduler or active_jitter()
    choice = scheduler.choose(lane) if scheduler is not None else None
    scheduled = seconds + (choice.seconds if choice is not None else 0.0)
    budgets = []
    if remaining is not None:
        available = remaining()
        if not math.isfinite(available):
            raise ValueError("a remaining delay budget must be finite")
        budgets.append(max(0.0, available))
    if deadline is not None:
        budgets.append(deadline.remaining)
    available = min(budgets) if budgets else None
    if available is not None:
        scheduled = min(scheduled, available)
    started = clock.monotonic()
    completed = False
    try:
        if scheduled > 0:
            clock.sleep(scheduled)
        completed = True
    finally:
        if scheduler is not None and choice is not None:
            scheduler.record(choice, requested=seconds, scheduled=scheduled,
                             elapsed=max(0.0, clock.monotonic() - started),
                             remaining=available, completed=completed)
    if lane is DelayLane.INPUT:
        check_operation("sending input after its scheduled delay")
        if deadline is not None:
            deadline.check("sending input after its scheduled delay")


def jitter_pause() -> None:
    sleep_for(0.0, lane=DelayLane.INPUT)


def jitter_seconds() -> float:
    jitter = active_jitter()
    return 0.0 if jitter is None else jitter.seconds()


# Paces polls equal to last observation cost (<=50% duty cycle): flat 0.1s sleeps (>80% duty cycle
# on ~450ms-2s collections) starved the app's 4s service requests ("SeedDesk could not be reached"
# in mouse-control).
# Floor 0.1s prevents cheap-poll spinning; ceiling 2.0s caps blind intervals on starved hosts.
OBSERVATION_QUIET_FLOOR = 0.1
OBSERVATION_QUIET_CEILING = 2.0

# Retry pace for ensure (never dilated, not a stall-catcher): long enough for a press to reach the
# app and show in a complete observation, short enough that a dropped press costs seconds rather
# than the whole budget.
ENSURE_REPEAT_PRESS_SECONDS = 5.0


def observation_pause(deadline: Deadline, cost: float) -> None:
    if not math.isfinite(cost) or cost < 0:
        raise ValueError("an observation cost must be finite and nonnegative")
    deadline.check("awaiting the operation's next observation")
    quiet = max(OBSERVATION_QUIET_FLOOR, min(cost, OBSERVATION_QUIET_CEILING))
    sleep_for(min(quiet, deadline.remaining), lane=DelayLane.NAVIGATION,
              clock=deadline.clock, deadline=deadline)
