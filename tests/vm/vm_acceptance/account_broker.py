"""
PAM/spawner/systemd account broker VM acceptance.
Policy, launch recipes, and fake-clock supervision have Rust coverage; this covers real login,
namespaces, services, and helpers.
"""
from .operation_executor import ScenarioContext
from .focused_desktop_fixtures import (FocusedDesktopExperiment, AccountLock, AccountLogOut, OpenTerminalFromMenu)


def account_broker_phase(context: ScenarioContext):
    fixtures, experiments, deadline = context.fixtures, context.experiments, context.deadline
    fixtures.account_broker_launch(deadline=deadline(180))
    fixtures.account_broker_integrity(deadline=deadline(90))
    fixtures.account_background_reload(deadline=deadline(90))
    fixtures.account_second_broker_refused(deadline=deadline(30))
    experiments.run(FocusedDesktopExperiment.OPEN_TERMINAL_FROM_MENU, OpenTerminalFromMenu(), deadline=deadline(120))
    fixtures.account_private_bus(deadline=deadline(60))
    fixtures.account_kept_restart(locked=False, deadline=deadline(180))
    experiments.run(FocusedDesktopExperiment.ACCOUNT_LOCK, AccountLock(True), deadline=deadline(60))
    fixtures.account_kept_restart(locked=True, deadline=deadline(180))
    fixtures.account_broker_failure(watchdog=False, deadline=deadline(180))
    experiments.run(FocusedDesktopExperiment.ACCOUNT_LOCK, AccountLock(False), deadline=deadline(90))
    fixtures.account_broker_failure(watchdog=True, deadline=deadline(180))
    experiments.run(FocusedDesktopExperiment.ACCOUNT_LOCK, AccountLock(False), deadline=deadline(90))
    experiments.run(FocusedDesktopExperiment.OPEN_TERMINAL_FROM_MENU, OpenTerminalFromMenu(), deadline=deadline(120))
    fixtures.account_private_bus(deadline=deadline(60))
    experiments.run(FocusedDesktopExperiment.ACCOUNT_LOG_OUT, AccountLogOut(), deadline=deadline(120))
    fixtures.account_broker_logout(deadline=deadline(120))
    # Each added termination check owns a fresh login and recovery budget.
    fixtures.account_broker_launch(deadline=deadline(180))
    fixtures.account_sigterm_recovery(deadline=deadline(180))
    experiments.run(FocusedDesktopExperiment.ACCOUNT_LOCK, AccountLock(False), deadline=deadline(90))
    experiments.run(FocusedDesktopExperiment.OPEN_TERMINAL_FROM_MENU, OpenTerminalFromMenu(), deadline=deadline(120))
    fixtures.account_holder_death(deadline=deadline(120))
    fixtures.account_broker_launch(deadline=deadline(180))
    fixtures.account_closing_login(deadline=deadline(120))
