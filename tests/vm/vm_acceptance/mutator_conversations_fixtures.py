"""Isolates ordinary conversation scenarios from Guest/shell/raw-input/journal-parsing details via
finite fixture reads and declared physical experiments (Mutator emits journal facts rather than a
semantic control tree; archive/restore and merge-manager run in `manager::tests::daemon`).
"""
from __future__ import annotations

from dataclasses import dataclass
from enum import Enum
from typing import Protocol

from .operation import Deadline

CODEX_BACKEND = "codex"
CLAUDE_BACKEND = "claude"


class MutatorConversationsExperiment(Enum):

    FIRST_CODEX_TURN = "start an installed Codex chat and leave its first turn complete"
    VERIFY_WIDGET_PICKER_SCANOUT = "show widget-picker feedback on the scanned-out Mutator"
    START_CLAUDE_CHAT = "open a second chat on the Claude backend"
    SEND_FIRST_MESSAGE = "write and start a chat's first message"
    SELECT_CHAT = "select a chat row and leave its conversation showing"
    VERIFY_RAW_CONSENT = "release one raw diagnostic snapshot through the trusted consent card"


@dataclass(frozen=True)
class NoParams:
    """A physical step that takes only the running conversation it inherits."""


@dataclass(frozen=True)
class FirstCodexTurn:
    chat_id: int
    text: str
    #: Preserve the inherited first frame contract; full mode leaves the
    #: portable partial/final answer comparison to the hosted native test.
    opened: object


@dataclass(frozen=True)
class SendFirst:
    chat_id: int
    text: str


@dataclass(frozen=True)
class ChatSelect:
    identity: str
    backend: str
    row_index: int
    expected_target: str


@dataclass(frozen=True)
class RawConsent:
    payload_pid: int
    crash_incident_id: str


class MutatorConversationsFixtures(Protocol):
    """No command strings, arbitrary paths, keypresses, clicks or callbacks."""

    def begin(self, journal: str, *, deadline: Deadline) -> None: ...

    def journal(self, *, deadline: Deadline) -> str: ...

    def retain_live_session(self, guardian_pid: int, *, deadline: Deadline) -> None: ...

    def correlate_codex_host(self, guardian_pid: int, *, deadline: Deadline) -> int: ...

    def agent_payload_pid(self, backend: str, *, deadline: Deadline) -> int: ...

    def chat_identity(self, chat_id: int, *, deadline: Deadline) -> str: ...

    def await_claude_first_turn(self, *, deadline: Deadline) -> None: ...

    def conversation_evidence(self, incident: str, *, deadline: Deadline) -> object: ...

    def assert_crash_capsule_masked(self, codex_payload_pid: int, crash_incident_id: str, *,
                                    deadline: Deadline) -> None: ...
