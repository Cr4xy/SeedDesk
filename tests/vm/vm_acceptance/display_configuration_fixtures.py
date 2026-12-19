"""Pure data contracts for display-configuration; ordinary test code receives no Guest, raw input,
or signals. Operating the Display settings wizard is a declared physical experiment because its
Next/Previous buttons publish no per-step control value.
"""
from __future__ import annotations

from dataclasses import dataclass
from enum import Enum
from typing import Protocol

from .operation import Deadline


class DisplayStep(Enum):

    RESOLUTION = "Resolution"
    ORIENTATION = "Orientation"
    SELECTED_DISPLAY = "Selected display"
    REFRESH_RATE = "Refresh rate"
    RENDER_SCALE = "Render scale"
    EXTEND_OR_MIRROR = "Extend or mirror"


class DisplayConfirm(Enum):

    KEEP = "Keep"
    REVERT = "Revert"


class MirrorFrame(Enum):

    WINDOWS = "windows"
    POPUP = "popup"
    CURSOR = "cursor"
    RESTART = "restart"


class DisplayFault(Enum):

    MODESET_AFTER_FIRST = "display-modeset-after-first"


@dataclass(frozen=True)
class OutputRecord:
    """Public connector geometry from the layout probe; ``raw`` holds canonical complete record text
    for exact layout comparison without exposing a raw mapping.
    """

    raw: str
    name: str
    snapshot: str
    guest_width: int
    guest_height: int
    # The Wayland geometry probe does not publish these. Absence must not look
    # like a verified zero; physical modes come from the fixture's kernel read.
    refresh_mhz: int | None
    scale_percent: int | None
    mirror_of: str | None


@dataclass(frozen=True)
class PublicLayout:

    outputs: tuple[OutputRecord, ...]


@dataclass(frozen=True)
class StoredDisplay:

    name: str
    orientation: str | None
    mirror_of: str | None
    mode_raw: str
    refresh_mhz: int | None
    scale_percent: int | None


@dataclass(frozen=True)
class StoredState:
    """Durable display transaction; ``raw`` holds canonical stored-displays text (``None`` when no
    store exists) for exact transaction comparison.
    """

    raw: str | None
    displays: tuple[StoredDisplay, ...]


@dataclass(frozen=True)
class WindowIdentities:

    session_id: str
    windows: frozenset
    launches: frozenset


@dataclass(frozen=True)
class PreparedDisplay:

    layout: PublicLayout
    identities: WindowIdentities
    stored: StoredState


class DisplayConfigurationExperiment(Enum):

    OPEN_APPLY = "open the settings wizard, advance connectors and press Apply"
    CONFIRM = "press Keep or Revert on the standing display confirmation"
    PORTRAIT_TOUCH = "touch the rotated client and read its mapped coordinates"
    SOURCE_CAPTURE = "copy the composed source view and read its captured size"
    MIRROR_INTERACTION = "raise a client popup and place the cursor on both scanouts"
    MODESET_ROLLBACK = "fail the second connector modeset and prove the rollback"
    COLOR_FRAME = "pin the SDR client and cursor and verify physical scanouts and canonical capture"
    COLOR_APPLY = "edit the selected physical monitor's color settings and press Apply"
    COLOR_VT = "leave and resume the real VT with accepted SDR color settings"


class ColorEdit(Enum):
    REMOVE_MIRROR_PROFILE = "remove only the physical mirror's profile"
    NIGHT_LIGHT_OFF = "turn accepted Manual Night Light off"


@dataclass(frozen=True)
class ColorApply:
    edit: ColorEdit


@dataclass(frozen=True)
class ColorFrame:
    """Expected accepted state; never inferred from pixels under test."""

    night_light: bool = True
    mirror_profile: bool = True


@dataclass(frozen=True)
class ColorVt:
    """A real pause/resume of this fixture's broker, with positive departure."""


@dataclass(frozen=True)
class OpenApply:
    """Wizard steps to run before Apply: each ``(DisplayStep, forward)`` presses ``Next: …`` when
    ``True`` or ``Previous: …`` when ``False``.
    """

    steps: tuple[tuple[DisplayStep, bool], ...]


@dataclass(frozen=True)
class ConfirmPending:
    action: DisplayConfirm


@dataclass(frozen=True)
class PortraitTouch:
    """Touch the upright rotated client twice and prove the mapped offset."""


@dataclass(frozen=True)
class SourceCapture:

    width: int
    height: int


@dataclass(frozen=True)
class MirrorInteraction:
    """Raise the mirror client's popup and place the cursor, proving each scanout."""


@dataclass(frozen=True)
class ModesetRollback:
    """Precondition: fixture owner must first restart the session with
    ``DisplayFault.MODESET_AFTER_FIRST``; drives presses reaching the failing second modeset and
    verifies layout, windows, and store roll back.
    """

    accepted: StoredState


class DisplayConfigurationFixtures(Protocol):
    """No monitor commands, arbitrary paths, input transport or callbacks."""

    def prepare(self, *, deadline: Deadline) -> PreparedDisplay: ...

    def outputs(self, *, deadline: Deadline) -> PublicLayout: ...

    def stored(self, *, deadline: Deadline) -> StoredState: ...

    def await_layout(self, expected: PublicLayout, *, deadline: Deadline) -> PublicLayout: ...

    def identities_unchanged(self, expected: WindowIdentities, *, deadline: Deadline) -> None: ...

    def portrait_scanout(self, *, deadline: Deadline) -> None: ...

    def mirrored_scanout(self, frame: MirrorFrame, *, deadline: Deadline) -> None: ...

    def restart_session(self, *, fault: DisplayFault | None = None, deadline: Deadline) -> None: ...

    def prepare_color(self, *, deadline: Deadline) -> None: ...
