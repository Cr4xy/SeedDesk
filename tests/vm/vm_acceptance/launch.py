from __future__ import annotations

import re
import shlex
from typing import TYPE_CHECKING

from .configuration import GUEST_X_SERVER
from .account_launch import launch_in_parallel
from .core import require
from .journal import journal_events, wait_for_journal

if TYPE_CHECKING:
    from .guest import Guest

# The package configures this floor before any desktop starts. The broker
# reports the effective value without writing it; the existing VKMS check
# observes that read-only startup report.
INOTIFY_INSTANCE_LIMIT = "fs.inotify.max_user_instances"
INOTIFY_INSTANCE_LIMIT_FILE = "/proc/sys/fs/inotify/max_user_instances"
INOTIFY_INSTANCE_FLOOR = 1024
# Every record the broker writes about one shared kernel limit. The first two
# are the outcomes a healthy start reports; the last two are warnings a start
# survives, and neither may appear for a limit the guest kernel exposes.
HOST_LIMIT_EVENTS = (
    "host_limit_raised",
    "host_limit_sufficient",
    "host_limit_unreadable",
    "host_limit_below_floor",
)
HOST_LIMIT_DECISION_TIMEOUT_SECONDS = 30.0
_WHOLE_NUMBER = re.compile(r"[0-9]+\Z")

def sibling_generation_artifact(desktop: str, identifier: str) -> str:
    if "seeddesk-desktop" not in desktop:
        raise ValueError(f"desktop artifact path has no SeedDesk stem: {desktop}")
    return desktop.replace("seeddesk-desktop", f"seeddesk-{identifier}")


def generation_application_arguments(
    desktop: str,
    application_ids: tuple[str, ...],
    overrides: dict[str, str] | None = None,
) -> str:
    overrides = overrides or {}
    return " ".join(
        f"--application {identifier}="
        f"{shlex.quote(overrides.get(identifier, sibling_generation_artifact(desktop, identifier)))}"
        for identifier in application_ids
    )


def launch_command(
    controller: str,
    compositor: str,
    desktop: str,
    application_ids: tuple[str, ...],
    fault: str | None = None,
    project_root: str = "/home/seedtest/SeedDesk",
    xwayland: str = GUEST_X_SERVER,
) -> str:
    applications = generation_application_arguments(desktop, application_ids)
    catalog = sibling_generation_artifact(desktop, "app-catalog")
    renderer = sibling_generation_artifact(desktop, "renderer")
    return launch_in_parallel(
        f"{controller} launch --compositor {compositor} --controller {controller} "
        f"--desktop {desktop} --renderer {renderer} --xwayland {xwayland} {applications} --project-root {project_root} "
        f"--expected-build-id \"$({catalog} --seeddesk-build-id)\"",
        fault, project_root=project_root
    )


def inotify_instance_limit(guest: Guest) -> int:
    reading = guest.ssh(f"cat {INOTIFY_INSTANCE_LIMIT_FILE}").stdout.strip()
    require(
        _WHOLE_NUMBER.fullmatch(reading) is not None,
        f"{INOTIFY_INSTANCE_LIMIT} did not read as a whole number: {reading!r}",
        "use the pinned guest kernel, which exposes the inotify limits",
        f"cat {INOTIFY_INSTANCE_LIMIT_FILE}",
    )
    return int(reading)


def host_limit_decisions(journal: str, limit: str) -> list[dict[str, str]]:
    return [
        record
        for event in HOST_LIMIT_EVENTS
        for record in journal_events(journal, event)
        if record.get("limit") == limit
    ]


def verify_the_session_left_enough_inotify_instances(guest: Guest, before: int) -> None:
    """Kernel counts inotify instances per user (stock 128 is shared across desktop, Mutator agents,
    and app gates, failing with misleading EMFILE). Host package raises to >= INOTIFY_INSTANCE_FLOOR
    without lowering an existing higher value, matching one journal decision record.
    """
    after = inotify_instance_limit(guest)
    require(
        after >= INOTIFY_INSTANCE_FLOOR,
        f"{INOTIFY_INSTANCE_LIMIT} is {after} after SeedDesk started, below the"
        f" {INOTIFY_INSTANCE_FLOOR} the host package provides",
        "install SeedDesk's host package and check the"
        f" {INOTIFY_INSTANCE_LIMIT} boot policy",
        f"sysctl {INOTIFY_INSTANCE_LIMIT}; journalctl -t seeddesk | grep host_limit_",
    )
    journal, recorded = wait_for_journal(
        guest,
        "",
        lambda value: bool(host_limit_decisions(value, INOTIFY_INSTANCE_LIMIT)),
        HOST_LIMIT_DECISION_TIMEOUT_SECONDS,
    )
    decisions = host_limit_decisions(journal, INOTIFY_INSTANCE_LIMIT)
    require(
        recorded and bool(decisions),
        f"the broker recorded no decision about {INOTIFY_INSTANCE_LIMIT}",
        "restore the broker's read-only kernel-limit report",
        "journalctl -t seeddesk | grep host_limit_",
    )
    if before < INOTIFY_INSTANCE_FLOOR:
        expected = {
            "event": "host_limit_raised",
            "previous": str(before),
            "floor": str(INOTIFY_INSTANCE_FLOOR),
        }
        require(
            after == INOTIFY_INSTANCE_FLOOR,
            f"{INOTIFY_INSTANCE_LIMIT} was {before} before the launch and reads"
            f" {after} after it; the host package writes exactly {INOTIFY_INSTANCE_FLOOR}",
            "keep the host package applying the exact floor and nothing else",
            f"sysctl {INOTIFY_INSTANCE_LIMIT}",
        )
    else:
        expected = {
            "event": "host_limit_sufficient",
            "current": str(before),
            "floor": str(INOTIFY_INSTANCE_FLOOR),
        }
        require(
            after == before,
            f"{INOTIFY_INSTANCE_LIMIT} was {before} before the launch, at or above"
            f" the floor, and reads {after} after it; a limit that meets the floor"
            " is never changed",
            "keep the host package leaving a reading that meets the floor unchanged",
            f"sysctl {INOTIFY_INSTANCE_LIMIT}",
        )
    require(
        all(
            all(record.get(name) == value for name, value in expected.items())
            for record in decisions
        ),
        f"the broker's record of {INOTIFY_INSTANCE_LIMIT} does not match what the"
        f" guest read: expected {expected}, recorded {decisions}",
        "keep the broker's read-only journal record describing the value it read"
        " and the floor it applied",
        "journalctl -t seeddesk | grep host_limit_",
    )
