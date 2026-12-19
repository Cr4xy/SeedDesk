"""
Physical input steps for focused Mutator cases; Mutator publishes no semantic control IDs, so steps
drive real input and await journal strings.
Separated from the fixture backend specifically because they send input.
"""
from __future__ import annotations

from dataclasses import dataclass

from .application_focus import await_keyboard_on_arrival
from .application_operations import ApplicationObserver
from .causal_wait import await_condition
from .configuration import (
    CLAUDE_CHAT_MODEL,
    CODEX_CHAT_MODEL,
    HOST_DESKTOP_SWITCH_KEY,
    HOST_DESKTOP_TTY,
)
from .focused_mutator_fixtures import (
    FirstCodexTurn,
    FocusedMutatorExperiment,
    NoParameters,
    OpenWindow,
    ProviderActivity,
    StartChat,
    WithJournal,
)
from .interactive_exchange import verify_interactive_exchange_primitives
from .keyboard import switch_display_vt
from .mutator_chat import (
    start_chat_with_model,
    verify_the_worktree_path_opens_seeddesk_file_explorer,
)
from .mutator_process import capture_mutator_guardian
from .mutator_ui import (
    open_the_mutator_window,
    verify_provider_activity_is_interleaved_and_scrollable,
    verify_the_first_codex_turn_streams_and_completes,
    verify_the_fault_bundle_opens_its_mutator,
)
from .operation import operation_scope
from .optional_providers import verify_optional_provider_setup
from .visual_constants import FAULT_VT_RETURN_TIMEOUT


@dataclass(frozen=True)
class ExperimentBinding:
    parameter_type: type
    handler: object
    settlement: object = None


def bind_focused_mutator_experiments(guest, backend):
    def interactive_exchange(parameters, *, deadline):
        with operation_scope(deadline, guest=guest):
            verify_interactive_exchange_primitives(guest, bridge=backend._bridge)

    def open_window(parameters, *, deadline):
        with operation_scope(deadline, guest=guest):
            observer = ApplicationObserver(guest)
            baseline = observer.read(deadline)
            excluded = frozenset(launch["serial"] for launch in baseline["launches"])
            journal, guardian_pid, frontend = open_the_mutator_window(guest)

            def newly_mapped():
                candidates = observer.candidates(observer.read(deadline), "mutator", excluding=excluded)
                return candidates[0] if candidates else None

            opened = await_keyboard_on_arrival(guest, await_condition(
                newly_mapped,
                lambda value: value is not None and value.process is not None
                and value.client_process is not None,
                boundary="the new Mutator launch's exact frontend",
                seconds=deadline.remaining,
            ), deadline=deadline)
            backend.retain_processes((opened.process, opened.client_process))
            guardian = capture_mutator_guardian(guest, opened, observer=observer, deadline=deadline)
            backend.retain_processes((guardian,))
            if guardian.pid != int(guardian_pid) or opened.client_process.pid != int(frontend):
                raise RuntimeError("the focused Mutator lineage does not match its opening journal")
            return journal, int(frontend)

    def optional_provider_setup(parameters, *, deadline):
        with operation_scope(deadline, guest=guest):
            return verify_optional_provider_setup(guest, installations=backend.providers)

    def start_chat(parameters, *, deadline):
        with operation_scope(deadline, guest=guest):
            model = {"codex": CODEX_CHAT_MODEL, "claude": CLAUDE_CHAT_MODEL}[parameters.backend]
            return start_chat_with_model(guest, parameters.journal, model, parameters.chat_id,
                                         prove_deferred=parameters.prove_deferred)

    def first_codex_turn(parameters, *, deadline):
        with operation_scope(deadline, guest=guest):
            # What the send and the turn leave in the chat's store is the
            # hosted headless test's; this keeps the frames a screen shows.
            journal, _frame = verify_the_first_codex_turn_streams_and_completes(
                guest, parameters.journal, parameters.chat_id, parameters.text, parameters.opened,
                prove_records=False, prove_frames=parameters.frames, prove_stream=parameters.frames,
            )
            return journal

    def open_worktree_explorer(parameters, *, deadline):
        with operation_scope(deadline, guest=guest):
            return verify_the_worktree_path_opens_seeddesk_file_explorer(
                guest, parameters.journal, retain_processes=backend.retain_processes)

    def provider_activity(parameters, *, deadline):
        with operation_scope(deadline, guest=guest):
            return verify_provider_activity_is_interleaved_and_scrollable(
                guest, parameters.journal,
                stress_transcript=parameters.stress_transcript,
            )

    def return_to_launch_vt(parameters, *, deadline):
        # The fault scenario below has to begin from the launch VT, exactly as
        # it does in the full layer. Send the switch and poll the active VT to a
        # deadline rather than sleeping past it.
        with operation_scope(deadline, guest=guest) as bound:
            switch_display_vt(guest, HOST_DESKTOP_SWITCH_KEY)
            await_condition(
                lambda: guest.ssh(
                    f'test "$(cat /sys/class/tty/tty0/active)" = {HOST_DESKTOP_TTY}',
                    check=False,
                ).returncode,
                lambda returncode: returncode == 0,
                boundary="the focused Mutator layer could not return to the launch VT",
                seconds=min(FAULT_VT_RETURN_TIMEOUT, bound.remaining),
                interval=0.1,
            )

    def open_fault_bundle_mutator(parameters, *, deadline):
        with operation_scope(deadline, guest=guest):
            backend.begin_replacement(project_root="/home/seedtest/SeedDesk-reconnect")
            verify_the_fault_bundle_opens_its_mutator(guest)
            backend.adopt_session(deadline=deadline)

    return {
        FocusedMutatorExperiment.INTERACTIVE_EXCHANGE: ExperimentBinding(NoParameters, interactive_exchange),
        FocusedMutatorExperiment.OPEN_WINDOW: ExperimentBinding(OpenWindow, open_window),
        FocusedMutatorExperiment.OPTIONAL_PROVIDER_SETUP: ExperimentBinding(NoParameters, optional_provider_setup),
        FocusedMutatorExperiment.START_CHAT: ExperimentBinding(StartChat, start_chat),
        FocusedMutatorExperiment.FIRST_CODEX_TURN: ExperimentBinding(FirstCodexTurn, first_codex_turn),
        FocusedMutatorExperiment.OPEN_WORKTREE_EXPLORER: ExperimentBinding(WithJournal, open_worktree_explorer),
        FocusedMutatorExperiment.PROVIDER_ACTIVITY: ExperimentBinding(ProviderActivity, provider_activity),
        FocusedMutatorExperiment.RETURN_TO_LAUNCH_VT: ExperimentBinding(NoParameters, return_to_launch_vt),
        FocusedMutatorExperiment.OPEN_FAULT_BUNDLE_MUTATOR: ExperimentBinding(NoParameters, open_fault_bundle_mutator),
    }
