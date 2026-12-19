"""console-refusal must precede any desktop launch; shell-input is split from session-ready so later
full-mode cases do not wait out shell checks (menu logic runs headless, drawn panel in desktop
mode). Raw Guest helpers live in full_shell_input_source (reused by shutdown fixtures) because
scenario bodies may not import Guest.
"""
from __future__ import annotations

from .full_shell_input_fixtures import (
    DisplaySessionStart, DragSelection, ParkPointer, ShellInputExperiment, SnippingCapture,
)
from .operation_executor import ScenarioContext


def full_console_refusal_phase(context: ScenarioContext):
    """Verify a getty console login is never treated as a graphical session; stops and restarts the
    guest's graphical session, so it must run before anything launches SeedDesk.
    """
    context.fixtures.verify_console_is_not_a_parallel_graphical_session(
        deadline=context.deadline(90))


def full_session_ready_phase(context: ScenarioContext):
    fixtures, experiments, deadline = context.fixtures, context.experiments, context.deadline

    normal = fixtures.launch_normal_desktop(deadline=deadline(90))
    # Before anything asks for an X display, so every X server started later
    # could have reached a machine-supplied one and demonstrably did not.
    fixtures.plant_system_x_server_decoys(deadline=deadline(30))

    # Retain the scanned-out start frame, dark count, and two-output geometry for later cases' input
    # addressing. Pointer origin, Super/Menu open-cross-close behavior, floating Menu mark, and
    # shaken arrow are tested in headless shell.rs.
    start = experiments.run(ShellInputExperiment.SESSION_START, DisplaySessionStart(),
                            deadline=deadline(180))
    # Park the pointer near the origin so later launches place deterministically.
    experiments.run(ShellInputExperiment.PARK_POINTER, ParkPointer(), deadline=deadline(30))

    return (
        start.dark,
        start.frame,
        normal.lifecycle_log,
        normal.applications,
        normal.catalog,
        start.outputs,
        start.pointer_bounds,
    )


def full_shell_and_input_phase(context: ScenarioContext, outputs, pointer_bounds):
    fixtures, experiments, deadline = context.fixtures, context.experiments, context.deadline

    # This existing installed-unit witness needs four vCPUs. Keeping it in
    # shell-input scopes that launch topology to the session-chain job.
    fixtures.verify_privileged_dedicated_cores(deadline=deadline(30))

    # The captures below count only this case's own, so they start after
    # whatever an earlier case already recorded.
    baseline = fixtures.screen_capture_baseline(deadline=deadline(30))
    fixtures.snapshot_grid_has_one_public_pointer_rectangle(deadline=deadline(60))

    # Print freezes both displays; the snipping tool tours, switches through
    # Video and Picture, and exercises single-screen and spanning KMS
    # readback. Exact source selection and held-frame ownership are headless.
    experiments.run(ShellInputExperiment.SNIP_CAPTURE,
                    SnippingCapture(baseline, outputs, pointer_bounds), deadline=deadline(240))
    # An arbitrary dragged rectangle is copied as exactly that rectangle.
    experiments.run(ShellInputExperiment.DRAG_SELECT, DragSelection(baseline),
                    deadline=deadline(120))
    # With no input injected, the bar clock and frame-rate readout repaint by
    # themselves as the broker's per-second tick reaches the generation.
    fixtures.clock_advances_by_itself(deadline=deadline(90))
    # The pointer is parked again, so the cases after this one find it where
    # `session-ready` left it.
    experiments.run(ShellInputExperiment.PARK_POINTER, ParkPointer(), deadline=deadline(30))
