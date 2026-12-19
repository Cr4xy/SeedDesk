from __future__ import annotations

from dataclasses import dataclass
from typing import Protocol

from .operation import Deadline


@dataclass(frozen=True)
class AutostartSession:
    """One disposable desktop session; its allocation is the live-fixture key."""

    allocation: str


class AutostartFixtures(Protocol):
    """The real launcher observations the headless launch recorder cannot own."""

    def prepare(self, *, deadline: Deadline) -> AutostartSession: ...

    def assert_environment(self, session: AutostartSession, *, deadline: Deadline) -> None: ...

    def assert_activation(self, session: AutostartSession, *, deadline: Deadline) -> None: ...
