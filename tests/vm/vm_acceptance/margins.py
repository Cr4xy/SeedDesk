"""
Records budget, elapsed time, and remaining margin for every bounded_wait under
tests/vm/vm_acceptance/ (enforced by tests/vm/test_vm_margins.py) using causal_trace's content-free
identity.
Separates DEADLINE waits from SETTLE_WINDOW waits via MARGIN_BOUNDARY_SENSE so widened deadlines or
weakened checks remain visible without mixing margins with their inverse.
"""

from __future__ import annotations

from collections.abc import Callable, Iterator
from contextlib import contextmanager
from dataclasses import dataclass
import json
import os
from pathlib import Path
import sys
import threading
import time
_REAL_TIME = time

from .causal_trace import ActionIdentity, active_identity
from .configuration import ROOT, SYSTEM_CLOCK
from .wait_evidence import WaitFrame
import atomic_file
import private_directories


# Distinct boundaries one run may retain. Call sites are finite, so this is
# only reached by a scenario that generates them, and reaching it is reported
# rather than silently dropping later boundaries.
MAX_MARGIN_BOUNDARIES = 4096

# How many boundaries one document names explicitly. The tightest margins are
# the whole point of the record; the rest are covered by the totals beside
# them.
MAX_REPORTED_BOUNDARIES = 32

MAX_ROLLED_UP_BOUNDARIES = 64

# Per-layer limit (far below MAX_MARGIN_BOUNDARIES); unlike per-repetition docs, a layer records
# every boundary it reached up to this cap so two runs can compare shared boundaries.
MAX_LAYER_REPORTED_BOUNDARIES = 256

# Where a layer's margin document outlives its disposable artifact directory.
MARGIN_ROOT = ROOT / ".artifacts" / "vm-margins"
MARGIN_LEAF = "margins.json"
MARGIN_SCHEMA = 1


class MarginSense:
    """DEADLINE succeeds on reaching the condition (margin = budget left); SETTLE_WINDOW succeeds by
    exhausting the budget undisturbed (no margin, tracks earliest disturbance instead).
    """

    DEADLINE = "deadline"
    SETTLE_WINDOW = "settle_window"


class MarginKind:
    """Fixed observable families for bounded waits so checks waiting on the same thing rank
    together; never reuse a kind whose MARGIN_BOUNDARY_SENSE is the opposite sense.
    """

    CONDITION = "condition"
    JOURNAL = "journal_publication"
    JSON_STATE = "json_state_publication"
    INPUT_STATE = "input_state"
    INPUT_TRANSITION = "input_transition"
    INPUT_RELATIVE = "input_relative"
    SCREEN_FRAME = "screen_frame"
    GUEST_PATH = "guest_path_state"
    CARET = "caret_settle"
    FRAME_UPDATE = "frame_update"
    WINDOW_STATE = "window_state"
    FOCUS_STATE = "focus_state"
    PROCESS_STATE = "process_state"
    SESSION_STATE = "session_state"
    GUEST_FILE = "guest_file_content"
    SEMANTIC_UI = "semantic_ui_state"
    POINTER_STATE = "pointer_state"
    PORTAL_STATE = "portal_exchange"
    TRANSPORT_READY = "guest_transport_ready"
    MUTATOR_STATE = "mutator_state"
    DEVICE_STATE = "device_state"
    NETWORK_STATE = "network_state"
    # Waited on outside any layer's recording scope (shared provisioned-image lock and scheduler
    # reaping of cancelled workers); expected to be absent from layer documents today.
    LOCK_ACQUISITION = "lock_acquisition"
    HOST_PROCESS = "host_process_state"

    JOURNAL_QUIET = "journal_quiet"
    FRAME_QUIET = "frame_quiet"


