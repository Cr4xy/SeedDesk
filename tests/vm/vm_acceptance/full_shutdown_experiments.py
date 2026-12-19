"""The guest kernel intercepts the VT-switch chord before any compositor, so it goes through the
emulator monitor with no ack (`switch_display_vt` waits only for key release; fixtures observe the
resulting VT/fault afterward). Power-cycle resume and the closing desktop walk run as experiments
because they drive real input.
"""
from __future__ import annotations

from dataclasses import dataclass

from .configuration import HOST_DESKTOP_SWITCH_KEY
from .keyboard import switch_display_vt
from .operation import operation_scope
from .full_shutdown_fixtures import (
    FinishDesktopAndShutdown, FullShutdownExperiment, ResumeConversations, SwitchToHost,
)


@dataclass(frozen=True)
class ExperimentBinding:
    parameter_type: type
    handler: object
    settlement: object = None


def bind_full_shutdown_experiments(guest, backend):
    def switch_to_host(parameters, *, deadline):
        backend.require_active()
        with operation_scope(deadline, guest=guest):
            # Send the switch chord and see it released. The switch itself lands
            # when the guest gets to it, which a loaded host stretches past any
            # sleep; the fixture reads the resulting active VT afterwards.
            switch_display_vt(guest, HOST_DESKTOP_SWITCH_KEY,
                              deadline_seconds=max(deadline.remaining, 1.0))

    def resume_conversations(parameters, *, deadline):
        backend.resume_conversations(parameters.claude_identity, parameters.codex_identity,
                                     deadline=deadline)

    def finish_desktop_and_shutdown(parameters, *, deadline):
        del parameters
        backend.finish_desktop_and_shutdown(deadline=deadline)

    return {
        FullShutdownExperiment.SWITCH_TO_HOST: ExperimentBinding(SwitchToHost, switch_to_host),
        FullShutdownExperiment.FINISH_DESKTOP_AND_SHUTDOWN: ExperimentBinding(
            FinishDesktopAndShutdown, finish_desktop_and_shutdown),
        FullShutdownExperiment.RESUME_CONVERSATIONS: ExperimentBinding(ResumeConversations,
                                                                       resume_conversations),
    }
