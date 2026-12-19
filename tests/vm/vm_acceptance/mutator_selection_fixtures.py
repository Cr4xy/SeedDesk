"""Finite data and Protocol boundary for selection stress tests (no Guest, journal, capture, or
input transport exposed); asserts functional drag/highlight/record structure under CPU contention
with no timing pass/fail threshold.
"""
from __future__ import annotations

from dataclasses import dataclass
from enum import Enum
from typing import Protocol

from .operation import Deadline


class MutatorSelectionExperiment(Enum):

    LAUNCH_SESSION = "mutator-selection-launch-session"
    PREPARE_CHAT = "mutator-selection-prepare-chat"
    SELECTION_SWEEP = "mutator-selection-sweep"
    COPY_SELECTION = "mutator-selection-copy"


@dataclass(frozen=True)
class MutatorSelectionSession:

    allocation: str


@dataclass(frozen=True)
class SelectionChat:

    session: MutatorSelectionSession
    chat_id: int
    messages: int
    lines: int


@dataclass(frozen=True)
class SelectionTarget:

    chat: SelectionChat
    bubble_bounds: tuple[int, int, int, int]
    start: tuple[int, int]
    end: tuple[int, int]
    bounds: tuple[int, int, int, int]
    unselected_pixels: int


@dataclass(frozen=True)
class LaunchSession:
    """Launch the disposable Mutator session and open its window."""


@dataclass(frozen=True)
class PrepareChat:

    session: MutatorSelectionSession
    chat_id: int
    messages: int
    lines: int


@dataclass(frozen=True)
class SelectionSweep:

    target: SelectionTarget


@dataclass(frozen=True)
class CopySelection:

    chat: SelectionChat


@dataclass(frozen=True)
class SelectionSweepResult:

    present_frames: int
    highlight_pixels_added: int
    selection_visible_after_seconds: float
    release_observed_after_seconds: float


class MutatorSelectionFixtures(Protocol):

    def verify_transcript(self, chat: SelectionChat, *, deadline: Deadline) -> None: ...

    def locate_selection(self, chat: SelectionChat, *, deadline: Deadline) -> SelectionTarget: ...
