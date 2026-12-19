"""
Approved sudo-flow checks; setup and service observations live in the fixture owner,
adding no interaction contract or shared-image requirements to earlier cases.
"""
from .operation_executor import ScenarioContext


def account_install_phase(context: ScenarioContext):
    context.fixtures.account_install(deadline=context.deadline(1200))
