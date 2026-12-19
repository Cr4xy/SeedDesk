"""
Shared data contracts for full-mode protocol leaves: device/scene, capture, and X11 each launch
their own terminal, while only full/terminal exports continuity to full-session and media/reload.
Fixtures own non-input observations; declared experiments own native input and protocol exchanges.
"""
from __future__ import annotations

from dataclasses import dataclass
from enum import Enum
from typing import Protocol

from .operation import Deadline
from .ui_outcomes import WindowRef


@dataclass(frozen=True)

class ProtocolStep:
    """The empty parameter every declared protocol experiment carries.

    Each experiment's whole schedule is fixed by its identity; the physical
    steps take no ordinary parameters, and the state they thread (the retained
    journal and the canonical observation) is owned by the fixture backend, not
    passed by the body.
    """


STEP = ProtocolStep()


class ProtocolExperiment(Enum):

    TOUCH_INPUT = "real touchscreen and touchpad devices reach a Wayland client"
    HOLD_POINTER = "a Wayland client holds the pointer"
    LAUNCH_TERMINAL = "open SeedTerm from the desktop menu and confirm it mapped"
    SPAWNER_CREDENTIALS = "an account launch keeps the login's credentials and capabilities and is born in its own launch group"
    SUDO_X11_GUARD = "a root X client inside a launch reaches its own server, and the session guard stays confined"
    TYPE_INTO_TERMINAL = "type a shell command into the focused terminal"
    NETWORK_ATTRIBUTION = "attribute a launched program's network activity"
    LAUNCH_PROCESS_NAMES = "every process of a launch names its application"
    WINDOW_RECTANGLE = "a window stands on the rectangle it was given"
    FOCUSED_BORDER = "the focused window wears a border"
    TWO_SCREENS = "a window stands across two screens"
    VIRTUAL_DESKTOP_SCANOUT = "present desktop 2 and restore desktop 1 on both outputs"
    CONTEXT_MENU = "an application popup and submenu reach physical scanout"
    CAPTURE_PORTALS = "the screencast portal locks the session behind the curtain"
    X11_APPLICATION = "an X11 application maps through Xwayland"
    MANAGED_X_SERVER = "the managed X server is the one SeedDesk built"
    X_SERVER_SANDBOX = "every X server runs in its sandbox and judged its acceleration rightly"
    CLIPBOARD_CROSSES_DISPLAY_SERVERS = "the clipboard crosses display servers"
    X11_DRAG_AND_DROP = "an X11 file drag-and-drop completes"
    GTK_COLOR_CHOOSER = "the installed GTK chooser cancels without a color and confirms one real screen color"


class ProtocolsFixtures(Protocol):
    """No command strings, raw input transport, journals or observations reach ordinary code."""

    def fixed_network_component(self, *, deadline: Deadline) -> None: ...

    def record_canonical_observation(self, *, deadline: Deadline) -> None: ...

    def tray_bus_reachable(self, *, deadline: Deadline) -> None: ...

    def terminal_scanout(self, dark: int, *, deadline: Deadline) -> None: ...

    def original_terminal(self, *, deadline: Deadline) -> WindowRef: ...
