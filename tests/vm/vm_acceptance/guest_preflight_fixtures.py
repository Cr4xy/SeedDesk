"""
Pure data contract isolating preflight code from Guest, shell commands, socket budgets, and signals.
Exposes only the GNOME Terminal absence check so graphical terminal coverage stands on SeedDesk
alone.
"""
from __future__ import annotations

from typing import Protocol

from .operation import Deadline


class PreflightFixtures(Protocol):

    def verify_terminal_absent(self, *, deadline: Deadline) -> None: ...
