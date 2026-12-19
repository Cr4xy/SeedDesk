"""
Pure data contract for the full-mode shutdown scenario: ordinary case code receives no Guest, shell,
monitor, journal, /proc, or signal; kernel-consumed VT switch and physical inputs go through
FullShutdownExperiment.
"""
from __future__ import annotations

from dataclasses import dataclass
from enum import Enum
from typing import Protocol

from .operation import Deadline
from .ui_outcomes import WindowRef


class FullShutdownExperiment(Enum):
    """The narrow physical steps the ordinary surface cannot express."""

    #: Send the host VT-switch chord via monitor and wait for release; the guest kernel consumes
    #: this
    #: chord before any compositor, so active VT and fault records are read separately by the
    #: fixture.
    SWITCH_TO_HOST = "send the host VT-switch chord and see it released"
    #: Open a fresh Mutator via Super+A and type one prompt into each resumed chat; all surrounding
    #: record, process, and transcript checks remain backend-owned.
    RESUME_CONVERSATIONS = "open a fresh Mutator and type one prompt into each resumed chat"
    #: The shared desktop verifiers and the polite start shutdown: start-menu
    #: searches, terminal commands, popup probes, the print key, pointer
    #: walks and the host VT chord, every one of them real input.
    FINISH_DESKTOP_AND_SHUTDOWN = "drive the shared desktop verifiers and the polite start shutdown"


class SwitchToHost:

    __slots__ = ()


class FinishDesktopAndShutdown:

    __slots__ = ()


@dataclass(frozen=True)
class ResumeConversations:

    claude_identity: str
    codex_identity: str


class FullShutdownFixtures(Protocol):
    """
    Finite fixture protocol with no input transport; the backend retains the live tree and
    pre-action journal baselines between calls so the case body threads no state.
    """

    def bind_terminal(self, terminal: WindowRef, *, deadline: Deadline) -> None: ...

    def capture_live_tree(self, claude_identity: str, codex_identity: str,
                          stream_log: str, *, conversation_evidence,
                          deadline: Deadline) -> None: ...

    def await_host_session(self, *, deadline: Deadline) -> None: ...

    def restart_and_verify_replacement(self, *, deadline: Deadline) -> None: ...

    def bind_replacement_session(self, *, deadline: Deadline) -> None: ...

    def run_vt9_collision_checks(self, *, deadline: Deadline) -> None: ...

    def launch_permission_fault(self, *, deadline: Deadline) -> None: ...

    def verify_permission_fault_recovery(self, *, deadline: Deadline) -> None: ...

    def launch_noop_switch_fault(self, *, deadline: Deadline) -> None: ...

    def verify_noop_switch_recovery(self, *, deadline: Deadline) -> None: ...

    def run_operational_command_checks(self, *, deadline: Deadline) -> None: ...

    def stop_installed_session(self, *, deadline: Deadline) -> None: ...

    def capture_failure(self, error: BaseException, *, deadline: Deadline) -> None: ...
