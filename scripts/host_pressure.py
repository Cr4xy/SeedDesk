#!/usr/bin/env python3
"""Wall-clock budgets generous enough that only a hard stall trips them.

A time limit here catches a hang, not slowness. The VM acceptance layers and the
performance runner give every guest command and prepared workload a finite
budget so one wedged helper cannot strand the run. That is the whole job: notice
that something never happened, never that something was merely slow.

So a stall-catching budget is the written value multiplied by a flat
`GENEROUS_STALL_FACTOR`, not by any measurement of how busy the machine is. A
deadline tuned tightly enough to notice a slow host is a deadline that flakes on
a slow host, so we do not tune them tightly and we do not measure the host at
all. Ten is far past any slowdown an oversubscribed host imposes on a functional
wait, and the per-run cap in `run-vm-layer.sh` remains the final backstop
against a genuine hang.

A settle window, in which something must *not* happen, is different: it is a
deliberate fixed wait to observe an absence, and stretching it only makes the
test slower while proving the same thing. Those are never made generous; the
scenario deadline factory marks them `dilate=False`. Everything that waits for
something to happen is a stall-catcher and is made generous.

`SEEDDESK_BUDGET_DILATION` pins the factor for a process that must work against a
known multiplier; an unusable value is ignored rather than fatal.
`crates/seeddesk-mutator-backend/src/host_pressure.rs` is the other half of this
declaration; keep `GENEROUS_STALL_FACTOR` and `MAXIMUM_DILATION` equal.
"""

from __future__ import annotations

import os

GENEROUS_STALL_FACTOR = 10.0

# A ceiling on a pinned factor, so a stray environment value cannot turn a hung
# command into one that is merely waiting. Kept equal to the Rust half.
MAXIMUM_DILATION = 16.0

# Pins the factor for this process, within the same ceiling. A test of something
# that depends on a budget uses it to work against a known multiplier.
PINNED_DILATION_VARIABLE = "SEEDDESK_BUDGET_DILATION"


class Reading:

    __slots__ = ("factor",)

    def __init__(self, factor: float) -> None:
        self.factor = factor


def _pinned_factor() -> float | None:

    raw = os.environ.get(PINNED_DILATION_VARIABLE)
    if raw is None:
        return None
    try:
        pinned = float(raw)
    except ValueError:
        return None
    if pinned != pinned or pinned in (float("inf"), float("-inf")):
        return None
    return min(max(pinned, 1.0), MAXIMUM_DILATION)


def reset_cache() -> None:
    """No host reading is cached any more; kept so existing callers still import it."""


def dilation() -> float:

    pinned = _pinned_factor()
    return pinned if pinned is not None else GENEROUS_STALL_FACTOR


def dilated(nominal_seconds: float) -> float:

    return nominal_seconds * dilation()


def timeout_report(description: str, nominal: float, budget: float) -> str:
    """Keep the standard leading timeout sentence for tooling, then note any dilation so readers
    know the failure is a hard stall rather than a slow host.
    """

    report = f"{description} exceeded its {budget:g}-second deadline"
    if nominal > 0.0 and budget > nominal:
        report += (
            f"; the {nominal:g}-second budget was made {budget / nominal:g}× "
            "generous, so running past it is a hard stall, not a slow host"
        )
    return report


def main() -> int:

    print(f"stall-catcher budgets are {dilation():g}× the written value")
    for nominal in (30.0, 60.0, 300.0):
        print(f"  {nominal:g}s budget -> {dilated(nominal):.1f}s")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
