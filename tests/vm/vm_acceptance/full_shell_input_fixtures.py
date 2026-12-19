"""Data contracts for `console-refusal`, `session-ready`, and `shell-input`; full-mode tests cover
two-output scanout/capture while pointer origin, menu behavior, and shake growth live in
`src/compositor/headless/shell.rs`. Cross-case outputs travel as returned fixtures rather than
shared backend state.
"""
from __future__ import annotations

from dataclasses import dataclass
from enum import Enum
from typing import Protocol

from .operation import Deadline


@dataclass(frozen=True)
class NormalDesktop:
    """Boot facts from a normal generation launch passed to later cases: `lifecycle_log` holds the
    `devices` readiness journal text, and `applications`/`catalog` are the generation arg string and
    sibling app-catalog artifact.
    """

    lifecycle_log: str
    applications: str
    catalog: object


@dataclass(frozen=True)
class SessionStart:
    """Initial session scanout and pointer space: `dark` is the first frame's dark-grey background
    pixel count, and `outputs`/`pointer_bounds` give the two-output geometry for subsequent pointer
    addressing.
    """

    dark: int
    frame: object
    outputs: object
    pointer_bounds: object


class ShellInputExperiment(Enum):
    """Physical input steps that complete on visible generation/broker outcomes (not delivery acks)
    and retain early frames as failure evidence.
    """

    SESSION_START = "release the display VT chord and prove the session-start scene"
    SNIP_CAPTURE = "hold both displays with the snipping tool and take its captures"
    DRAG_SELECT = "drag out a selection rectangle and copy exactly it"
    #: Park the pointer near the origin so later launches place deterministically.
    PARK_POINTER = "park the pointer near the top-left origin"


@dataclass(frozen=True)
class DisplaySessionStart:
    """Release the VT chord onto the already-running session (no fixture state).

    The experiment reads the two-output geometry the session begins with and
    returns it, so ``session-ready`` hands it on as declared fixtures.
    """


@dataclass(frozen=True)
class SnippingCapture:
    """`baseline` offsets prior screen captures so this step reads only its own; `outputs` and
    `pointer_bounds` come from `session-ready` for addressing tour corners.
    """

    baseline: int
    outputs: object
    pointer_bounds: object


@dataclass(frozen=True)
class DragSelection:

    baseline: int


@dataclass(frozen=True)
class ParkPointer:
    """Fling the pointer back to the origin and park it there."""


class ShellInputFixtures(Protocol):
    """Protocol constraint: no arbitrary command strings, paths, monitor input, or VT chords—only
    fixed guest-state reads, launch, and failure capture.
    """

    def verify_console_is_not_a_parallel_graphical_session(self, *, deadline: Deadline) -> None: ...

    def launch_normal_desktop(self, *, deadline: Deadline) -> NormalDesktop: ...

    def snapshot_grid_has_one_public_pointer_rectangle(self, *, deadline: Deadline) -> None: ...

    def plant_system_x_server_decoys(self, *, deadline: Deadline) -> None: ...

    def verify_privileged_dedicated_cores(self, *, deadline: Deadline) -> None: ...

    def screen_capture_baseline(self, *, deadline: Deadline) -> int: ...

    def clock_advances_by_itself(self, *, deadline: Deadline) -> object: ...

    def capture_failure(self, error: BaseException, *, deadline: Deadline) -> None: ...
