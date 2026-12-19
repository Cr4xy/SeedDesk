"""Pure data/protocol contracts for the power scenario: excludes `Guest`, shell, monitor, portal,
and process handles so physical inputs remain isolated in `PowerExperiment` and resource ownership
stays in `power_fixture_backend`.
"""
from __future__ import annotations

from dataclasses import dataclass
from enum import Enum
from typing import Protocol

from .operation import Deadline


@dataclass(frozen=True)
class PowerSession:
    """Disposable fault desktop session handle: `root` holds the private session bus, oracle
    control/state files, and desktop-state backup; `uid` is the desktop account UID.
    """

    allocation: str
    root: str
    uid: int


class PowerFrame(Enum):

    MENU_BAR = "menu-bar"
    LOCK_CURTAIN = "lock-curtain"


@dataclass(frozen=True)
class PowerCapture:
    """Owned approved screencast: `state` is the portal client state path and `frames` is the
    positive delivery count after consumer drain; closure plus producer exit prove it cannot advance
    after resume.
    """

    state: str
    frames: int



class PowerExperiment(Enum):

    SHOW_SESSION = "switch to the fault desktop VT and settle its drawn menu bar"
    LAUNCH_TERMINAL = "launch SeedTerm from the desktop menu and record its bus"
    BEGIN_CAPTURE = "start and approve a screencast on the terminal's application bus"


@dataclass(frozen=True)
class ShowSession:
    session: PowerSession


@dataclass(frozen=True)
class LaunchTerminal:
    session: PowerSession


@dataclass(frozen=True)
class BeginCapture:
    session: PowerSession


class PowerFixtures(Protocol):
    """No command strings, arbitrary paths, monitor input, portal clients or callbacks."""

    def prepare(self, *, deadline: Deadline) -> PowerSession: ...

    def await_inhibit(self, session: PowerSession, *, deadline: Deadline) -> None: ...

    def await_frame(self, session: PowerSession, frame: PowerFrame, *, deadline: Deadline) -> None: ...

    def begin_external_sleep(self, session: PowerSession, *, deadline: Deadline) -> None: ...

    def resume_external(self, session: PowerSession, *, deadline: Deadline) -> None: ...

    def capture_frozen(self, capture: PowerCapture, *, deadline: Deadline) -> None: ...

    def capture_failure(self, error: BaseException, *, deadline: Deadline) -> None: ...
