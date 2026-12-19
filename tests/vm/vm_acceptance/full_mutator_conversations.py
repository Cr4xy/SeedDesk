"""
Full-mode Mutator scanout and controller consent phase; conversation semantics run in the hosted
native window.
Keeps widget-picker scanout feedback, crash evidence across controller/consent boundaries, and two
live provider trees as fixtures for controller restart.
"""
from __future__ import annotations

from .mutator_conversations_fixtures import (
    ChatSelect, CLAUDE_BACKEND, CODEX_BACKEND, FirstCodexTurn,
    MutatorConversationsExperiment as Step, NoParams, RawConsent, SendFirst,
)
from .operation_executor import ScenarioContext


def full_mutator_conversation_phase(
    context: ScenarioContext,
    crash_incident_id,
    mutator_guardian_pid,
    mutator_initial,
    mutator_log,
):
    fixtures, run, deadline = context.fixtures, context.experiments.run, context.deadline
    fixtures.begin(mutator_log, deadline=deadline(30))
    fixtures.retain_live_session(mutator_guardian_pid, deadline=deadline(30))
    # The Codex stream's exact partial/final text, pixels and held completion
    # are qualified native assertions. Keep one installed, completed turn and
    # explicitly retire its hold before borrowing the provider for the picker.
    run(Step.FIRST_CODEX_TURN, FirstCodexTurn(1, "Hi", mutator_initial),
        deadline=deadline(180))
    codex = fixtures.correlate_codex_host(mutator_guardian_pid, deadline=deadline(30))
    run(Step.VERIFY_WIDGET_PICKER_SCANOUT, NoParams(), deadline=deadline(120))

    # Keep both live provider trees for the shutdown case (independence/resume are in
    # hosted_sessions.rs and guardian.rs).
    # Keep Claude's deferred/materialization checks because the Codex picker-absence proof does not
    # establish that provider variant.
    run(Step.START_CLAUDE_CHAT, NoParams(), deadline=deadline(60))
    codex_identity = fixtures.chat_identity(1, deadline=deadline(30))
    claude_identity = fixtures.chat_identity(2, deadline=deadline(30))
    run(Step.SEND_FIRST_MESSAGE, SendFirst(2, "Fresh"), deadline=deadline(60))
    fixtures.await_claude_first_turn(deadline=deadline(30))
    fixtures.agent_payload_pid(CLAUDE_BACKEND, deadline=deadline(30))
    run(Step.SELECT_CHAT, ChatSelect(codex_identity, CODEX_BACKEND, 0, "Some(Chat(0))"),
        deadline=deadline(30))

    fixtures.assert_crash_capsule_masked(codex, crash_incident_id, deadline=deadline(30))
    run(Step.VERIFY_RAW_CONSENT, RawConsent(codex, crash_incident_id),
        deadline=deadline(120))
    evidence = fixtures.conversation_evidence(crash_incident_id, deadline=deadline(30))
    return (claude_identity, codex_identity, fixtures.journal(deadline=deadline(30)), evidence)
