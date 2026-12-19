from dataclasses import dataclass
from enum import Enum
from typing import Protocol

from .operation import Deadline
from .resource_identity import ResourceKey
from .ui_outcomes import ReceiverRef, WindowRef


@dataclass(frozen=True)
class MediaSession:
    allocation: str
    home: str
    image_directory: str
    image_path: str
    image_mount: str


@dataclass(frozen=True)
class UsbMedia:
    allocation: str
    serial: str
    incarnation: str


@dataclass(frozen=True)
class MediaRow:
    key: ResourceKey
    title: str


@dataclass(frozen=True)
class MediaRows:
    usb_drive: MediaRow
    usb_volume: MediaRow
    optical_drive: MediaRow
    optical_volume: MediaRow


class MediaEffect(Enum):
    USB_MOUNTED = "the exact allocated USB filesystem is mounted"
    USB_GONE = "the exact allocated USB block device and mount are absent"
    IMAGE_MOUNTED = "the allocated image is mounted read-only with its original content"
    IMAGE_GONE = "the allocated image mount and loop are absent and the image is unchanged"


class MediaExperiment(Enum):
    DISPLAY_VT_RELEASE = "switch to the fixture desktop and release the VT chord"
    ATTACH_USB = "attach the allocated physical USB medium once"
    UNPLUG_USB = "unplug the exact retained physical USB attachment once"


@dataclass(frozen=True)
class DisplayMedia:
    session: MediaSession


@dataclass(frozen=True)
class AttachMedia:
    session: MediaSession


@dataclass(frozen=True)
class UnplugMedia:
    media: UsbMedia


class RemovableFixtures(Protocol):
    def prepare(self, *, deadline: Deadline) -> MediaSession: ...
    def format_usb(self, media: UsbMedia, *, deadline: Deadline) -> None: ...
    def write_and_read_usb(self, media: UsbMedia, *, deadline: Deadline) -> None: ...
    def operate_on_usb(self, media: UsbMedia, *, deadline: Deadline) -> None: ...
    def explorer(self, session: MediaSession, *, deadline: Deadline) -> WindowRef: ...
    def rows(self, media: UsbMedia, *, deadline: Deadline) -> MediaRows: ...
    def create_image(self, session: MediaSession, *, deadline: Deadline) -> None: ...
    def image_drive(self, session: MediaSession, *, deadline: Deadline) -> MediaRow: ...
    def admit_image_close(self, session: MediaSession, row: MediaRow, *, deadline: Deadline) -> None: ...
    def close_media(self, session: MediaSession, *, deadline: Deadline) -> None: ...
    def effect(self, subject: UsbMedia | MediaSession, expected: MediaEffect,
               *, deadline: Deadline) -> ReceiverRef: ...
