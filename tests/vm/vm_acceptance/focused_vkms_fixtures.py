"""Pure data contracts for focused VKMS (no Guest, shell/monitor commands, or raw input transport).
Because VKMS is a real DRM scanout with no QEMU display device or host-visible framebuffer, results
come from kernel CRTC CRCs and broker clipboard captures.
"""
from __future__ import annotations

from dataclasses import dataclass
from enum import Enum
from typing import Protocol

from .operation import Deadline


@dataclass(frozen=True)
class RenderingSession:
    """Opaque handle for one disposable VKMS session and CRC reader allocation; guest CRC stream
    paths stay inside the fixture owner.
    """

    allocation: str


class RenderingExperiment(Enum):

    NUDGE_POINTER = "nudge the emulated pointer and read a changed CRTC checksum"
    CAPTURE_SCREEN = "copy the whole VKMS screen through the snipping tool"


@dataclass(frozen=True)
class NudgePointer:
    """Move once and require a later distinct checksum; causation is separate."""

    session: RenderingSession


@dataclass(frozen=True)
class CaptureScreen:

    session: RenderingSession


class RenderingFixtures(Protocol):
    """No command strings, arbitrary paths, monitor commands or input transport."""

    def prepare(self, *, deadline: Deadline) -> RenderingSession: ...

    def capture_failure(self, error: BaseException, *, deadline: Deadline) -> None: ...
