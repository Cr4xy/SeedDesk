"""
Owned shortcut fixtures exposing finite operations with no shell, terminal-text, QMP, or
input-transport capability.
Bound by a private runner to the scenario's completed-operation executor, which terminal launches
must use.
"""
from __future__ import annotations

from dataclasses import dataclass
from enum import Enum
from typing import Protocol

from .operation import Deadline
from .ui_outcomes import ReceiverRef, WindowRef


class EntryName(Enum):
    AMBER = "Amber"


class ShortcutArtifact(Enum):
    FINISHED = "application-shortcuts-finished.ppm"


@dataclass(frozen=True)
class PortalRequest:
    trigger: str | None = None

    def __post_init__(self):
        if self.trigger not in {None, "CTRL+y", "CTRL+F10"}:
            raise ValueError("unsupported shortcut fixture suggestion")


@dataclass(frozen=True)
class ShortcutClient:
    receiver: ReceiverRef
    application_id: str
    application_label: str
    terminal: WindowRef | None

    @property
    def permission_application(self) -> str:
        # The settings registry distinguishes desktop-entry permission owners
        # from ordinary application IDs, just as the authenticated service does.
        if self.application_id == "seedterm":
            return self.application_id
        if self.application_id in {f"org.seeddesk.Shortcut{name.value}" for name in EntryName}:
            return "desktop:" + self.application_id
        raise ValueError("unknown shortcut fixture permission owner")


def shortcut_control_id(application: str, action: str, operation: str) -> str:
    """Match Keyboard Control's bounded, reversible semantic row identity."""
    if (not application or not action
            or operation not in {"row", "status", "change", "enable", "disable", "forget"}):
        raise ValueError("shortcut control identity requires an exact application/action/operation")
    identity = f"shortcut/{application.encode('utf-8').hex()}/{action.encode('utf-8').hex()}/{operation}"
    if len(identity) > 128:
        raise ValueError("shortcut control identity exceeds the provider's supported bound")
    return identity


@dataclass(frozen=True)
class ShortcutState:
    phase: str
    shortcuts: tuple[tuple[str, str], ...] | None
    events: tuple[str, ...] | None
    foreign: bool | None
    isolated: bool | None
    configured: bool | None
    changed: bool | None
    pid: int | None
    parent_pid: int | None
    binding: tuple[tuple[str, object], ...] | None = None
    sequence: int | None = None
    event_ordinal: int | None = None


@dataclass(frozen=True)
class ShortcutEntry:
    name: EntryName
    allocation: str


@dataclass(frozen=True)
class SettingsView:
    trigger: str
    enabled: bool = True

    def __post_init__(self):
        if self.trigger not in {"Ctrl+y", "Ctrl+F10"} or type(self.enabled) is not bool:
            raise ValueError("shortcut settings require a declared binding presentation")


class ShortcutFixtures(Protocol):

    def launch_terminal(self, request: PortalRequest, *, deadline: Deadline) -> ShortcutClient: ...
    def state(self, client: ShortcutClient) -> ShortcutState: ...
    def assert_terminal_owner(self, terminal: WindowRef, expected_parent: int,
                              *, deadline: Deadline) -> None: ...
    def configure(self, client: ShortcutClient, view: SettingsView, *, deadline: Deadline) -> WindowRef: ...
    def close(self, client: ShortcutClient, *, deadline: Deadline) -> None: ...
    def prepare_entries(self) -> tuple[ShortcutEntry, ...]: ...
    def launch_entry(self, entry: ShortcutEntry, *, deadline: Deadline) -> ShortcutClient: ...
    def remove_entries(self, entries: tuple[ShortcutEntry, ...]) -> None: ...
    def capture(self, artifact: ShortcutArtifact) -> None: ...


class ShortcutFixtureBackend(ShortcutFixtures, Protocol):
    """Runner-only adapter; ordinary code cannot construct or import a binding.

    Its state source is registered under a unique fixture allocation, retained
    application/process lifetime and guest epoch. The producer publishes that
    allocation, its actual public session/request and monotonically sequenced
    signal and command histories. Command completion names its one-use nonce.
    """


class _BoundShortcutFixtures:
    __slots__ = ("__backend",)

    def __init__(self, backend: ShortcutFixtureBackend):
        self.__backend = backend

    def launch_terminal(self, request, *, deadline):
        if type(request) is not PortalRequest:
            raise TypeError("terminal launch requires a PortalRequest")
        return self.__backend.launch_terminal(request, deadline=deadline)

    def state(self, client):
        self._client(client)
        return self.__backend.state(client)

    def assert_terminal_owner(self, terminal, expected_parent, *, deadline):
        if type(terminal) is not WindowRef or type(expected_parent) is not int or expected_parent <= 0:
            raise TypeError("typing continuity requires an owned terminal and positive parent PID")
        return self.__backend.assert_terminal_owner(terminal, expected_parent, deadline=deadline)

    def configure(self, client, view, *, deadline):
        self._client(client)
        if type(view) is not SettingsView:
            raise TypeError("settings readiness requires its expected binding presentation")
        return self.__backend.configure(client, view, deadline=deadline)

    def close(self, client, *, deadline):
        self._client(client)
        return self.__backend.close(client, deadline=deadline)

    def prepare_entries(self):
        return self.__backend.prepare_entries()

    def launch_entry(self, entry, *, deadline):
        if type(entry) is not ShortcutEntry:
            raise TypeError("menu launch requires an allocated shortcut entry")
        return self.__backend.launch_entry(entry, deadline=deadline)

    def remove_entries(self, entries):
        if type(entries) is not tuple or any(type(entry) is not ShortcutEntry for entry in entries):
            raise TypeError("cleanup requires the exact allocated shortcut entries")
        return self.__backend.remove_entries(entries)

    def capture(self, artifact):
        if type(artifact) is not ShortcutArtifact:
            raise TypeError("capture requires a declared shortcut artifact")
        return self.__backend.capture(artifact)

    @staticmethod
    def _client(client):
        if type(client) is not ShortcutClient:
            raise TypeError("the fixture requires an owned shortcut client")
        client.receiver.token.check()


def bind_shortcut_fixtures(backend: ShortcutFixtureBackend) -> ShortcutFixtures:
    """Private runner entry; never import this factory from a scenario module."""
    return _BoundShortcutFixtures(backend)
