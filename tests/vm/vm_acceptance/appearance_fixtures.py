"""Finite Appearance fixture protocol and data; scenarios have no process, file, screenshot, or
terminal transport, and the backend binds observations to the preceding UI window/session.
"""
from __future__ import annotations

from dataclasses import dataclass
from enum import Enum
from json import loads
from typing import Protocol

from .operation import Deadline
from .ui_outcomes import ControlRef, ReceiverRef, WindowRef


class AppearanceApp(Enum):
    CONTROL = ("settings", "Settings")
    TERMINAL = ("seedterm", "SeedTerm")


class Toolkit(Enum):
    GTK3_WAYLAND = ("3.0", "wayland", "gtk3-wayland")
    GTK4_WAYLAND = ("4.0", "wayland", "gtk4-wayland")
    GTK3_X11 = ("3.0", "x11", "gtk3-x11")
    GTK4_LATER = ("4.0", "wayland", "gtk4-later")


class AppearancePhase(Enum):
    BEFORE_APPLY = "before-apply"
    AFTER_APPLY = "after-apply"
    NEW_CLIENT = "new-client"
    AFTER_RELOAD = "after-reload"


class AppearanceFrame(Enum):
    OWNED_BACKGROUND = "owned-background"
    APPLY_ALL_SECOND = "apply-all-second"
    INDEPENDENT_FIRST = "independent-first"
    INDEPENDENT_SECOND = "independent-second"
    LARGER_SERIF = "larger-serif"
    CONTROL_LARGER_SERIF = "control-larger-serif"


@dataclass(frozen=True)
class AppearanceFiles:
    allocation: str
    background: str


@dataclass(frozen=True)
class AppearanceSnapshot:
    allocation: str
    revision: int
    text: str
    present: bool = True

    @property
    def preferences(self) -> dict:
        # Return fresh data; changing a caller's dictionary cannot mutate the
        # retained source evidence or a pending Apply expectation.
        return loads(self.text)["preferences"] if self.present else {}


@dataclass(frozen=True)
class ToolkitReader:
    toolkit: Toolkit
    receiver: ReceiverRef
    terminal: WindowRef


@dataclass(frozen=True)
class ToolkitSnapshot:
    reader: ToolkitReader
    text: str

    @property
    def data(self) -> dict:
        return loads(self.text)


@dataclass(frozen=True)
class ScreenChoice:
    """Screen arrangement controls ordered by canonical desktop outputs rather than connector names
    (which do not indicate physical layout), checked against the desktop's output list.
    """

    controls: tuple[ControlRef, ...]


@dataclass(frozen=True)
class AppearanceReload:
    allocation: str


class AppearanceFixtures(Protocol):

    def prepare(self, *, deadline: Deadline) -> AppearanceFiles: ...
    def launch(self, app: AppearanceApp, *, deadline: Deadline) -> WindowRef: ...
    def start_readers(self, terminal: WindowRef, toolkits: tuple[Toolkit, ...],
                      *, deadline: Deadline) -> tuple[ToolkitReader, ...]: ...
    def reader_snapshot(self, reader: ToolkitReader, *, deadline: Deadline) -> ToolkitSnapshot: ...
    def reader_update(self, reader: ToolkitReader, baseline: ToolkitSnapshot) -> ReceiverRef: ...
    def show_controls(self, reader: ToolkitReader, phase: AppearancePhase,
                      *, deadline: Deadline) -> None: ...
    def hide_controls(self, reader: ToolkitReader, *, deadline: Deadline) -> None: ...
    def snapshot(self, *, deadline: Deadline) -> AppearanceSnapshot: ...
    def apply_outcome(self, window: WindowRef, previous: AppearanceSnapshot,
                      *, deadline: Deadline) -> ReceiverRef: ...
    def remove_original(self, files: AppearanceFiles, *, deadline: Deadline) -> None: ...
    def screen_choice(self, window: WindowRef, *, deadline: Deadline) -> ScreenChoice: ...
    def frame(self, expected: AppearanceFrame, *, deadline: Deadline) -> None: ...
    def prepare_reload(self, *, deadline: Deadline) -> AppearanceReload: ...
    def assert_clients_current(self, *, deadline: Deadline) -> None: ...
    def stop_reader(self, reader: ToolkitReader, *, deadline: Deadline) -> None: ...
    def closed_window(self, window: WindowRef, *, deadline: Deadline) -> None: ...
    def close_focused_client(self, *, deadline: Deadline) -> bool: ...
    def await_clients_gone(self, *, deadline: Deadline) -> None: ...


class AppearanceExperiment(Enum):
    PRIVACY_LOCK = "appearance-independent-lock"
    PAM_UNLOCK = "appearance-independent-pam-unlock"
    RELOAD = "appearance-generation-reload"


@dataclass(frozen=True)
class LockAppearance:
    saved: AppearanceSnapshot


@dataclass(frozen=True)
class ReloadAppearance:
    candidate: AppearanceReload
