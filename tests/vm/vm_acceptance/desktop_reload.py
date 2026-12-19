from __future__ import annotations
from .operation_executor import ScenarioContext
from .focused_desktop_fixtures import (
    FocusedDesktopExperiment, LogOut, Reload, TerminalBusLifetime, WaitingTerminalExit,
)

def desktop_reload_phase(
    context: ScenarioContext,
    desktop_uid,
    terminal_bus,
    terminal_continuity,
):
    terminal = context.continuity.window(terminal_continuity, deadline=context.deadline(30))
    context.fixtures.bind_terminal(terminal, deadline=context.deadline(30))
    context.experiments.run(
        FocusedDesktopExperiment.RELOAD,
        Reload(desktop_uid, terminal_bus),
        deadline=context.deadline(900),
    )

def desktop_cleanup_phase(context: ScenarioContext, terminal_continuity):
    """Verify the preserved terminal's bus, stop, and fresh-session logout; Task Manager process
    naming (`window_process.rs`) and post-reload terminal input (`reload.rs`, `lock_screen.rs`) run
    in headless tests.
    """
    fixtures, experiments, deadline = (
        context.fixtures,
        context.experiments,
        context.deadline,
    )
    terminal = context.continuity.window(terminal_continuity, deadline=deadline(30))
    fixtures.bind_terminal(terminal, deadline=deadline(30))
    experiments.run(
        FocusedDesktopExperiment.TERMINAL_BUS_LIFETIME,
        TerminalBusLifetime(terminal),
        deadline=deadline(180),
    )
    experiments.run(
        FocusedDesktopExperiment.WAITING_TERMINAL_EXIT,
        WaitingTerminalExit(),
        deadline=deadline(120),
    )
    fixtures.stop_session(deadline=deadline(60))
    context.continuity.finish(terminal_continuity, deadline=deadline(60))
    experiments.run(
        FocusedDesktopExperiment.LOG_OUT,
        LogOut(),
        deadline=deadline(180),
    )
