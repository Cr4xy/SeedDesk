"""Drives real input (inert hit then actionable relative-pointer button) under experiment grants
until journal facts appear; sidebar pixel geometry and journal regexes must stay in this owner and
the host-process module, never the ordinary scenario.
"""
from dataclasses import dataclass

from .configuration import CLAUDE_CHAT_MODEL
from .consent import verify_raw_diagnostic_consent
from .mutator_chat import (
    await_mutator_diagnostic,
    send_first_chat_message,
    start_chat_with_model,
    verify_widget_picker_scanout,
)
from .mutator_process import (
    MUTATOR_CHAT_ROWS,
)
from .mutator_ui import verify_the_first_codex_turn_streams_and_completes
from .operation import operation_scope
from .mutator_pointer import click_mutator_position
from .mutator_conversations_fixtures import (
    MutatorConversationsExperiment,
    ChatSelect,
    FirstCodexTurn,
    NoParams,
    RawConsent,
    SendFirst,
)


@dataclass(frozen=True)
class ExperimentBinding:
    parameter_type: type
    handler: object
    settlement: object = None


def bind_mutator_conversations_experiments(guest, backend):
    def first_codex_turn(parameters, *, deadline):
        with operation_scope(deadline, guest=guest):
            journal, answer = verify_the_first_codex_turn_streams_and_completes(
                guest, backend.current_journal(), parameters.chat_id, parameters.text,
                parameters.opened, prove_records=False, prove_frames=False, prove_stream=False,
            )
            backend.set_journal(journal)
            return answer

    def widget_pointer(parameters, *, deadline):
        with operation_scope(deadline, guest=guest):
            backend.set_journal(
                verify_widget_picker_scanout(
                    guest, backend.current_journal()
                )
            )

    def start_claude_chat(parameters, *, deadline):
        with operation_scope(deadline, guest=guest):
            backend.set_journal(
                start_chat_with_model(guest, backend.current_journal(), CLAUDE_CHAT_MODEL, 2)
            )

    def send_first_message(parameters, *, deadline):
        with operation_scope(deadline, guest=guest):
            backend.set_journal(
                send_first_chat_message(
                    guest, backend.current_journal(), parameters.chat_id, parameters.text
                )
            )

    def select_chat(parameters, *, deadline):
        selection = f"mutator_chat_selected chat={parameters.identity} backend={parameters.backend}"
        with operation_scope(deadline, guest=guest) as bound:
            journal = backend.current_journal()
            prior = journal.count(selection)
            journal = click_mutator_position(
                guest, (110, MUTATOR_CHAT_ROWS[parameters.row_index]), parameters.expected_target
            )
            backend.set_journal(
                await_mutator_diagnostic(
                    guest, journal,
                    lambda log: log.count(selection) > prior,
                    f"selecting the chat row did not switch to chat {parameters.identity}",
                    "inspect sidebar row hit testing and active-chat selection",
                    timeout_seconds=bound.remaining,
                )
            )

    def raw_consent(parameters, *, deadline):
        with operation_scope(deadline, guest=guest):
            provider = backend.retained_provider("codex", parameters.payload_pid, deadline=deadline)
            backend.set_journal(
                verify_raw_diagnostic_consent(
                    guest, backend.current_journal(), parameters.payload_pid,
                    parameters.crash_incident_id, deadline=deadline,
                    expected_birth=provider.start_ticks,
                )
            )

    return {
        MutatorConversationsExperiment.FIRST_CODEX_TURN: ExperimentBinding(FirstCodexTurn, first_codex_turn),
        MutatorConversationsExperiment.VERIFY_WIDGET_PICKER_SCANOUT: ExperimentBinding(NoParams, widget_pointer),
        MutatorConversationsExperiment.START_CLAUDE_CHAT: ExperimentBinding(NoParams, start_claude_chat),
        MutatorConversationsExperiment.SEND_FIRST_MESSAGE: ExperimentBinding(SendFirst, send_first_message),
        MutatorConversationsExperiment.SELECT_CHAT: ExperimentBinding(ChatSelect, select_chat),
        MutatorConversationsExperiment.VERIFY_RAW_CONSENT: ExperimentBinding(RawConsent, raw_consent),
    }
