from .operation_executor import ScenarioContext
from .full_terminal import _launch_and_type
from .full_protocols_fixtures import ProtocolExperiment, STEP

def full_x11_phase(context: ScenarioContext, dark) -> None:
    # This guest owns its original terminal; no prior protocol leaf supplies focus.
    _launch_and_type(context, dark)
    context.experiments.run(ProtocolExperiment.X11_APPLICATION, STEP, deadline=context.deadline(90))
    context.experiments.run(ProtocolExperiment.MANAGED_X_SERVER, STEP, deadline=context.deadline(60))
    context.experiments.run(ProtocolExperiment.X_SERVER_SANDBOX, STEP, deadline=context.deadline(60))
    context.experiments.run(ProtocolExperiment.CLIPBOARD_CROSSES_DISPLAY_SERVERS, STEP, deadline=context.deadline(90))
    context.experiments.run(ProtocolExperiment.X11_DRAG_AND_DROP, STEP, deadline=context.deadline(90))
    context.experiments.run(ProtocolExperiment.GTK_COLOR_CHOOSER, STEP, deadline=context.deadline(180))
