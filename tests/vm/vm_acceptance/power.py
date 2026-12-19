"""Proves what requires real KMS/screencast hardware: broker clears KMS scanout on external sleep,
shows the lock curtain on resume, and keeps the approved screencast frozen. Other power cases
(delays, wake, brightness, refused suspend, idle blanking) live in headless
`src/compositor/headless/power.rs`.
"""
from __future__ import annotations

from .operation_executor import ScenarioContext
from .power_fixtures import BeginCapture, LaunchTerminal, PowerExperiment, PowerFrame, ShowSession


def power_phase(context: ScenarioContext) -> None:
    fixtures, experiments, deadline = context.fixtures, context.experiments, context.deadline

    session = fixtures.prepare(deadline=deadline(90))
    experiments.run(PowerExperiment.SHOW_SESSION, ShowSession(session), deadline=deadline(45))
    fixtures.await_inhibit(session, deadline=deadline(45))
    experiments.run(PowerExperiment.LAUNCH_TERMINAL, LaunchTerminal(session), deadline=deadline(60))
    capture = experiments.run(PowerExperiment.BEGIN_CAPTURE, BeginCapture(session), deadline=deadline(120))

    fixtures.begin_external_sleep(session, deadline=deadline(45))
    fixtures.resume_external(session, deadline=deadline(30))
    fixtures.await_frame(session, PowerFrame.LOCK_CURTAIN, deadline=deadline(45))
    # Successful closure and the owned producer's exit fix its final frame
    # count; the resume does not revive its old consent.
    fixtures.capture_frozen(capture, deadline=deadline(30))
