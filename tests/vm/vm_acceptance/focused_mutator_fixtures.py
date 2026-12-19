"""Boundary-clean data module for focused-Mutator: constants mirror desktop config in lower layers,
and the scenario test asserts parity so copies cannot drift. Must not reach a guest, command runner,
input transport, or predicate callback.
"""
from __future__ import annotations

from dataclasses import dataclass
from enum import Enum
from typing import Protocol
from .account_launch import launch_in_parallel


# Host-session strings, copied from the configuration the broker layers own so a
# boundary-clean body can read them. `test_focused_mutator_scenario` asserts each
# equals its authoritative source.
HOST_DESKTOP_TTY = "tty6"
HOST_DESKTOP_SWITCH_KEY = "ctrl-alt-f6"
HOST_DESKTOP_ACTIVE_COMMAND = 'test "$(cat /sys/class/tty/tty0/active)" = tty6'
HOST_DESKTOP_STOP_MESSAGE = (
    "SeedDesk's login ended; its console opener returns to the parallel host session, "
    "or the display manager shows its login screen."
)
TRUSTED_CONTROLLER_PATH = "/var/lib/seeddesk/maintenance/seeddeskctl"
GUEST_X_SERVER = "/opt/seeddesk/Xwayland"
DEFAULT_PROJECT_ROOT = "/home/seedtest/SeedDesk"

SMOKE_MESSAGE = "Smoke"
FIRST_CHAT_ID = 1


def application_arguments(desktop: str, application_ids: tuple[str, ...]) -> str:
    """Build --application id=artifact flags for fixed /opt/seeddesk/seeddesk-<id> siblings
    (unquoted safe paths); scenario test proves parity with the shared launch helper.
    """
    return " ".join(
        f"--application {identifier}="
        f"{desktop.replace('seeddesk-desktop', 'seeddesk-' + identifier)}"
        for identifier in application_ids
    )


def launch_command(
    controller: str,
    compositor: str,
    desktop: str,
    application_ids: tuple[str, ...],
    *,
    project_root: str = DEFAULT_PROJECT_ROOT,
) -> str:
    """Boundary-clean reimplementation of the shared launch builder restricted to the normal bundle
    with no fault and safe sibling artifacts.
    """
    applications = application_arguments(desktop, application_ids)
    catalog = desktop.replace("seeddesk-desktop", "seeddesk-app-catalog")
    renderer = desktop.replace("seeddesk-desktop", "seeddesk-renderer")
    command = (
        f"{controller} launch --compositor {compositor} --controller {controller} "
        f"--desktop {desktop} --renderer {renderer} --xwayland {GUEST_X_SERVER} {applications} "
        f"--project-root {project_root} "
        f'--expected-build-id "$({catalog} --seeddesk-build-id)"'
    )
    return launch_in_parallel(command, project_root=project_root)


class FocusedMutatorExperiment(Enum):
    """Raw sendkey/pointer steps required because the Mutator window publishes no semantic control
    IDs; outcomes are proved via journal strings under the experiment grant, never fixture read
    transport.
    """

    INTERACTIVE_EXCHANGE = "interactive-exchange"
    OPEN_WINDOW = "open-window"
    OPTIONAL_PROVIDER_SETUP = "optional-provider-setup"
    START_CHAT = "start-chat"
    FIRST_CODEX_TURN = "first-codex-turn"
    OPEN_WORKTREE_EXPLORER = "open-worktree-explorer"
    PROVIDER_ACTIVITY = "provider-activity"
    RETURN_TO_LAUNCH_VT = "return-to-launch-vt"
    OPEN_FAULT_BUNDLE_MUTATOR = "open-fault-bundle-mutator"


@dataclass(frozen=True)
class OpenWindow:
    """Open the Mutator with Super+A."""


@dataclass(frozen=True)
class StartChat:
    journal: str
    #: The backend whose chat model the layer's configuration names, read
    #: from `src/agent_models.json` where this data module cannot reach.
    backend: str
    chat_id: int
    prove_deferred: bool = True


@dataclass(frozen=True)
class FirstCodexTurn:
    journal: str
    chat_id: int
    text: str
    opened: object
    #: Whether to prove the streamed and finished answers on screendumps. The
    #: conversation leaves the drawn bubbles to the Mutator's headless tests;
    #: the opt-in stress run still draws what it measures.
    frames: bool


@dataclass(frozen=True)
class WithJournal:

    journal: str


@dataclass(frozen=True)
class ProviderActivity:
    journal: str
    stress_transcript: bool


@dataclass(frozen=True)
class NoParameters:
    """A step that reads only the live session it is granted."""


class FocusedMutatorFixtures(Protocol):
    """Reads and session lifecycle only: no key or mouse input, no callbacks."""

    def remove_providers(self, *, deadline) -> None: ...
    def launch_session(self, *, project_root, deadline) -> None: ...
    def settle_bar(self, *, deadline) -> object: ...
    def settle_changed(self, previous, tag, *, deadline) -> object: ...
    def verify_process_roles(self, *, deadline) -> None: ...
    def first_session(self, *, deadline) -> object: ...
    def recovered_session(self, *, deadline) -> object: ...
    def await_first_session_retired(self, processes, *, deadline) -> None: ...
    def stop_session(self, *, deadline) -> None: ...
    def await_session_retired(self, processes, *, deadline) -> None: ...
