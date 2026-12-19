"""Installed PAM/helper witness and one touchscreen OSK unlock: requires independently observed PAM
Accepted plus an inactive curtain for the original reset/attempt/prompt (other lock behavior is in
lock_screen.rs).
"""
from __future__ import annotations

from .operation_executor import ScenarioContext


def pam_helper_boundary_phase(context: ScenarioContext) -> None:
    """Prove the installed PAM/helper boundary (wrong, right, and restored-policy passwords,
    protected-policy refusal, NSS identity binding, EOF, exact exits, independent retirement) and
    one touchscreen unlock.
    """
    context.fixtures.establish_pam_boundary(deadline=context.deadline(120))
    context.fixtures.unlock_with_touchscreen(deadline=context.deadline(120))
