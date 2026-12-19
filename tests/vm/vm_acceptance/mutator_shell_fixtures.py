"""Pure data/Protocol boundary for the Mutator shell scenario (no Guest, shell, raw input, journal,
or process signals exposed); frame captures cross as opaque host-path values via the graph's FRAME
codec.
"""
from __future__ import annotations

from dataclasses import dataclass
from enum import Enum
from typing import Protocol

from .operation import Deadline


class MutatorShellExperiment(Enum):

    OPEN_WINDOW = "open the Mutator with Super+A and prove the window it maps"
    EXERCISE_WINDOW_CONTROLS = "drive a window's bar menu"
    SURVIVE_A_CRASH = "open a disposable second Mutator and kill it abruptly"
    DISMISS_CRASH_NOTIFICATION = "open the crash notice in history and retire it"
    START_CODEX_CHAT = "select a Codex backend for the first chat"


@dataclass(frozen=True)
class MutatorLaunch:

    #: The guardian PID as process discovery published it, still a decimal
    #: string so the snapshot graph can validate it before it becomes an int.
    guardian_pid: str
    frontend_pid: int


@dataclass(frozen=True)
class CrashSurvival:
    """Notification pixel baselines captured after the disposable second window took focus and
    before the kill, so subsequent popup, history, and dismissal checks measure transitions from
    that exact state.
    """

    notification_before: object
    screen_height: int
    card_before: int
    selected_before: int
    unread_before: int
    center_before: int


@dataclass(frozen=True)
class CrashInvestigation:

    incident_id: str
    chat_identity: str
    chat_number: int
    worktree: str
    branch: str




@dataclass(frozen=True)
class OpenWindow:
    """Open the Mutator with Super+A."""


@dataclass(frozen=True)
class ExerciseWindowControls:
    launch: MutatorLaunch


@dataclass(frozen=True)
class SurviveACrash:
    launch: MutatorLaunch


@dataclass(frozen=True)
class DismissCrashNotification:
    survival: CrashSurvival


@dataclass(frozen=True)
class StartCodexChat:
    empty: object


class MutatorShellFixtures(Protocol):

    def assert_usage_reading_published(self, launch: MutatorLaunch, *,
                                       deadline: Deadline) -> object: ...

    def assert_crash_investigation(self, *, deadline: Deadline) -> CrashInvestigation: ...

    def retire_crash_investigation(self, investigation: CrashInvestigation, *,
                                   deadline: Deadline) -> None: ...

    def assert_merge_manager_online(self, *, deadline: Deadline) -> None: ...

    def publish(self, investigation: CrashInvestigation, empty: object,
                launch: MutatorLaunch, initial: object, *, deadline: Deadline) -> tuple: ...