MARGIN_BOUNDARY_SENSE: dict[str, str] = {
    MarginKind.CONDITION: MarginSense.DEADLINE,
    MarginKind.JOURNAL: MarginSense.DEADLINE,
    MarginKind.JSON_STATE: MarginSense.DEADLINE,
    MarginKind.INPUT_STATE: MarginSense.DEADLINE,
    MarginKind.INPUT_TRANSITION: MarginSense.DEADLINE,
    MarginKind.INPUT_RELATIVE: MarginSense.DEADLINE,
    MarginKind.SCREEN_FRAME: MarginSense.DEADLINE,
    MarginKind.GUEST_PATH: MarginSense.DEADLINE,
    MarginKind.CARET: MarginSense.DEADLINE,
    MarginKind.FRAME_UPDATE: MarginSense.DEADLINE,
    MarginKind.WINDOW_STATE: MarginSense.DEADLINE,
    MarginKind.FOCUS_STATE: MarginSense.DEADLINE,
    MarginKind.PROCESS_STATE: MarginSense.DEADLINE,
    MarginKind.SESSION_STATE: MarginSense.DEADLINE,
    MarginKind.GUEST_FILE: MarginSense.DEADLINE,
    MarginKind.SEMANTIC_UI: MarginSense.DEADLINE,
    MarginKind.POINTER_STATE: MarginSense.DEADLINE,
    MarginKind.PORTAL_STATE: MarginSense.DEADLINE,
    MarginKind.TRANSPORT_READY: MarginSense.DEADLINE,
    MarginKind.MUTATOR_STATE: MarginSense.DEADLINE,
    MarginKind.DEVICE_STATE: MarginSense.DEADLINE,
    MarginKind.NETWORK_STATE: MarginSense.DEADLINE,
    MarginKind.LOCK_ACQUISITION: MarginSense.DEADLINE,
    MarginKind.HOST_PROCESS: MarginSense.DEADLINE,
    MarginKind.JOURNAL_QUIET: MarginSense.SETTLE_WINDOW,
    MarginKind.FRAME_QUIET: MarginSense.SETTLE_WINDOW,
}


def boundary_sense(kind: str) -> str:
    sense = MARGIN_BOUNDARY_SENSE.get(kind)
    if sense is None:
        raise ValueError(
            f"bounded-wait kind {kind!r} declares no boundary sense; add it to "
            "MARGIN_BOUNDARY_SENSE beside the kind it names"
        )
    return sense


