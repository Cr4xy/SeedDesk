from __future__ import annotations
from .core import require
from .desktop_shell_input_experiments import (
    require_a_drawn_shell_bar, verify_owned_pointer_motion, verify_qemu_pointer_motion,
)
from .operation import operation_scope
from .visual import frames_differ_beyond_the_caret_and_clock
from .focused_desktop_fixtures import FocusedDesktopExperiment, ShellAndInput
from .experiment_binding import ExperimentBinding


def bind_desktop_shell_experiments(guest, backend):
    def shell_and_input(parameters, *, deadline):
        with operation_scope(deadline, guest=guest) as bound:
            empty = require_a_drawn_shell_bar(guest, "desktop-focused-empty", deadline=bound)
            moved = verify_qemu_pointer_motion(guest, empty, deadline=bound)
            require(
                frames_differ_beyond_the_caret_and_clock(empty, moved),
                "pointer input changed no focused desktop scanout",
                "inspect generation pointer policy and broker damage",
                f"open {empty}; open {moved}",
            )
            # Test only scanout-visible pointer state with nothing open (for the services phase
            # next); Start menu search and key editing run in headless `shell.rs` and
            # `menu_search.rs`.
            return verify_owned_pointer_motion(
                guest, backend._physical_input_owners, moved, deadline=bound,
            )

    return {
        FocusedDesktopExperiment.SHELL_AND_INPUT: ExperimentBinding(ShellAndInput, shell_and_input),
    }
