"""
Finite facade for the desktop SMB/HTTPS WebDAV scenario: no command, password, arbitrary remote
path, or raw Guest crosses it.
The common exporter owns session/mount/app identities; the network fixture owns only disposable
servers, their CA, and exact datasets.
"""
from __future__ import annotations

from dataclasses import dataclass
from enum import Enum
from typing import Protocol

from .operation import Deadline
from .ui_outcomes import ControlRef, ReceiverRef, WindowRef


EDITOR_TITLE = "Add / edit network location"
PANEL_TITLE = "Network Locations"
SERVER_FIELD = "network-control-10"
FOLDER_FIELD = "network-control-11"
NAME_FIELD = "network-control-12"
CONNECT_CONTROL = "network-control-15"
DISCONNECT_CONTROL = "network-control-3"
CLOSE_CONTROL = "network-control-0"


class ShareKind(Enum):
    SMB = "smb"
    DAV = "dav"


class ShareResult(Enum):
    CONNECTED = "connected"
    CANCELLED = "cancelled"
    CERTIFICATE_FAILED = "certificate-failed"
    CERTIFICATE_REFUSED = "certificate-refused"
    DISCONNECTED = "disconnected"


class ShareFile(Enum):
    BINARY = "folder/bytes.bin"
    ZERO = "zero.bin"
    UTF8 = "folder/caf\u00e9.txt"

    @property
    def filename(self) -> str:
        return self.value.rsplit("/", 1)[-1]

    @property
    def folder(self) -> str:
        return self.value.rsplit("/", 1)[0] if "/" in self.value else ""


@dataclass(frozen=True)
class NetworkSharesSession:
    allocation: str
    root: str
    smb_uri: str
    dav_uri: str

    def uri(self, kind: ShareKind) -> str:
        return {ShareKind.SMB: self.smb_uri, ShareKind.DAV: self.dav_uri}[kind]


@dataclass(frozen=True)
class ShareConnection:
    allocation: str
    location_id: str
    name: str
    uri: str
    attempt: str
    owner: str


@dataclass(frozen=True)
class ShareMount:
    connection: ShareConnection
    owner: str
    epoch: str
    bridge: str
    path: str


@dataclass(frozen=True)
class ShareChallenge:
    connection: ShareConnection
    identity: str
    owner: str
    attempt: str
    cancel: ControlRef
    receiver: ReceiverRef


@dataclass(frozen=True)
class ShareProbeApp:
    allocation: str
    identity: str


@dataclass(frozen=True)
class ShareDownload:
    allocation: str
    connection: ShareConnection
    identity: str
    destination: str
    selected: ShareFile
    receiver: ReceiverRef


class NetworkSharesExperiment(Enum):
    DISPLAY = "display the disposable network-share desktop"
    FOCUS = "focus the exact retained network-share client"
    CONNECT_FORM = "fill valueless network editor fields and submit once"
    ANSWER_AUTHENTICATION = "answer the exact native challenge with fixture-owned credentials"
    LEAVE_PANEL = "leave the network panel so its pending refresh may apply"


@dataclass(frozen=True)
class DisplayShares:
    session: NetworkSharesSession


@dataclass(frozen=True)
class FocusShare:
    session: NetworkSharesSession
    target: WindowRef | ShareProbeApp


@dataclass(frozen=True)
class ConnectShare:
    session: NetworkSharesSession
    window: WindowRef
    kind: ShareKind
    name: str


@dataclass(frozen=True)
class AnswerShare:
    session: NetworkSharesSession
    window: WindowRef
    challenge: ShareChallenge
    kind: ShareKind


@dataclass(frozen=True)
class LeaveSharePanel:
    session: NetworkSharesSession
    window: WindowRef


class NetworkSharesFixtures(Protocol):
    def prepare(self, *, deadline: Deadline) -> NetworkSharesSession: ...
    def launch_explorer(self, session: NetworkSharesSession, *, deadline: Deadline) -> WindowRef: ...
    def launch_probe_app(self, session: NetworkSharesSession, *, deadline: Deadline) -> ShareProbeApp: ...
    def challenge(self, connection: ShareConnection, window: WindowRef, *, certificate_refusal: bool = False, deadline: Deadline) -> ShareChallenge | None: ...
    def terminal_result(self, connection: ShareConnection, result: ShareResult, *, deadline: Deadline) -> ReceiverRef: ...
    def mount(self, connection: ShareConnection, *, deadline: Deadline) -> ShareMount: ...
    def enumeration(self, mount: ShareMount, *, deadline: Deadline) -> ReceiverRef: ...
    def projected_bridge(self, app: ShareProbeApp, mount: ShareMount, *, deadline: Deadline) -> ReceiverRef: ...
    def allocate_download(self, mount: ShareMount, window: WindowRef, selected: ShareFile, *, deadline: Deadline) -> ShareDownload: ...
    def native_import(self, download: ShareDownload, *, deadline: Deadline) -> None: ...
    def import_field(self, download: ShareDownload, *, deadline: Deadline) -> ControlRef: ...
    def completed_download(self, download: ShareDownload, *, deadline: Deadline) -> ReceiverRef: ...
    def source_unchanged(self, session: NetworkSharesSession, *, deadline: Deadline) -> ReceiverRef: ...
    def trust_fixture_ca(self, session: NetworkSharesSession, *, deadline: Deadline) -> None: ...
    def restart_session(self, session: NetworkSharesSession, *, deadline: Deadline) -> None: ...
    def forget(self, connection: ShareConnection, *, deadline: Deadline) -> None: ...
    def closed_window(self, window: WindowRef, *, deadline: Deadline) -> None: ...