@dataclass
class MarginBoundary:

    kind: str
    case_id: str
    helper_id: str
    call_site_id: str
    samples: int = 0
    matched: int = 0
    deadlines: int = 0
    errors: int = 0
    unbudgeted: int = 0
    max_budget_seconds: float = 0.0
    max_elapsed_seconds: float = 0.0
    min_remaining_seconds: float | None = None
    min_remaining_fraction: float | None = None
    min_remaining_budget_seconds: float | None = None
    min_disturbance_seconds: float | None = None
    min_disturbance_fraction: float | None = None
    min_disturbance_budget_seconds: float | None = None

    @property
    def sense(self) -> str:
        return boundary_sense(self.kind)

    @property
    def held(self) -> int:
        """Settle windows this site exhausted undisturbed, which is success."""
        return self.deadlines

    def observe(
        self, budget: float, elapsed: float, matched: bool, raised: bool = False
    ) -> None:
        """
        Fold one sample in; expired deadlines record no margin rather than 0 because retry-loop
        steps (e.g. walk_switcher_to's 5s step) expire by design and would bury real tight margins.
        For SETTLE_WINDOW, matched means the forbidden observation arrived (records earliest
        disturbance); exhausting the budget is success.
        """
        self.samples += 1
        if budget <= 0.0:
            # Zero-budget calls (e.g. Guest.ssh without a transport retry budget) have no wait
            # allowance and must not be folded as margin 0 at the top of the tightest list.
            self.unbudgeted += 1
            return
        self.max_budget_seconds = max(self.max_budget_seconds, budget)
        self.max_elapsed_seconds = max(self.max_elapsed_seconds, elapsed)
        if raised:
            # The body did not finish, so it neither reached its condition nor
            # held its window. Counting it as either would state something the
            # run never observed.
            self.errors += 1
            if self.sense == MarginSense.DEADLINE:
                self.deadlines += 1
            return
        if not matched:
            self.deadlines += 1
            return
        self.matched += 1
        if self.sense == MarginSense.SETTLE_WINDOW:
            fraction = elapsed / budget if budget > 0 else 0.0
            if (
                self.min_disturbance_fraction is None
                or fraction < self.min_disturbance_fraction
            ):
                self.min_disturbance_fraction = fraction
                self.min_disturbance_seconds = elapsed
                self.min_disturbance_budget_seconds = budget
            return
        remaining = max(0.0, budget - elapsed)
        fraction = remaining / budget if budget > 0 else 0.0
        if (
            self.min_remaining_fraction is None
            or fraction < self.min_remaining_fraction
        ):
            self.min_remaining_fraction = fraction
            self.min_remaining_seconds = remaining
            # One identity can cover multiple call sites with different budgets, so store the budget
            # from this specific sample rather than max_budget_seconds.
            self.min_remaining_budget_seconds = budget

    def _identity(self) -> dict[str, object]:
        return {
            "kind": self.kind,
            "boundary": self.sense,
            "case_id": self.case_id,
            "helper_id": self.helper_id,
            "call_site_id": self.call_site_id,
        }

    def dictionary(self) -> dict[str, object]:
        if self.sense == MarginSense.SETTLE_WINDOW:
            return {
                **self._identity(),
                "samples": self.samples,
                # A settle window's success is the budget running out with
                # nothing observed, so the two counters are named for what
                # they mean here rather than borrowing a deadline's words.
                "held": self.held,
                "disturbed": self.matched,
                "errors": self.errors,
                "window_seconds": round(
                    self.max_budget_seconds
                    if self.min_disturbance_budget_seconds is None
                    else self.min_disturbance_budget_seconds,
                    4,
                ),
                "widest_window_seconds": round(self.max_budget_seconds, 4),
                "longest_seconds": round(self.max_elapsed_seconds, 4),
                "earliest_disturbance_seconds": (
                    None
                    if self.min_disturbance_seconds is None
                    else round(self.min_disturbance_seconds, 4)
                ),
                "earliest_disturbance_fraction": (
                    None
                    if self.min_disturbance_fraction is None
                    else round(self.min_disturbance_fraction, 4)
                ),
            }
        return {
            **self._identity(),
            "samples": self.samples,
            "matched": self.matched,
            "deadlines": self.deadlines,
            "errors": self.errors,
            "unbudgeted": self.unbudgeted,
            "budget_seconds": round(
                self.max_budget_seconds
                if self.min_remaining_budget_seconds is None
                else self.min_remaining_budget_seconds,
                4,
            ),
            "widest_budget_seconds": round(self.max_budget_seconds, 4),
            "slowest_seconds": round(self.max_elapsed_seconds, 4),
            "least_remaining_seconds": (
                None
                if self.min_remaining_seconds is None
                else round(self.min_remaining_seconds, 4)
            ),
            "least_remaining_fraction": (
                None
                if self.min_remaining_fraction is None
                else round(self.min_remaining_fraction, 4)
            ),
        }


def _order(boundary: MarginBoundary) -> tuple[float, float, str]:
    return (
        boundary.min_remaining_fraction or 0.0,
        boundary.min_remaining_seconds or 0.0,
        boundary.call_site_id,
    )


def _disturbance_order(boundary: MarginBoundary) -> tuple[float, float, str]:
    return (
        boundary.min_disturbance_fraction or 0.0,
        boundary.min_disturbance_seconds or 0.0,
        boundary.call_site_id,
    )


def _settle_view(
    boundaries: tuple[MarginBoundary, ...], reported: int
) -> dict[str, object]:
    """Summarize SETTLE_WINDOW sites separately from deadlines (no margin; ranking healthy ones
    beside deadlines would place them as tightest), sorted by earliest disturbance.
    """
    disturbed = [boundary for boundary in boundaries if boundary.matched]
    return {
        "boundaries": len(boundaries),
        "samples": sum(boundary.samples for boundary in boundaries),
        "held": sum(boundary.held for boundary in boundaries),
        "disturbed": sum(boundary.matched for boundary in boundaries),
        "errors": sum(boundary.errors for boundary in boundaries),
        "unbudgeted": sum(boundary.unbudgeted for boundary in boundaries),
        "earliest_disturbed": [
            boundary.dictionary()
            for boundary in sorted(disturbed, key=_disturbance_order)[:reported]
        ],
    }


