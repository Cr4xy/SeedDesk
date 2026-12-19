"""Focused VKMS acceptance: fixture owns session, CRTC CRC stream, and device proofs while
experiments drive raw pointer/snipping input; deadlines are generous bounds meant only to trip on a
hard stall.
"""

from __future__ import annotations

from .focused_vkms_fixtures import CaptureScreen, NudgePointer, RenderingExperiment
from .operation_executor import ScenarioContext


def vkms_acceptance_phase(context: ScenarioContext) -> None:
    fixtures, experiments, deadline = context.fixtures, context.experiments, context.deadline
    # The bound output/CRTC, session launch, and
    # the privileged-startup and render-device journal proofs all complete here.
    session = fixtures.prepare(deadline=deadline(180))
    # Require a distinct checksum read after the fence on a driver with no
    # render node. Exact input-to-DRM-frame-to-CRC correlation remains unproved.
    experiments.run(RenderingExperiment.NUDGE_POINTER, NudgePointer(session),
                    deadline=deadline(60))
    # The path that reads one whole display back through the scanout renderer;
    # the cross-display rectangle needs two outputs and stays in the full test.
    experiments.run(RenderingExperiment.CAPTURE_SCREEN, CaptureScreen(session),
                    deadline=deadline(60))
