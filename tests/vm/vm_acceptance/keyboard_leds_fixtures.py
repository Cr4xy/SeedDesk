"""Protocol and experiment definitions separating the test body from the backend that owns the
disposable session, guest evdev probe, artifact, and bounded stop.
"""
from __future__ import annotations

from dataclasses import dataclass
from enum import Enum
from typing import Protocol

from .operation import Deadline


class KeyboardLedsExperiment(Enum):
    OWNED_INPUT = "qualify finite uinput reports through actual libinput consumption"


@dataclass(frozen=True)
class QualifyOwnedInput:
    """One fresh keyboard and relative device, exact ACKs and actual removal."""


class KeyboardLedsFixtures(Protocol):
    def start_desktop(self, *, deadline: Deadline) -> None: ...
    def verify_indicators(self, *, deadline: Deadline) -> None: ...
