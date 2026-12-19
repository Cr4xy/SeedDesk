"""Finite installed-PAM scenario contract; no helper or command escapes it."""
from __future__ import annotations

from typing import Protocol

from .operation import Deadline


# Content-free terminal receipts required from each distinct installed helper.
INSTALLED_ATTEMPTS = (
    ("wrong_password", {"outcome": "rejected", "retry_after_micros": 0}, 0),
    ("right_password", {"outcome": "accepted"}, 0),
    ("root_session", None, 1),
    ("mismatched_identity", None, 1),
    ("unprotected_policy", None, 1),
    ("missing_policy", None, 1),
    ("restored_password", {"outcome": "accepted"}, 0),
)


class PamUnlockFixtures(Protocol):
    """The runner owns the installed driver, policy backup and restoration."""

    def establish_pam_boundary(self, *, deadline: Deadline) -> None: ...

    def unlock_with_touchscreen(self, *, deadline: Deadline) -> None: ...
