"""Finite Camera capabilities; ordinary case code owns no guest commands."""
from __future__ import annotations

from dataclasses import dataclass
from typing import Protocol

from .operation import Deadline
from .resource_identity import ResourceKey
from .ui_outcomes import ControlRef, ReceiverRef, WindowRef


@dataclass(frozen=True)
class CameraClient:
    receiver: ReceiverRef
    terminal: WindowRef


@dataclass(frozen=True)
class CameraConsent:
    allow: ControlRef
    deny: ControlRef


@dataclass(frozen=True)
class CameraStop:
    row: ControlRef
    control: ControlRef
    key: ResourceKey


class CameraFixtures(Protocol):
    def prepare(self, *, deadline: Deadline) -> None: ...
    def launch_client(self, *, deadline: Deadline) -> CameraClient: ...
    def consent(self, client: CameraClient, *, deadline: Deadline) -> CameraConsent: ...
    def request_again(self, client: CameraClient, *, deadline: Deadline) -> None: ...
    def verify_frame(self, client: CameraClient, *, deadline: Deadline) -> None: ...
    def verify_plate(self, client: CameraClient, *, deadline: Deadline) -> None: ...
    def stop_control(self, client: CameraClient, *, deadline: Deadline) -> CameraStop: ...
    def verify_closure(self, client: CameraClient, *, deadline: Deadline) -> None: ...