def _view(
    boundaries: tuple[MarginBoundary, ...], omitted: int, reported: int
) -> dict[str, object]:
    settles = tuple(
        boundary
        for boundary in boundaries
        if boundary.sense == MarginSense.SETTLE_WINDOW
    )
    deadlines = tuple(
        boundary for boundary in boundaries if boundary.sense == MarginSense.DEADLINE
    )
    # A site every sample of which had no budget waited for nothing on a
    # deadline, so it belongs in neither ranking: not among the margins, and
    # not among the waits that never matched one.
    budgeted = [
        boundary
        for boundary in deadlines
        if boundary.samples > boundary.unbudgeted
    ]
    matched = [boundary for boundary in budgeted if boundary.matched]
    never = [boundary for boundary in budgeted if not boundary.matched]
    return {
        # These totals are the deadlines: the waits that have a margin. The
        # settle windows are counted in their own view because none of them
        # does, and adding the two would average a quantity with its inverse.
        "boundaries": len(deadlines),
        "samples": sum(boundary.samples for boundary in deadlines),
        "matched": sum(boundary.matched for boundary in deadlines),
        "deadlines": sum(boundary.deadlines for boundary in deadlines),
        "errors": sum(boundary.errors for boundary in deadlines),
        "unbudgeted": sum(boundary.unbudgeted for boundary in deadlines),
        "unbudgeted_boundaries": len(deadlines) - len(budgeted),
        "omitted_boundaries": omitted,
        "tightest": [
            boundary.dictionary()
            for boundary in sorted(matched, key=_order)[:reported]
        ],
        # Budgeted waits never satisfied in any sample (typically intentional retry-loop steps or
        # dead checks); reported separately rather than ranked as tightest.
        "never_matched": [
            boundary.dictionary()
            for boundary in sorted(
                never, key=lambda entry: (-entry.samples, entry.call_site_id)
            )[:reported]
        ],
        "settle_windows": _settle_view(settles, reported),
    }


class MarginLedger:

    def __init__(self, *, limit: int = MAX_MARGIN_BOUNDARIES) -> None:
        if limit <= 0:
            raise ValueError("a margin ledger retains at least one boundary")
        self.limit = limit
        self._lock = threading.Lock()
        self._boundaries: dict[tuple[str, str, str, str], MarginBoundary] = {}
        self._omitted = 0
        self._samples = 0

    def record(
        self,
        kind: str,
        identity: ActionIdentity,
        *,
        budget: float,
        elapsed: float,
        matched: bool,
        raised: bool = False,
    ) -> None:
        boundary_sense(kind)
        key = (kind, identity.case_id, identity.helper_id, identity.call_site_id)
        with self._lock:
            self._samples += 1
            boundary = self._boundaries.get(key)
            if boundary is None:
                if len(self._boundaries) >= self.limit:
                    self._omitted += 1
                    return
                boundary = MarginBoundary(
                    kind=kind,
                    case_id=identity.case_id,
                    helper_id=identity.helper_id,
                    call_site_id=identity.call_site_id,
                )
                self._boundaries[key] = boundary
            boundary.observe(budget, elapsed, matched, raised)

    def boundaries(self) -> tuple[MarginBoundary, ...]:
        with self._lock:
            return tuple(self._boundaries.values())

    def samples(self) -> int:
        """Every sample offered, including the ones a full ledger omitted."""
        with self._lock:
            return self._samples

    def document(
        self, *, reported: int = MAX_REPORTED_BOUNDARIES
    ) -> dict[str, object]:
        with self._lock:
            omitted = self._omitted
        return _view(self.boundaries(), omitted, reported)


