"""
Contracts for full-mode media/privacy checks: audio owner retires modules independently while
keeping the borrowed terminal for later full-session cases.
Composes shared media, wayland, and wayland_presentation oracles (shared unchanged with
vkms/desktop) under its own deadline instead of copying them.
"""
from __future__ import annotations

from dataclasses import dataclass
from enum import Enum
from typing import Protocol

from .operation import Deadline
from .ui_outcomes import WindowRef


@dataclass(frozen=True)
class AudioPlayback:
    """Synthetic guest playback read back by audio checks; module identities remain with the named
    allocation owner across the silence/playback transition.
    """

    allocation: str


@dataclass(frozen=True)
class Recording:

    path: str


class MediaHardwareExperiment(Enum):

    OBSERVE_OUTPUT_AUDIO = "switch desktops with the person's own keyboard while sampling playback"
    RECORD_VIDEO_ONLY = "start and stop a recording from the snipping tool with audio left off"
    CHECK_RECORDING_QUALITY = "record again with each audio choice and read the files back"
    CHECK_RECORDING_PRIVACY = "record across a session lock and prove the lock is not captured"
    CHECK_RUNNING_RECORDING_FRAMED = "point at a running recording's frame outside what it records"


@dataclass(frozen=True)
class ObserveOutputAudio:
    """Prove that switching desktops withdraws windows and input, never audio."""

    playback: AudioPlayback


@dataclass(frozen=True)
class RecordVideoOnly:
    """The first recording, proving available audio stays off by default."""


@dataclass(frozen=True)
class CheckRecordingQuality:
    """Recordings with each explicit audio opt-in, read back beside the first one."""

    recording: Recording


@dataclass(frozen=True)
class CheckRecordingPrivacy:
    """A recording that runs across the lock screen."""


@dataclass(frozen=True)
class CheckRunningRecordingFramed:
    """What the desktop draws around a recording while it runs."""


class MediaHardwareFixtures(Protocol):
    """No command strings, arbitrary paths, socket budgets or input transport.

    Every method takes its own stall-catching ``deadline`` and drives one phase
    of the shared acceptance oracles on the owned guest.
    """

    def bind_terminal(self, terminal: WindowRef, *, deadline: Deadline) -> None: ...

    def start_synthetic_playback(self, *, deadline: Deadline) -> AudioPlayback: ...

    def check_input_followed(self, *, deadline: Deadline) -> None: ...

    def check_render_device(self, *, deadline: Deadline) -> None: ...

    def check_buffer_draw(self, *, deadline: Deadline) -> None: ...

    def open_sound_devices(self, *, deadline: Deadline) -> None: ...

    def check_no_untold_hid_device(self, *, deadline: Deadline) -> None: ...

    def check_namespaced_hid_grant(self, *, deadline: Deadline) -> None: ...

    def check_performance_record(self, *, deadline: Deadline) -> None: ...

    def check_explicit_synchronisation(self, *, deadline: Deadline) -> None: ...

    def capture_failure(self, error: BaseException, *, deadline: Deadline) -> None: ...
