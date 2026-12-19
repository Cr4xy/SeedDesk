"""
Desktop startup, shell input, and session services; other native areas run in independent guests.
Reload uses its own minimal terminal-ready case and exact continuity token instead of replaying
services.
"""
from __future__ import annotations
from .operation_executor import ScenarioContext
from .focused_desktop_fixtures import (
    FileChooserPortal, FocusedDesktopExperiment, LoginSession, MapInputGpuCanary,
    OpenTerminalFromMenu, SessionPolkitAuth, ShellAndInput, XdgActivation,
)

def desktop_session_ready_phase(context: ScenarioContext):
    fixtures, deadline = context.fixtures, context.deadline
    fixtures.install_test_polkit_policy(deadline=deadline(60))
    fixtures.launch_desktop_session(deadline=deadline(120))
    fixtures.shell_is_drawn(deadline=deadline(60))

def desktop_shell_and_input_phase(context: ScenarioContext):
    context.experiments.run(
        FocusedDesktopExperiment.SHELL_AND_INPUT,
        ShellAndInput(),
        deadline=context.deadline(180),
    )

def desktop_services_phase(context: ScenarioContext):
    """
    Runs VM-only checks (GPU canary, login session, app env, polkit, real X11 chooser/FUSE grant,
    private-bus activation).
    Keyboard, ordinary file-chooser responses, and activation policy run in the headless session
    instead.
    """
    fixtures, experiments, deadline = (
        context.fixtures,
        context.experiments,
        context.deadline,
    )
    experiments.run(
        FocusedDesktopExperiment.MAP_INPUT_AND_GPU_CANARY,
        MapInputGpuCanary(),
        deadline=deadline(300),
    )
    experiments.run(
        FocusedDesktopExperiment.OPEN_TERMINAL_FROM_MENU,
        OpenTerminalFromMenu(),
        deadline=deadline(120),
    )
    desktop_uid = fixtures.desktop_uid(deadline=deadline(30))
    terminal_bus = fixtures.terminal_bus_address(deadline=deadline(30))
    fixtures.verify_application_environment(desktop_uid, deadline=deadline(90))
    experiments.run(
        FocusedDesktopExperiment.FILE_CHOOSER_PORTAL,
        FileChooserPortal(desktop_uid, terminal_bus),
        deadline=deadline(180),
    )
    experiments.run(
        FocusedDesktopExperiment.LOGIN_SESSION,
        LoginSession(desktop_uid),
        deadline=deadline(120),
    )
    experiments.run(
        FocusedDesktopExperiment.SESSION_POLKIT_AUTH,
        SessionPolkitAuth(),
        deadline=deadline(300),
    )
    experiments.run(
        FocusedDesktopExperiment.XDG_ACTIVATION,
        XdgActivation(),
        deadline=deadline(180),
    )
