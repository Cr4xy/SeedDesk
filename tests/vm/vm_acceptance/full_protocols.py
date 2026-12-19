from .full_protocols_fixtures import ProtocolExperiment, STEP
from .operation_executor import ScenarioContext
from .full_terminal import _launch_and_type

def full_protocol_phase(context: ScenarioContext, dark) -> None:
    experiments, deadline = context.experiments, context.deadline

    def experiment(identity, seconds):
        return experiments.run(identity, STEP, deadline=deadline(seconds))

    experiment(ProtocolExperiment.TOUCH_INPUT, 60)
    experiment(ProtocolExperiment.HOLD_POINTER, 60)
    _launch_and_type(context, dark)
    context.fixtures.fixed_network_component(deadline=deadline(45))
    experiment(ProtocolExperiment.NETWORK_ATTRIBUTION, 90)
    experiment(ProtocolExperiment.LAUNCH_PROCESS_NAMES, 90)
    experiment(ProtocolExperiment.WINDOW_RECTANGLE, 60)
    experiment(ProtocolExperiment.FOCUSED_BORDER, 60)
    experiment(ProtocolExperiment.TWO_SCREENS, 90)
    experiment(ProtocolExperiment.VIRTUAL_DESKTOP_SCANOUT, 240)
    experiment(ProtocolExperiment.CONTEXT_MENU, 60)
