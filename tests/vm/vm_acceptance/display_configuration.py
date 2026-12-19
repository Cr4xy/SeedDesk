"""VM display configuration suite using declared experiments for the valueless settings wizard;
covers KMS modesets, rotated scanout, mirror/capture pixels, libinput touchscreen binding,
store-restored mirror, and driver rollback (logic/recovery run in headless
`display_configuration.rs` and `display_recovery.rs`).
"""
from __future__ import annotations

from .display_configuration_fixtures import (
    ConfirmPending, DisplayConfigurationExperiment as Experiment, DisplayConfirm, DisplayFault,
    DisplayStep, MirrorFrame, MirrorInteraction, ModesetRollback, OpenApply, PortraitTouch,
    SourceCapture, ColorApply, ColorEdit, ColorFrame, ColorVt,
)
from .operation_executor import ScenarioContext

_MIRROR_STEPS = (
    (DisplayStep.SELECTED_DISPLAY, True),
    (DisplayStep.RESOLUTION, False),
    (DisplayStep.REFRESH_RATE, False),
    (DisplayStep.RENDER_SCALE, True),
    (DisplayStep.RENDER_SCALE, True),
    (DisplayStep.RENDER_SCALE, True),
    (DisplayStep.RENDER_SCALE, True),
    (DisplayStep.RENDER_SCALE, True),
    (DisplayStep.EXTEND_OR_MIRROR, True),
)


def _configuration_require(condition, missing, repair, verify):
    if not condition:
        raise RuntimeError(f"{missing}. Repair: {repair}. Verify: {verify}")


def display_configuration_phase(context: ScenarioContext) -> None:
    fixtures, experiments, deadline = context.fixtures, context.experiments, context.deadline

    prepared = fixtures.prepare(deadline=deadline(90))
    original = prepared.layout
    identities = prepared.identities
    _configuration_require(bool(identities.windows), "no application mapped for display continuity",
             "launch SeedTerm before changing displays", "seeddeskctl observe-desktop")

    experiments.run(Experiment.OPEN_APPLY, OpenApply(((DisplayStep.ORIENTATION, True),)),
                    deadline=deadline(90))
    experiments.run(Experiment.CONFIRM, ConfirmPending(DisplayConfirm.KEEP), deadline=deadline(30))
    turned = fixtures.outputs(deadline=deadline(30)).outputs[0]
    fixtures.portrait_scanout(deadline=deadline(30))
    experiments.run(Experiment.PORTRAIT_TOUCH, PortraitTouch(), deadline=deadline(30))
    experiments.run(Experiment.SOURCE_CAPTURE, SourceCapture(turned.guest_width, turned.guest_height),
                    deadline=deadline(30))
    fixtures.identities_unchanged(identities, deadline=deadline(30))

    experiments.run(Experiment.OPEN_APPLY, OpenApply(((DisplayStep.ORIENTATION, False),)),
                    deadline=deadline(90))
    experiments.run(Experiment.CONFIRM, ConfirmPending(DisplayConfirm.KEEP), deadline=deadline(30))
    landscape = original.outputs[0]

    # A projector with different mode and scale receives the complete source
    # view, proportionately fitted, rather than another workspace.
    experiments.run(Experiment.OPEN_APPLY, OpenApply(_MIRROR_STEPS), deadline=deadline(90))
    experiments.run(Experiment.CONFIRM, ConfirmPending(DisplayConfirm.KEEP), deadline=deadline(30))
    mirrored = fixtures.outputs(deadline=deadline(30))
    accepted_mirror = fixtures.stored(deadline=deadline(30))
    fixtures.mirrored_scanout(MirrorFrame.WINDOWS, deadline=deadline(30))
    experiments.run(Experiment.SOURCE_CAPTURE, SourceCapture(landscape.guest_width, landscape.guest_height),
                    deadline=deadline(30))
    fixtures.identities_unchanged(identities, deadline=deadline(30))
    experiments.run(Experiment.MIRROR_INTERACTION, MirrorInteraction(), deadline=deadline(30))

    fixtures.restart_session(deadline=deadline(60))
    fixtures.await_layout(mirrored, deadline=deadline(30))
    fixtures.mirrored_scanout(MirrorFrame.RESTART, deadline=deadline(30))

    # Restart under `MODESET_AFTER_FIRST` fault to fail the second modeset after the first applies,
    # exercising real DRM rollback without Keep or timeout.
    fixtures.restart_session(fault=DisplayFault.MODESET_AFTER_FIRST, deadline=deadline(60))
    experiments.run(Experiment.MODESET_ROLLBACK, ModesetRollback(accepted_mirror),
                    deadline=deadline(90))

    # Approved SDR-only additions reuse the two existing virtual connectors.
    # The fixture seeds complete accepted preferences/assets while stopped;
    # all subsequent changes go through the real Color Apply/Keep/Revert UI.
    fixtures.prepare_color(deadline=deadline(90))
    experiments.run(Experiment.COLOR_FRAME, ColorFrame(), deadline=deadline(90))
    experiments.run(Experiment.COLOR_APPLY, ColorApply(ColorEdit.REMOVE_MIRROR_PROFILE),
                    deadline=deadline(90))
    experiments.run(Experiment.CONFIRM, ConfirmPending(DisplayConfirm.REVERT), deadline=deadline(30))
    experiments.run(Experiment.COLOR_FRAME, ColorFrame(), deadline=deadline(90))
    experiments.run(Experiment.COLOR_APPLY, ColorApply(ColorEdit.REMOVE_MIRROR_PROFILE),
                    deadline=deadline(90))
    experiments.run(Experiment.CONFIRM, ConfirmPending(DisplayConfirm.KEEP), deadline=deadline(30))
    experiments.run(Experiment.COLOR_FRAME, ColorFrame(mirror_profile=False), deadline=deadline(90))
    experiments.run(Experiment.COLOR_APPLY, ColorApply(ColorEdit.NIGHT_LIGHT_OFF),
                    deadline=deadline(90))
    experiments.run(Experiment.CONFIRM, ConfirmPending(DisplayConfirm.KEEP), deadline=deadline(30))
    experiments.run(Experiment.COLOR_FRAME, ColorFrame(night_light=False, mirror_profile=False),
                    deadline=deadline(90))
    experiments.run(Experiment.COLOR_VT, ColorVt(), deadline=deadline(90))
    experiments.run(Experiment.COLOR_FRAME, ColorFrame(night_light=False, mirror_profile=False),
                    deadline=deadline(90))
