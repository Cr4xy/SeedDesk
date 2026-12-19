#!/usr/bin/env python3
"""
Installed toolchain package versions used as cache-reuse identity by scripts/xwayland_server.py and
scripts/host_spawner.py, mapped from neutral needs via the host profile (e.g.
gcc-13-x86-64-linux-gnu on Ubuntu, gcc on Arch).
Includes every alternative (None if uninstalled) and raises on profile gaps or unreadable package
databases instead of returning partial data.
"""

from __future__ import annotations

# fixture-dependency: config/host-requirements.json

import os
from pathlib import Path
import sys
from typing import Sequence

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import host_requirements  # noqa: E402

#: Toolchain needs covering the C compiler/driver/preprocessor/runtime, linker, archiver, and C
#: library/headers/start files.
#: The Rust compiler links through these too.
C_TOOLCHAIN_NEEDS: tuple[str, ...] = (
    "c-compiler",
    "c-compiler-target",
    "c-preprocessor",
    "c-compiler-runtime",
    "binary-tools",
    "binary-tools-target",
    "c-library-headers",
    "c-library",
)


def installed_identity(root: Path, needs: Sequence[str], *,
                       requirements: host_requirements.Requirements | None = None) -> dict[str, object]:
    """The host profile and the installed version of every package `needs`
    name on this host, read from `root`'s `config/host-requirements.json`."""

    if requirements is None:
        requirements = host_requirements.load(root)
    names: list[str] = []
    for need in needs:
        package = next((package for package in requirements.packages if package.need_id == need), None)
        if package is None:
            raise host_requirements.RequirementsError(
                f"host profile {requirements.profile_id} has no need {need}")
        if package.gap is not None:
            raise host_requirements.RequirementsError(f"host need {need} is unavailable: {package.gap}")
        if package.not_applicable is None:
            names.extend((package.name, *package.alternatives))
    names = list(dict.fromkeys(names))
    versions = host_requirements.BACKENDS[requirements.backend].environment_versions(names) if names else ()
    return {"profile": requirements.profile_id, "packages": {name: version for name, version in versions}}
