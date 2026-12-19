"""Observe readiness/completion without repeating an action or hiding failure."""
from __future__ import annotations

import math
import sys
import time
_REAL_TIME = time
from contextlib import nullcontext
from typing import Callable, TypeVar

from .causal_trace import (ActionDeadline, ActionKind, ActionOutcome, FixedCallSites,
                          action_boundary, progress_boundary)
from .margins import MarginKind, bounded_wait
from .configuration import Clock, SYSTEM_CLOCK
from .scheduling import DelayLane, sleep_for
from .operation import check_operation, current_deadline, operation_scope

T = TypeVar("T")
U = TypeVar("U")
_WAIT_SITES = FixedCallSites()


class ConditionExpired(ActionDeadline):
    def __init__(self, boundary: str, last: object):
        super().__init__(f"{boundary} did not complete before its observation deadline; last evidence: {str(last)[:512]}")
        self.last = last


def await_condition(observe: Callable[[], T], accepts: Callable[[T], bool], *,
                    boundary: str, seconds: float, interval: float = 0.05,
                    clock: Callable[[], float] | None = None,
                    sleep: Callable[[float], None] | None = None,
                    condition_id: str | None = None,
                    max_interval: float | None = None) -> T:
    """Poll observation only (exceptions fail immediately; action must occur after baselines are
    armed). With `max_interval`, backoff doubles from `interval` up to `max_interval` and aligns to
    `max_interval` multiples from wait start so fast completions return quickly without exceeding
    `max_interval` latency.
    """
    if not math.isfinite(seconds) or seconds <= 0 or not math.isfinite(interval) or interval <= 0:
        raise ValueError("observation budgets must be finite and positive")
    if max_interval is not None and (not math.isfinite(max_interval) or max_interval < interval):
        raise ValueError("a backed-off observation interval must grow to a finite bound")
    parent = current_deadline()
    default_clock = SYSTEM_CLOCK if time is _REAL_TIME else Clock(time.monotonic, time.sleep)
    clock = clock or (parent.clock.monotonic if parent is not None else default_clock.monotonic)
    sleep = sleep or (parent.clock.sleep if parent is not None else default_clock.sleep)
    deadline = parent.cap(seconds) if parent is not None else None
    # Set `budget` to `deadline.remaining` under a parent rather than nominal `seconds`; using
    # nominal left the margin expired early and clamped sleep to 0, causing a screendump spin that
    # starved the guest.
    budget = deadline.remaining if deadline is not None else seconds
    # The error boundary may contain observed values. Only a declared fixed
    # name or the existing source-derived call site goes to the ordinary log.
    condition_id = condition_id or _WAIT_SITES.identity(sys._getframe(1), "wait")
    # Wrap observation in `operation_scope(deadline)` so nested SSH calls share the remaining budget
    # instead of getting fresh timeouts per sample; `margin` keeps the boundary and last observation
    # as failure evidence.
    with action_boundary(ActionKind.STATE_OBSERVATION, default_outcome=ActionOutcome.FAILED) as action, \
            bounded_wait(MarginKind.CONDITION, budget, clock=clock,
                         description=boundary, site=condition_id) as margin, \
            (operation_scope(deadline) if deadline is not None else nullcontext()), \
            progress_boundary(condition_id, kind="wait", clock=deadline.clock.monotonic if deadline is not None else clock,
                              expires=deadline.expires if deadline is not None else margin.deadline) as progress:
        began = clock()
        looked, last = False, None
        while True:
            progress.waiting()
            try:
                observation = observe()
            except ActionDeadline:
                # Let `ActionDeadline` propagate directly; the margin's frame records the wait
                # boundary and last observation beside it so a 30-minute wait is not reported merely
                # as the command that timed out.
                raise
            except Exception as error:
                if not looked or (deadline.remaining if deadline is not None else margin.remaining) > 0:
                    raise
                # If a probe fails after `remaining <= 0`, it failed from the spent shared budget
                # rather than its own fault; raise `ConditionExpired(boundary, last)` to report the
                # wait boundary and last evidence.
                action.outcome = ActionOutcome.DEADLINE
                raise margin.named(ConditionExpired(boundary, last)) from error
            looked, last = True, observation
            margin.evidence = last
            if accepts(last):
                check_operation(boundary)
                action.outcome = ActionOutcome.MATCHED
                margin.matched = True
                return last
            remaining = deadline.remaining if deadline is not None else margin.remaining
            if remaining <= 0:
                action.outcome = ActionOutcome.DEADLINE
                raise margin.named(ConditionExpired(boundary, last))
            # A repetition's seeded jitter moves where in the interval this
            # observation lands, so an assumption about which of two things is
            # seen first is exercised rather than repeated identically.
            pause = interval
            if max_interval is not None:
                elapsed = clock() - began
                grid = (math.floor(elapsed / max_interval + 1e-9) + 1) * max_interval
                pause = min(interval, max(grid - elapsed, 0.0) or max_interval)
                interval = min(interval * 2, max_interval)
            sleep_for(pause, lane=DelayLane.OBSERVATION, clock=Clock(clock, sleep),
                      deadline=deadline, remaining=lambda: margin.remaining)


def observe_action(arm: Callable[[], T], act: Callable[[], None], complete: Callable[[T], U]) -> U:
    """Freeze all observers before one action, including batched event replies."""
    baseline = arm()
    act()
    return complete(baseline)
