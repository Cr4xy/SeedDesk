from dataclasses import dataclass
from enum import Enum
from typing import Protocol

from .operation import Deadline
from .resource_observations import ResourceControl
from .ui_outcomes import ControlRef, ReceiverRef, WindowRef


@dataclass(frozen=True)
class TransferSession:
    allocation: str
    root: str
    destination: str


@dataclass(frozen=True)
class TransferDevice:
    allocation: str
    incarnation: str


@dataclass(frozen=True)
class TransferMount:
    allocation: str
    incarnation: str
    root: str
    sample_parent: str
    sample_name: str


class TransferEffect(Enum):
    MOUNTED = "the exact logical mount has completed and mapped its actual root"
    DISCONNECTED = "the exact logical mount ended and its original common bridge remains"
    IMPORTED = "the new native import published its exact original bytes locally"


class TransferExperiment(Enum):
    DISPLAY = "switch to the fixture desktop and release the VT chord"
    ATTACH = "attach the owned readonly QEMU MTP dataset once"
    UNPLUG = "unplug the exact retained QEMU MTP frontend once"
    RELOAD = "reload the desktop and retain the shared service and clients"
    FOCUS = "hand the keyboard to the exact retained ordinary client"


@dataclass(frozen=True)
class TransferSetup:
    session: TransferSession


@dataclass(frozen=True)
class TransferUnplug:
    device: TransferDevice


@dataclass(frozen=True)
class TransferReload:
    session: TransferSession
    mount: TransferMount


@dataclass(frozen=True)
class TransferFocus:
    session: TransferSession
    window: WindowRef


class TransferFixtures(Protocol):
    def prepare(self, *, deadline: Deadline) -> TransferSession: ...
    def explorer(self, session: TransferSession, *, deadline: Deadline) -> WindowRef: ...
    def terminal(self, session: TransferSession, *, deadline: Deadline) -> WindowRef: ...
    def root_control(self, window: WindowRef, *, deadline: Deadline) -> ControlRef: ...
    def row(self, window: WindowRef, device: TransferDevice, action: str,
            *, deadline: Deadline) -> ResourceControl: ...
    def effect(self, subject: TransferDevice | TransferMount, kind: TransferEffect,
               *, deadline: Deadline) -> ReceiverRef: ...
    def mounted(self, device: TransferDevice, *, deadline: Deadline) -> TransferMount: ...
    def probe(self, terminal: WindowRef, mount: TransferMount, *, absent: bool = False,
              deadline: Deadline) -> None: ...
    def import_control(self, window: WindowRef, mount: TransferMount, *, deadline: Deadline) -> ResourceControl: ...
    def import_field(self, window: WindowRef, mount: TransferMount, *, deadline: Deadline) -> ControlRef: ...
    def import_confirm(self, window: WindowRef, mount: TransferMount, *, deadline: Deadline) -> ResourceControl: ...
    def import_receipt(self, window: WindowRef, mount: TransferMount, *, deadline: Deadline) -> None: ...
    def close(self, session: TransferSession, *, deadline: Deadline) -> None: ...
