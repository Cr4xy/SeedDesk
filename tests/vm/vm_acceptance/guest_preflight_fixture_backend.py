"""
Finite preflight fixture owner: read-only guest package check owning no processes or files
(retire/restore are no-ops).
Bound to operation_scope so a hung read trips the scenario's stall bound instead of a literal
timeout.
"""
from __future__ import annotations

import shlex
from typing import TYPE_CHECKING

from .core import require
from .guest_recipes import selected_guest_recipe
from .operation import Deadline, operation_scope

if TYPE_CHECKING:
    from .guest import Guest


class GuestPreflightFixtures:

    def __init__(self, guest, bridge, observations):
        self._guest = guest
        self._bridge = bridge
        self._observations = observations

    def verify_terminal_absent(self, *, deadline: Deadline) -> None:
        with operation_scope(deadline, guest=self._guest):
            verify_gnome_terminal_is_absent(self._guest)


    def retire_dependents(self, *, deadline: Deadline) -> None:
        # The preflight starts no process and owns no dependent resource.
        deadline.check("retiring guest preflight fixtures")

    def restore_resources(self, *, deadline: Deadline) -> None:
        # A guest package read mutates nothing, so there is nothing to restore.
        deadline.check("restoring after the guest preflight")


def verify_gnome_terminal_is_absent(guest: Guest) -> None:
    recipe = selected_guest_recipe()
    fixture = recipe.terminal_fixture
    queries = recipe.package_queries
    absent = guest.ssh(
        f"test ! -e {shlex.quote(fixture.executable)} && ! ( {queries.installed(fixture.package)} )",
        check=False,
    )
    require(
        absent.returncode == 0,
        "the VM still has GNOME Terminal installed, so its terminal coverage cannot prove SeedDesk is independent of it",
        f"remove {fixture.package} from the guest package contract and reprovision the image",
        queries.describe(fixture.package) + "; ls -l " + shlex.quote(fixture.executable),
    )
