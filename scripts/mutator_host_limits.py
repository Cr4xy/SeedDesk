#!/usr/bin/env python3
"""Prepare a persistent host capacity configuration without requiring root.

The caller reviews the resulting regular file, installs it as root-owned
/etc/sysctl.d/90-seeddesk-mutator.conf, then applies it with sysctl --load.
Only these fixed kernel controls are emitted. Existing larger limits and an
unlimited pipe allowance are preserved. The limits allocate no capacity up
front and introduce no scheduler or cross-chat queue.
"""

from __future__ import annotations

import argparse
from pathlib import Path
import sys

# A fleet of chats can each run many test fixtures, file monitors and process
# pipes. The historical 128 instances and 64 MiB pipe allowance were per UID,
# so otherwise independent gates exhausted each other and the desktop.
MINIMUMS = {
    "fs.inotify.max_user_instances": 16_384,
    "fs.inotify.max_user_watches": 1_048_576,
    # Pages, not bytes: 1 GiB on a host with 4 KiB pages, allocated only on use.
    "fs.pipe-user-pages-soft": 262_144,
}


def configuration_heading() -> tuple[str, ...]:
    """The comment lines the file starts with, which a server's setup writes too."""
    return (
        "# SeedDesk parallel Mutator capacity; no resources are preallocated.",
        "# Prepared from live settings; preserve any larger administrator limit.",
    )


def configuration(proc_sys: Path = Path("/proc/sys")) -> str:
    lines = list(configuration_heading())
    for key, minimum in MINIMUMS.items():
        current = int((proc_sys / key.replace(".", "/")).read_text().strip())
        if current < 0:
            raise ValueError(f"invalid negative kernel limit for {key}")
        desired = 0 if key == "fs.pipe-user-pages-soft" and current == 0 else max(current, minimum)
        lines.append(f"{key} = {desired}")
    return "\n".join(lines) + "\n"


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.parse_args()
    try:
        print(configuration(), end="")
    except (OSError, ValueError) as error:
        print(f"Cannot prepare Mutator host limits: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
