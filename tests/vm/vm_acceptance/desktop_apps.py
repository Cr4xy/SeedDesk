from __future__ import annotations

import re
import shlex
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from .guest import Guest

from .core import require
from .visual_constants import SEEDTERM_PROCESS_PATTERN


def verify_the_desktop_application_environment(
    guest: Guest, desktop_uid: str, *, environment_values: dict[str, str] | None = None,
) -> None:
    """Prove a launched SeedTerm receives SeedDesk's session env and dark-scheme portal reply over
    its own D-Bus socket, exercising the desktop bus config, generation service link, and portal
    activation chain.
    """
    if environment_values is None:
        environment = guest.ssh(
            f"tr '\\0' '\\n' < /proc/$(pgrep -u seedtest -f '{SEEDTERM_PROCESS_PATTERN}' | head -1)/environ",
            check=False,
        ).stdout
        values = dict(line.split("=", 1) for line in environment.splitlines() if "=" in line)
    else:
        values = environment_values
    require(
        "GTK_THEME" not in values,
        f"the terminal forces GTK_THEME={values.get('GTK_THEME')!r}, suppressing libadwaita appearance",
        "deliver the theme through the private Settings portal and XSETTINGS",
        f"cat /proc/$(pgrep -f '{SEEDTERM_PROCESS_PATTERN}')/environ | tr '\\0' '\\n'",
    )
    # The guest does not install Brave. Reading SeedTerm proves what a command
    # typed in its shell inherits without making a browser
    # package part of this VM's contract.
    require(
        values.get("XDG_SESSION_TYPE") == "wayland",
        f"the terminal was started with XDG_SESSION_TYPE={values.get('XDG_SESSION_TYPE')!r}, "
        "so its descendants can select the wrong display backend",
        "state the Wayland session type in every registered application's environment",
        f"cat /proc/$(pgrep -f '{SEEDTERM_PROCESS_PATTERN}')/environ | tr '\\0' '\\n'",
    )
    for name in ("XDG_CURRENT_DESKTOP", "XDG_SESSION_DESKTOP", "DESKTOP_SESSION"):
        require(
            values.get(name) == "SeedDesk",
            f"the terminal was started with {name}={values.get(name)!r}, so desktop-specific "
            "integration can select a different implementation",
            f"state SeedDesk's canonical identity in {name} for the login session and every application",
            f"cat /proc/$(pgrep -f '{SEEDTERM_PROCESS_PATTERN}')/environ | tr '\\0' '\\n'",
        )
    require(
        values.get("GNOME_DESKTOP_SESSION_ID") == "SeedDesk",
        "the terminal did not receive SeedDesk's xdg-utils compatibility marker",
        "select the GIO file-opening route without changing the canonical XDG desktop identity",
        f"cat /proc/$(pgrep -f '{SEEDTERM_PROCESS_PATTERN}')/environ | tr '\\0' '\\n'",
    )

    bus_directory = f"/run/user/{desktop_uid}/seeddesk/bus"
    sockets = guest.ssh(f"sudo ls {bus_directory}", check=False).stdout.split()
    require(
        sockets != [],
        "the launched program's session bus opened no socket to ask the portal over",
        "pass the desktop's bus configuration to the session bus holder in front of every launched program",
        f"ls -l {bus_directory}",
    )
    # Every bus in that directory, because each one belongs to a program of its
    # own and the answer must not depend on which. A socket a program has
    # already left behind refuses the connection and answers nothing at all;
    # what must never happen is a bus that answers something other than dark.
    call = (
        "call org.freedesktop.portal.Desktop /org/freedesktop/portal/desktop"
        " org.freedesktop.portal.Settings ReadOne ss"
        " org.freedesktop.appearance color-scheme"
    )
    if environment_values is not None:
        address = values.get("DBUS_SESSION_BUS_ADDRESS", "")
        require(
            address.startswith(f"unix:path={bus_directory}/"),
            "the original terminal did not inherit its own private session bus",
            "retain the bus address from the exact menu-launched terminal",
            f"ls -l {bus_directory}",
        )
        asked = guest.ssh(
            f"sudo -u seedtest busctl --address={shlex.quote(address)} {call}",
            check=False,
        )
        require(
            asked.returncode == 0 and asked.stdout.split() == ["v", "u", "1"],
            "the original terminal's private bus did not answer the appearance question",
            "activate the generation portal on the retained terminal's exact bus",
            f"ls -l {bus_directory}",
        )
    answers = {}
    unreachable = {}
    for bus_socket in sockets:
        address = f"unix:path={bus_directory}/{bus_socket}"
        asked = guest.ssh(
            f"sudo -u seedtest busctl --address={shlex.quote(address)} {call}",
            check=False,
        )
        if asked.returncode == 0:
            answers[bus_socket] = asked.stdout.split()
        else:
            unreachable[bus_socket] = asked.stderr.strip()
    # One is prefer-dark; zero is no preference and two is prefer light. A
    # desktop that answered either of those has told a browser to come up light.
    require(
        answers != {} and all(said == ["v", "u", "1"] for said in answers.values()),
        "programs asking this desktop for its colour scheme were answered "
        f"{answers!r}; the buses that answered nothing at all were {unreachable!r}",
        "serve the appearance portal on every launched program's session bus",
        f"sudo -u seedtest busctl --address=unix:path={bus_directory}/<socket> {call};"
        f" cat /run/user/{desktop_uid}/seeddesk/accepted-services/bus.conf;"
        f" ls -l /run/user/{desktop_uid}/seeddesk/accepted-services/services"
        f" /run/user/{desktop_uid}/seeddesk/accepted-services/portal",
    )


def recorded_x_device_scales(journal: str) -> list[int]:
    return [
        int(scale)
        for scale in re.findall(
            r'"event":"xwayland_started"[^\n]*"device_scale":(\d+)', journal
        )
    ]
