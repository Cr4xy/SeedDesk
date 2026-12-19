"""
Shared graphical-session preflight: proves the guest has no GNOME Terminal so terminal coverage
stands on SeedDesk alone.
Uses a 30s deadline generous enough to trip only on a hard stall, never a slow host.
"""
from __future__ import annotations

from .operation_executor import ScenarioContext


def graphical_preflight_phase(context: ScenarioContext) -> None:
    context.fixtures.verify_terminal_absent(deadline=context.deadline(30))
