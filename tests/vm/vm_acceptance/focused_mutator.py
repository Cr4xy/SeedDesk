"""
VM-only Mutator launcher, lifecycle, and stress scenarios; Mutator publishes no semantic control
IDs, so input runs via declared experiments.
Guardian, hosted conversation, pixel presentation, provider setup, and compositor client checks live
in unit/headless suites (see docs/agents/reference/TESTING.md).
"""
from __future__ import annotations

from .focused_mutator_fixtures import (
    FIRST_CHAT_ID,
    SMOKE_MESSAGE,
    FirstCodexTurn,
    FocusedMutatorExperiment,
    NoParameters,
    OpenWindow,
    ProviderActivity,
    StartChat,
    WithJournal,
)
from .operation_executor import ScenarioContext


def mutator_interactive_exchange_phase(context: ScenarioContext) -> None:
    """Exercise real launches, Unicode input and the VM-lab sampler in its own session."""
    context.fixtures.launch_session(project_root=None, deadline=context.deadline(180))
    context.experiments.run(
        FocusedMutatorExperiment.INTERACTIVE_EXCHANGE,
        NoParameters(),
        deadline=context.deadline(180),
    )


def mutator_transcript_stress_phase(context: ScenarioContext) -> None:
    """Measure the expanded transcript under CPU saturation, only on request."""
    _mutator_conversation(context, stress_transcript=True)


def _mutator_conversation(context: ScenarioContext, *, stress_transcript: bool) -> None:
    fixtures, experiments = context.fixtures, context.experiments
    # This case must boot with zero providers installed, so clear guest doubles before launch;
    # OPTIONAL_PROVIDER_SETUP restores them during first-time setup (shared with the stress
    # variant).
    fixtures.remove_providers(deadline=context.deadline(60))
    fixtures.launch_session(project_root=None, deadline=context.deadline(180))
    bar_before = fixtures.settle_bar(deadline=context.deadline(60))
    journal, _mutator_frontend = experiments.run(
        FocusedMutatorExperiment.OPEN_WINDOW,
        OpenWindow(),
        deadline=context.deadline(90),
    )
    opened = fixtures.settle_changed(bar_before, "mutator-opened", deadline=context.deadline(60))
    journal = experiments.run(
        FocusedMutatorExperiment.OPTIONAL_PROVIDER_SETUP,
        NoParameters(),
        deadline=context.deadline(90),
    )
    journal = experiments.run(
        FocusedMutatorExperiment.START_CHAT,
        StartChat(journal=journal, backend="codex", chat_id=FIRST_CHAT_ID,
                  prove_deferred=stress_transcript),
        deadline=context.deadline(90),
    )
    # What the new chat and its streamed answer look like is the Mutator's
    # headless tests'; the opt-in stress run still draws what it measures.
    initial = opened
    if stress_transcript:
        initial = fixtures.settle_changed(opened, "mutator-initial", deadline=context.deadline(60))
    journal = experiments.run(
        FocusedMutatorExperiment.FIRST_CODEX_TURN,
        FirstCodexTurn(journal=journal, chat_id=FIRST_CHAT_ID, text=SMOKE_MESSAGE, opened=initial,
                       frames=stress_transcript),
        deadline=context.deadline(150),
    )
    fixtures.verify_process_roles(deadline=context.deadline(120))
    journal = experiments.run(
        FocusedMutatorExperiment.OPEN_WORKTREE_EXPLORER,
        WithJournal(journal=journal),
        deadline=context.deadline(90),
    )
    # Durable records and UI presentation of provider-activity turns are covered by headless tests;
    # only the opt-in stress run expands it here to measure the transcript under CPU saturation.
    if stress_transcript:
        experiments.run(
            FocusedMutatorExperiment.PROVIDER_ACTIVITY,
            ProviderActivity(journal=journal, stress_transcript=stress_transcript),
            deadline=context.deadline(240),
        )


def mutator_lifecycle_phase(context: ScenarioContext) -> None:
    # Retained VM smoke (installed launch, kernel process-role attribution, File Explorer);
    # _mutator_conversation runs only to spawn the live provider tree that replacement must retire.
    _mutator_conversation(context, stress_transcript=False)
    fixtures, experiments = context.fixtures, context.experiments
    # Capture first_session before the fault bundle launch cleans VT9 so retirement is measured
    # rather than assumed.
    # The repository-scoped merge manager is intentionally persistent (not window-owned) and
    # excluded here as everywhere.
    first_session = fixtures.first_session(deadline=context.deadline(30))
    # That scenario has to begin from the launch VT, exactly as in the full layer.
    experiments.run(
        FocusedMutatorExperiment.RETURN_TO_LAUNCH_VT,
        NoParameters(),
        deadline=context.deadline(90),
    )
    experiments.run(
        FocusedMutatorExperiment.OPEN_FAULT_BUNDLE_MUTATOR,
        NoParameters(),
        deadline=context.deadline(180),
    )
    fixtures.await_first_session_retired(first_session, deadline=context.deadline(60))
    running = fixtures.recovered_session(deadline=context.deadline(30))
    fixtures.stop_session(deadline=context.deadline(90))
    fixtures.await_session_retired(running, deadline=context.deadline(90))