def rolled_up(
    ledgers: list[MarginLedger], *, reported: int = MAX_ROLLED_UP_BOUNDARIES
) -> dict[str, object]:

    combined: dict[tuple[str, str, str, str], MarginBoundary] = {}
    omitted = 0
    for ledger in ledgers:
        for boundary in ledger.boundaries():
            key = (
                boundary.kind,
                boundary.case_id,
                boundary.helper_id,
                boundary.call_site_id,
            )
            existing = combined.get(key)
            if existing is None:
                if len(combined) >= MAX_MARGIN_BOUNDARIES:
                    omitted += 1
                    continue
                combined[key] = MarginBoundary(
                    kind=boundary.kind,
                    case_id=boundary.case_id,
                    helper_id=boundary.helper_id,
                    call_site_id=boundary.call_site_id,
                    samples=boundary.samples,
                    matched=boundary.matched,
                    deadlines=boundary.deadlines,
                    errors=boundary.errors,
                    unbudgeted=boundary.unbudgeted,
                    max_budget_seconds=boundary.max_budget_seconds,
                    max_elapsed_seconds=boundary.max_elapsed_seconds,
                    min_remaining_seconds=boundary.min_remaining_seconds,
                    min_remaining_fraction=boundary.min_remaining_fraction,
                    min_remaining_budget_seconds=(
                        boundary.min_remaining_budget_seconds
                    ),
                    min_disturbance_seconds=boundary.min_disturbance_seconds,
                    min_disturbance_fraction=boundary.min_disturbance_fraction,
                    min_disturbance_budget_seconds=(
                        boundary.min_disturbance_budget_seconds
                    ),
                )
                continue
            existing.samples += boundary.samples
            existing.matched += boundary.matched
            existing.deadlines += boundary.deadlines
            existing.errors += boundary.errors
            existing.unbudgeted += boundary.unbudgeted
            existing.max_budget_seconds = max(
                existing.max_budget_seconds, boundary.max_budget_seconds
            )
            existing.max_elapsed_seconds = max(
                existing.max_elapsed_seconds, boundary.max_elapsed_seconds
            )
            if boundary.min_remaining_fraction is not None and (
                existing.min_remaining_fraction is None
                or boundary.min_remaining_fraction < existing.min_remaining_fraction
            ):
                existing.min_remaining_fraction = boundary.min_remaining_fraction
                existing.min_remaining_seconds = boundary.min_remaining_seconds
                existing.min_remaining_budget_seconds = (
                    boundary.min_remaining_budget_seconds
                )
            if boundary.min_disturbance_fraction is not None and (
                existing.min_disturbance_fraction is None
                or boundary.min_disturbance_fraction
                < existing.min_disturbance_fraction
            ):
                existing.min_disturbance_fraction = boundary.min_disturbance_fraction
                existing.min_disturbance_seconds = boundary.min_disturbance_seconds
                existing.min_disturbance_budget_seconds = (
                    boundary.min_disturbance_budget_seconds
                )
    return _view(tuple(combined.values()), omitted, reported)


# Module-level stack rather than a ContextVar because follower threads can complete waits started on
# the scenario thread; a stack allows inner repetition ledgers inside an outer layer ledger.
_LEDGER_STACK: list[MarginLedger] = []
_ACTIVE_LOCK = threading.Lock()


def active_ledger() -> MarginLedger | None:
    stack = _LEDGER_STACK
    return stack[-1] if stack else None


@contextmanager
def recording_margins(ledger: MarginLedger) -> Iterator[MarginLedger]:

    with _ACTIVE_LOCK:
        _LEDGER_STACK.append(ledger)
    try:
        yield ledger
    finally:
        with _ACTIVE_LOCK:
            if _LEDGER_STACK and _LEDGER_STACK[-1] is ledger:
                _LEDGER_STACK.pop()
            elif ledger in _LEDGER_STACK:
                # Only reachable if two blocks were closed out of order, which
                # would silently misattribute every later sample.
                _LEDGER_STACK.remove(ledger)
                raise RuntimeError("margin ledgers were closed out of order")


class BoundedWait(WaitFrame):
    """Single source of truth for a wait's deadline and WaitFrame in wait_evidence: callers poll
    this deadline rather than recomputing time.monotonic() + budget, and failures report its last
    evidence.
    """

    __slots__ = ("matched",)

    def __init__(
        self, budget: float, started: float, clock: Callable[[], float], **frame
    ) -> None:
        super().__init__(budget, started, clock, **frame)
        self.matched = False

    @property
    def deadline(self) -> float:
        return self.started + self.budget

    @property
    def remaining(self) -> float:
        return max(0.0, self.deadline - self._clock())

    @property
    def expired(self) -> bool:
        return self._clock() >= self.deadline


def caller_monotonic(frame: object) -> Callable[[], float]:
    """Reads the caller module's installed time.monotonic (light observer proxy or
    scripted_guest.ScriptedClock.drives) rather than this module's real clock, which would never
    reach deadlines in scripted runs (guarded by test_vm_harness.WaitHelperContractTests).
    """
    installed = getattr(frame, "f_globals", {}).get("time")
    monotonic = getattr(installed, "monotonic", None)
    if callable(monotonic) and installed is not _REAL_TIME:
        return monotonic
    return SYSTEM_CLOCK.monotonic


