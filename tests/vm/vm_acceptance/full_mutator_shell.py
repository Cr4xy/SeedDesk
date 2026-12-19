"""
Orchestrates full-mode Mutator shell/crash/merge-manager checks using context.deadline; key/pointer
gestures live in mutator_shell_experiments and guest reads in mutator_shell_fixture_backend.
Manager row/Back and window/usage/picker rendering stay in native tests (manager::tests::daemon,
frontend::tests::hosted_sessions, frontend::tests::presentation).
"""
from __future__ import annotations

from .operation_executor import ScenarioContext
from .mutator_shell_fixtures import (
    DismissCrashNotification,
    ExerciseWindowControls,
    MutatorShellExperiment,
    OpenWindow,
    StartCodexChat,
    SurviveACrash,
)


def full_mutator_shell_phase(
    context: ScenarioContext, frame, outputs, pointer_bounds, terminal_mapped
):
    experiments, fixtures, deadline = context.experiments, context.fixtures, context.deadline

    launch = experiments.run(
        MutatorShellExperiment.OPEN_WINDOW, OpenWindow(), deadline=deadline(120)
    )
    # The empty window, settled once its usage meter is drawn: the frame every
    # later view is compared against.
    empty = fixtures.assert_usage_reading_published(launch, deadline=deadline(120))

    # Terminal focus-steal/refocus, window controls, Alt+F4, and pinned app relaunch are covered by
    # headless tests (windows.rs, clients.rs, pinned.rs).
    # Only a real client's contributed bar-menu entries are exercised here.
    experiments.run(
        MutatorShellExperiment.EXERCISE_WINDOW_CONTROLS,
        ExerciseWindowControls(launch),
        deadline=deadline(360),
    )

    # Crash isolation: kill a disposable second Mutator without downing the desktop, verify the
    # survivor and auto-investigation, then dismiss and retire its chat records without
    # materializing them.
    survival = experiments.run(
        MutatorShellExperiment.SURVIVE_A_CRASH, SurviveACrash(launch), deadline=deadline(150)
    )
    investigation = fixtures.assert_crash_investigation(deadline=deadline(90))
    experiments.run(
        MutatorShellExperiment.DISMISS_CRASH_NOTIFICATION,
        DismissCrashNotification(survival),
        deadline=deadline(120),
    )
    fixtures.retire_crash_investigation(investigation, deadline=deadline(60))

    # The installed runtime's own merge manager, which the Mutator started.
    fixtures.assert_merge_manager_online(deadline=deadline(60))

    # Select the first chat's Codex backend and publish the graph fixtures the
    # conversation and continuity cases consume.
    initial = experiments.run(
        MutatorShellExperiment.START_CODEX_CHAT, StartCodexChat(empty), deadline=deadline(90)
    )
    return fixtures.publish(investigation, empty, launch, initial, deadline=deadline(30))
