from __future__ import annotations
from .operation import operation_scope
from .ui_outcomes import WindowRef
from .terminal import open_seedterm_from_desktop_menu, verify_seedterm_desktop_directory
from .focused_desktop_fixtures import FocusedDesktopExperiment, OpenTerminalFromMenu
from .experiment_binding import ExperimentBinding


def bind_desktop_terminal_experiments(guest, backend):
    def open_terminal_from_menu(parameters, *, deadline):
        with operation_scope(deadline, guest=guest) as bound:
            with backend._bridge.terminal_entry(deadline=bound) as launch:
                watch = backend._bridge.native_launch("seedterm", bound)
                watch.dispatching()
                open_seedterm_from_desktop_menu(guest)
                terminal = WindowRef(backend._bridge.await_keyboard_on_arrival(
                    WindowRef(watch.await_instance(deadline=bound)), bound))
                launch.attach(terminal, deadline=bound)
                backend.scratch["terminal"] = terminal

                def submit(command, marker, *, seconds):
                    backend._bridge.submit_terminal(terminal, command, marker,
                                                     deadline=bound.cap(seconds))
                    return True

                verify_seedterm_desktop_directory(guest, submit=submit)
            # The tray host joining a program's bus is tray.rs's own
            # (a_program_that_offers_a_tray_icon_reaches_the_bar_and_answers_a_press);
            # the reload below still counts the joins across the replacement.
            return terminal

    return {
        FocusedDesktopExperiment.OPEN_TERMINAL_FROM_MENU: ExperimentBinding(OpenTerminalFromMenu, open_terminal_from_menu),
    }
