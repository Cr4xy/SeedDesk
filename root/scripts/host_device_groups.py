"""The audio/render groups SeedDesk's host setup adds the desktop account to.

Package assembly reads them to describe the setup step; root setup's own
device_groups.py adds the membership and keeps its record.
"""
from __future__ import annotations

import grp
import os
import pwd

GROUPS = ("audio", "render")


def host_group(name: str):
    try:
        return grp.getgrnam(name)
    except KeyError as error:
        raise ValueError(f"The host has no {name} group. Create it with sudo groupadd --system {name}, then rerun the host dependency installer and reboot. If groups come from a directory, create it there instead.") from error


def missing(user: str) -> tuple[str, ...]:
    account = pwd.getpwnam(user)
    groups = os.getgrouplist(user, account.pw_gid)
    return tuple(name for name in GROUPS if host_group(name).gr_gid not in groups)
