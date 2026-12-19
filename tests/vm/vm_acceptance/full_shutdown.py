"""`full_restart_resume_phase` ends the conversation session chain, whereas
`full_fault_lifecycle_phase` and `full_shutdown_phase` each run in a separate guest after
`session-ready`. All waits derive from `context.deadline` to catch only hard stalls.
"""
from __future__ import annotations

from .operation_executor import ScenarioContext
from .full_shutdown_fixtures import (
    FinishDesktopAndShutdown, FullShutdownExperiment, ResumeConversations, SwitchToHost,
)


def full_restart_resume_phase(context, claude_identity, codex_identity, stream_log,
                              terminal_continuity, conversation_evidence):
    fixtures, experiments, deadline = context.fixtures, context.experiments, context.deadline

    terminal = context.continuity.window(terminal_continuity, deadline=deadline(30))
    fixtures.bind_terminal(terminal, deadline=deadline(30))
    # Capture the live guardian/frontend/chat-host/agent tree and the retained
    # births before anything replaces the running compositor.
    fixtures.capture_live_tree(claude_identity, codex_identity, stream_log,
                               conversation_evidence=conversation_evidence, deadline=deadline(120))

    experiments.run(FullShutdownExperiment.SWITCH_TO_HOST, SwitchToHost(), deadline=deadline(45))
    fixtures.await_host_session(deadline=deadline(45))
    fixtures.restart_and_verify_replacement(deadline=deadline(120))
    context.continuity.finish(terminal_continuity, deadline=deadline(30))
    fixtures.bind_replacement_session(deadline=deadline(30))

    # A real previous-power-cycle resume: the fresh process tree discovers the
    # disk records and resumes the exact provider sessions. Opening that tree
    # and prompting each chat is real input, so it is a declared experiment.
    experiments.run(FullShutdownExperiment.RESUME_CONVERSATIONS,
                    ResumeConversations(claude_identity, codex_identity),
                    deadline=deadline(180))


def full_fault_lifecycle_phase(context):
    fixtures, experiments, deadline = context.fixtures, context.experiments, context.deadline

    # A target-VT number is not ownership: launch refuses unmanaged, foreign and
    # graphical VT9 collisions without terminating any of them.
    fixtures.run_vt9_collision_checks(deadline=deadline(240))

    # Injected DRM/VT faults the stable broker must recover from. Each recovery
    # observation follows the host switch chord that provokes it.
    experiments.run(FullShutdownExperiment.SWITCH_TO_HOST, SwitchToHost(), deadline=deadline(45))
    fixtures.await_host_session(deadline=deadline(45))
    fixtures.launch_permission_fault(deadline=deadline(60))
    experiments.run(FullShutdownExperiment.SWITCH_TO_HOST, SwitchToHost(), deadline=deadline(45))
    fixtures.verify_permission_fault_recovery(deadline=deadline(90))
    fixtures.launch_noop_switch_fault(deadline=deadline(60))
    experiments.run(FullShutdownExperiment.SWITCH_TO_HOST, SwitchToHost(), deadline=deadline(45))
    fixtures.verify_noop_switch_recovery(deadline=deadline(90))

    # Routine operations never consult a checkout build or the user toolchain.
    fixtures.run_operational_command_checks(deadline=deadline(120))


def full_shutdown_phase(context):
    fixtures, experiments, deadline = context.fixtures, context.experiments, context.deadline

    # Every verifier of the walk launches a session of its own from the host
    # VT, so the one session-ready left on VT9 is stopped first.
    fixtures.stop_installed_session(deadline=deadline(120))

    experiments.run(FullShutdownExperiment.FINISH_DESKTOP_AND_SHUTDOWN, FinishDesktopAndShutdown(),
                    deadline=deadline(300))
