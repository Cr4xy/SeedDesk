from .operation_executor import ScenarioContext
from .focused_desktop_fixtures import FocusedDesktopExperiment, OpenTerminalFromMenu

def desktop_terminal_ready_phase(context: ScenarioContext):
    fixtures, deadline = context.fixtures, context.deadline
    terminal = context.experiments.run(
        FocusedDesktopExperiment.OPEN_TERMINAL_FROM_MENU,
        OpenTerminalFromMenu(), deadline=deadline(120))
    uid = fixtures.desktop_uid(deadline=deadline(30))
    bus = fixtures.terminal_bus_address(deadline=deadline(30))
    continuity = context.continuity.retain(
        "desktop_terminal_continuity", terminal, deadline=deadline(30))
    return uid, bus, continuity
