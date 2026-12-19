from .operation_executor import ScenarioContext
from .focused_desktop_fixtures import (
    FocusedDesktopExperiment, DisplayManagerReturn, DisplayManagerLogout,
)


def display_manager_account_phase(context: ScenarioContext):
    fixtures, experiments, deadline = context.fixtures, context.experiments, context.deadline
    fixtures.display_manager_account_launch(deadline=deadline(600))
    fixtures.account_broker_integrity(deadline=deadline(90))
    fixtures.account_kept_restart(locked=False, deadline=deadline(180))
    experiments.run(FocusedDesktopExperiment.DISPLAY_MANAGER_RETURN, DisplayManagerReturn(), deadline=deadline(180))
    experiments.run(FocusedDesktopExperiment.DISPLAY_MANAGER_LOGOUT, DisplayManagerLogout(), deadline=deadline(180))
