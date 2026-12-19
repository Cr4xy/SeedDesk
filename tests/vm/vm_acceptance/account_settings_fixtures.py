"""Finite own-account allocations; secrets and system access stay private."""
from __future__ import annotations

from dataclasses import dataclass
from enum import Enum
from typing import Protocol

from .operation import Deadline
from .ui_outcomes import WindowRef


class AccountSettingsExperiment(Enum):
    CHANGE_PASSWORD = "change only the disposable guest account password"


@dataclass(frozen=True)
class ChangeAccountPassword:
    window: WindowRef


@dataclass(frozen=True)
class AccountSettingsFiles:
    allocation: str
    real_name: str
    photo: str
    denied_name: str


class AccountSettingsFixtures(Protocol):
    def prepare(self, *, deadline: Deadline) -> AccountSettingsFiles: ...
    def launch(self, *, deadline: Deadline) -> WindowRef: ...
    def assert_name(self, *, deadline: Deadline) -> None: ...
    def retain_picture_chooser(self, window: WindowRef, *, deadline: Deadline) -> None: ...
    def await_chooser_settled(self, window: WindowRef, *, deadline: Deadline) -> None: ...
    def assert_photo(self, *, deadline: Deadline) -> None: ...
    def deny_profile_edit(self, window: WindowRef, *, deadline: Deadline) -> None: ...
    def assert_denied(self, *, deadline: Deadline) -> None: ...
    def assert_password(self, *, deadline: Deadline) -> None: ...
    def closed_window(self, window: WindowRef, *, deadline: Deadline) -> None: ...
