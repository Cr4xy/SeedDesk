"""Declares the conversation-selection stages as gated-transport experiments (not fixtures) because
each sends real input and owns its schedule, delegating session, journal, and measurement state to
the backend.
"""
from __future__ import annotations

from dataclasses import dataclass

from .mutator_selection_fixtures import (
    CopySelection, LaunchSession, MutatorSelectionExperiment, PrepareChat, SelectionSweep,
)


@dataclass(frozen=True)
class ExperimentBinding:
    parameter_type: type
    handler: object
    settlement: object = None


def bind_mutator_selection_experiments(guest, backend):

    def launch_session(parameters, *, deadline):
        return backend.open_session(deadline=deadline)

    def prepare_chat(parameters, *, deadline):
        return backend.prepare_chat(parameters.session, parameters.chat_id,
                                    parameters.messages, parameters.lines, deadline=deadline)

    def selection_sweep(parameters, *, deadline):
        return backend.run_sweep(parameters.target, deadline=deadline)

    def copy_selection(parameters, *, deadline):
        backend.copy_selection(parameters.chat, deadline=deadline)

    return {
        MutatorSelectionExperiment.LAUNCH_SESSION: ExperimentBinding(LaunchSession, launch_session),
        MutatorSelectionExperiment.PREPARE_CHAT: ExperimentBinding(PrepareChat, prepare_chat),
        MutatorSelectionExperiment.SELECTION_SWEEP: ExperimentBinding(SelectionSweep, selection_sweep),
        MutatorSelectionExperiment.COPY_SELECTION: ExperimentBinding(CopySelection, copy_selection),
    }
