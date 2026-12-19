"""Physical-input steps isolated from the ordinary fixture surface because they require a
kernel-consumed VT chord, menu launch, or approval picker. Each returns only after the fixture
observes its target state (drawn session, terminal, or accepted screencast).
"""
from dataclasses import dataclass

from .keyboard import switch_display_vt
from .operation import operation_scope
from .power_fixtures import BeginCapture, LaunchTerminal, PowerExperiment, PowerFrame, ShowSession
from .terminal import launch_seedterm_from_desktop_menu


@dataclass(frozen=True)
class ExperimentBinding:
    parameter_type: type
    handler: object
    settlement: object = None


def bind_power_experiments(guest, backend):
    def display(parameters, *, deadline):
        backend.require_session(parameters.session)
        with operation_scope(deadline, guest=guest) as bound:
            switch_display_vt(guest, "ctrl-alt-f9", deadline_seconds=bound.remaining)
            backend.display_settled(parameters.session, PowerFrame.MENU_BAR, "power-session", bound)

    def launch_terminal(parameters, *, deadline):
        backend.require_session(parameters.session)
        with operation_scope(deadline, guest=guest) as bound:
            launch_seedterm_from_desktop_menu(guest)
            backend.record_terminal(parameters.session, deadline=bound)

    def begin_capture(parameters, *, deadline):
        with operation_scope(deadline, guest=guest) as bound:
            return backend.begin_capture(parameters.session, deadline=bound)

    return {
        PowerExperiment.SHOW_SESSION: ExperimentBinding(ShowSession, display),
        PowerExperiment.LAUNCH_TERMINAL: ExperimentBinding(LaunchTerminal, launch_terminal),
        PowerExperiment.BEGIN_CAPTURE: ExperimentBinding(BeginCapture, begin_capture),
    }