class BoundedWaitScope:
    """Must be a class rather than a @contextmanager generator because a generator body runs inside
    contextlib, hiding the caller frame needed to read its installed clock.
    """

    __slots__ = ("kind", "budget", "clock", "observation", "ledger", "identity", "frame")

    def __init__(
        self, kind: str, budget: float, clock: Callable[[], float], **frame
    ) -> None:
        self.kind = kind
        self.budget = budget
        self.clock = clock
        self.observation: BoundedWait | None = None
        self.ledger: MarginLedger | None = None
        self.identity: ActionIdentity | None = None
        self.frame = frame

    def __enter__(self) -> BoundedWait:
        started = self.clock()
        self.observation = BoundedWait(
            self.budget, started, self.clock, family=self.kind, **self.frame
        )
        self.ledger = active_ledger()
        if self.ledger is not None:
            self.identity = active_identity()
        self.observation._open()
        return self.observation

    def __exit__(self, kind, value, traceback) -> bool:
        ledger, observation = self.ledger, self.observation
        if observation is not None:
            observation._close(value)
        if ledger is None or observation is None:
            return False
        ledger.record(
            self.kind,
            self.identity,
            budget=self.budget,
            elapsed=self.clock() - observation.started,
            matched=False if value is not None else observation.matched,
            raised=value is not None,
        )
        return False


def bounded_wait(
    kind: str,
    budget: float,
    *,
    clock: Callable[[], float] | None = None,
    description: str | None = None,
    site: str | None = None,
) -> BoundedWaitScope:
    """
    Record a bounded wait using the post-dilation budget and caller's installed clock (set matched
    on success, or on forbidden arrival for SETTLE_WINDOW; raised waits count as neither).
    Unfinished waits report description, source site (or call site), and body-set evidence via
    wait_evidence.
    """
    caller = sys._getframe(1)
    return BoundedWaitScope(
        kind,
        budget,
        clock or caller_monotonic(caller),
        description=description,
        site=site,
        code=caller.f_code,
        position=caller.f_lasti,
    )


def instrumentation_cost(
    samples: int, *, iterations: int = 4000
) -> dict[str, object]:
    """Calibrated post-guest over iterations rather than timing around each sample, which would
    double the clock-read overhead being bounded (two clock reads, identity read, and locked fold
    per sample).
    """
    calibration = MarginLedger()
    with recording_margins(calibration):
        started = time.monotonic()
        for _ in range(iterations):
            with bounded_wait(MarginKind.CONDITION, 1.0) as observation:
                observation.matched = True
        elapsed = time.monotonic() - started
    per_sample = elapsed / iterations if iterations else 0.0
    return {
        "samples": samples,
        "calibration_iterations": iterations,
        "per_sample_nanoseconds": round(per_sample * 1e9),
        "estimated_seconds": round(per_sample * samples, 4),
        "basis": "per_sample_calibration_after_the_run",
    }


def margin_record_directory(work: Path) -> Path:
    return MARGIN_ROOT / work.name.removeprefix(".").removesuffix(".active")


def margin_document(
    ledger: MarginLedger,
    *,
    mode: str,
    standing: str,
    selected_case: str | None,
    planned_cases: tuple[str, ...],
    outcome: str,
    dilation: float | None = None,
) -> dict[str, object]:
    return {
        "schema": MARGIN_SCHEMA,
        "kind": "vm-margins",
        "mode": mode,
        "standing": standing,
        "selected_case": selected_case,
        "planned_cases": list(planned_cases),
        "outcome": outcome,
        "budget_dilation": None if dilation is None else round(dilation, 4),
        "instrumentation": instrumentation_cost(ledger.samples()),
        "margins": ledger.document(reported=MAX_LAYER_REPORTED_BOUNDARIES),
    }


def write_margin_document(directory: Path, document: dict[str, object]) -> Path:
    private_directories.private_directory(directory, exist_ok=True)
    destination = directory / MARGIN_LEAF
    encoded = json.dumps(document, indent=2, sort_keys=True) + "\n"
    partial = directory / f"{MARGIN_LEAF}.partial"
    atomic_file.write_text(partial, encoded, encoding="utf-8")
    os.replace(partial, destination)
    return destination
