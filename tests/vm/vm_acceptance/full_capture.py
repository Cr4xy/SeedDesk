from .operation_executor import ScenarioContext
from .full_terminal import _launch_and_type
from .full_protocols_fixtures import ProtocolExperiment, STEP

def full_capture_phase(context: ScenarioContext, dark) -> None:
    # This guest owns its original terminal; no prior protocol leaf supplies focus.
    _launch_and_type(context, dark)
    context.experiments.run(ProtocolExperiment.CAPTURE_PORTALS, STEP, deadline=context.deadline(120))
