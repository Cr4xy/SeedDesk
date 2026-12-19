"""Verify the real autostart launcher's graphical env (DISPLAY, Wayland), private bus, Path=, and
companion D-Bus activation on a fresh SeedDesk bus; policy, reports, prefs, restart, reload, and
confirmation live in headless tests.
"""
from __future__ import annotations

from .operation_executor import ScenarioContext


def autostart_phase(context: ScenarioContext) -> None:
    fixtures, deadline = context.fixtures, context.deadline
    session = fixtures.prepare(deadline=deadline(120))
    fixtures.assert_environment(session, deadline=deadline(60))
    fixtures.assert_activation(session, deadline=deadline(30))
