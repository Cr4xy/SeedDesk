from .full_protocols_fixtures import ProtocolExperiment, STEP
from .operation_executor import ScenarioContext

def _launch_and_type(context: ScenarioContext, dark):

    experiments, fixtures, deadline = context.experiments, context.fixtures, context.deadline
    terminal_mapped = experiments.run(
        ProtocolExperiment.LAUNCH_TERMINAL, STEP, deadline=deadline(60))
    fixtures.record_canonical_observation(deadline=deadline(30))
    fixtures.tray_bus_reachable(deadline=deadline(45))
    fixtures.terminal_scanout(dark, deadline=deadline(45))
    typed = experiments.run(
        ProtocolExperiment.TYPE_INTO_TERMINAL, STEP, deadline=deadline(45))
    return terminal_mapped, typed

def full_terminal_phase(context: ScenarioContext, dark):

    terminal_mapped, typed = _launch_and_type(context, dark)
    context.experiments.run(
        ProtocolExperiment.SPAWNER_CREDENTIALS, STEP, deadline=context.deadline(120))
    context.experiments.run(
        ProtocolExperiment.SUDO_X11_GUARD, STEP, deadline=context.deadline(90))
    deadline = context.deadline
    original = context.fixtures.original_terminal(deadline=deadline(30))
    retained = context.continuity.retain(
        "full_terminal_continuity", original, deadline=deadline(30))
    return (terminal_mapped, typed, retained)
