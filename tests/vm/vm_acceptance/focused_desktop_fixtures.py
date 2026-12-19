"""
Contracts for desktop startup and physical experiments; services and reload/cleanup use independent
guests.
Only reload's original terminal crosses case boundaries via the continuity pool; account methods
live in desktop_account_fixtures.py.
"""
from __future__ import annotations

from dataclasses import dataclass
from enum import Enum
from typing import Protocol

from .operation import Deadline
from .ui_outcomes import WindowRef


POLKIT_TEST_ACTION = "org.seeddesk.tests.authenticate"
POLKIT_POLICY_PATH = "/usr/share/polkit-1/actions/org.seeddesk.tests.policy"


class FocusedDesktopExperiment(Enum):

    SHELL_AND_INPUT = "draw the shell bar and move the pointer"
    MAP_INPUT_AND_GPU_CANARY = "map SeedTerm, run the GPU canary from it and close both launches"
    OPEN_TERMINAL_FROM_MENU = "open SeedTerm from the folder menu and wait for its shell"
    FILE_CHOOSER_PORTAL = "place the chooser by its toolkit parent and deliver a sandbox document grant"
    LOGIN_SESSION = "exercise the desktop login-session integration"
    SESSION_POLKIT_AUTH = "run the real polkit conversation, lock and unlock the session"
    XDG_ACTIVATION = "prove installed activation-token environment and private-bus handover"
    #: reload: kept as one experiment because its portal stream, live/continuity clients, and staged
    #: candidates
    #: share one tightly coupled lifetime across preview activation and invalid-candidate rejection.
    RELOAD = "stage, activate and then reject a generation preview and prove continuity"
    TERMINAL_BUS_LIFETIME = "keep the focused terminal's bus while a detached descendant uses it"
    WAITING_TERMINAL_EXIT = "prove closing a waiting terminal is a normal exit"
    LOG_OUT = "log out and see the service stop and the console come back"
    ACCOUNT_LOG_OUT = "request account logout from the real desktop confirmation"
    ACCOUNT_LOCK = "lock or unlock the account broker through its real PAM curtain"
    DISPLAY_MANAGER_RETURN = "lock, authenticate at the real greeter and return to the same login"
    DISPLAY_MANAGER_LOGOUT = "log out of the adopted DM login and return to its greeter"


@dataclass(frozen=True)

class ShellAndInput:
    """No inputs: the shell scenario starts from the launched session."""


@dataclass(frozen=True)

class MapInputGpuCanary:
    pass


@dataclass(frozen=True)

class OpenTerminalFromMenu:
    pass


@dataclass(frozen=True)

class FileChooserPortal:
    desktop_uid: str
    terminal_bus: str


@dataclass(frozen=True)

class LoginSession:
    desktop_uid: str


@dataclass(frozen=True)

class SessionPolkitAuth:
    pass


@dataclass(frozen=True)

class XdgActivation:
    pass


@dataclass(frozen=True)

class Reload:
    desktop_uid: str
    terminal_bus: str


@dataclass(frozen=True)

class TerminalBusLifetime:
    #: The original terminal retained through the services and reload cases.
    terminal: WindowRef


@dataclass(frozen=True)

class WaitingTerminalExit:
    pass


@dataclass(frozen=True)

class LogOut:
    pass


@dataclass(frozen=True)

class AccountLogOut:
    pass


@dataclass(frozen=True)

class AccountLock:
    locked: bool


@dataclass(frozen=True)

class DisplayManagerReturn:
    pass


@dataclass(frozen=True)

class DisplayManagerLogout:
    pass


class FocusedDesktopFixtures(Protocol):
    """No command strings, arbitrary paths, frames, journals or input transport."""

    def install_test_polkit_policy(self, *, deadline: Deadline) -> None: ...

    def launch_desktop_session(self, *, deadline: Deadline) -> None: ...

    def shell_is_drawn(self, *, deadline: Deadline) -> None: ...

    def bind_terminal(self, terminal: WindowRef, *, deadline: Deadline) -> None: ...

    def desktop_uid(self, *, deadline: Deadline) -> str: ...

    def terminal_bus_address(self, *, deadline: Deadline) -> str: ...

    def verify_application_environment(self, desktop_uid: str, *, deadline: Deadline) -> None: ...

    def stop_session(self, *, deadline: Deadline) -> None: ...
