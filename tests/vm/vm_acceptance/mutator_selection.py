"""Opt-in conversation-selection measurement under background CPU contention using
`context.deadline(...)` (only hard stalls trip); asserts functional structure (drag, highlight,
frame accounting, permanent interaction records) with no latency/FPS timing pass/fail threshold.
"""
from __future__ import annotations

from .mutator_selection_fixtures import (
    CopySelection, LaunchSession, MutatorSelectionExperiment, PrepareChat, SelectionSweep,
)
from .operation_executor import ScenarioContext


#: Three synthetic conversations dragged over under the same contention: many
#: short messages, many more short messages, and one very long single message.
SELECTION_FIXTURES = ((8, 32), (512, 32), (1, 20000))


def _selection_require(condition, missing, repair, verify):
    if not condition:
        raise RuntimeError(f"{missing}. Repair: {repair}. Verify: {verify}")


def mutator_selection_phase(context: ScenarioContext) -> None:
    fixtures, experiments = context.fixtures, context.experiments
    session = experiments.run(MutatorSelectionExperiment.LAUNCH_SESSION, LaunchSession(),
                              deadline=context.deadline(300))
    for chat_id, (messages, lines) in enumerate(SELECTION_FIXTURES, start=1):
        chat = experiments.run(
            MutatorSelectionExperiment.PREPARE_CHAT,
            PrepareChat(session, chat_id, messages, lines), deadline=context.deadline(300))
        fixtures.verify_transcript(chat, deadline=context.deadline(60))
        target = fixtures.locate_selection(chat, deadline=context.deadline(90))
        result = experiments.run(MutatorSelectionExperiment.SELECTION_SWEEP,
                                 SelectionSweep(target), deadline=context.deadline(300))
        _selection_require(result.present_frames > 0,
                           "the selection sweep delivered no Mutator frame",
                           "inspect pointer handling and frame callbacks",
                           "inspect the retained performance report")
        _selection_require(result.highlight_pixels_added > 400,
                           "the measured sweep drew no selection highlight over the transcript",
                           "keep the measured sweep inside the visible plain-text bubble",
                           "inspect the retained performance report")
        experiments.run(MutatorSelectionExperiment.COPY_SELECTION, CopySelection(chat),
                        deadline=context.deadline(90))
