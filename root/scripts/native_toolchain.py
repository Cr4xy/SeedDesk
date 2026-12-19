#!/usr/bin/env python3
"""The installed identity of the native toolchain a cached native build used.

A build SeedDesk keeps outside the job gate's proofs — such as the
account-built root spawner (`root/scripts/host_spawner.py`) — is reused only
while the host still has the compiler, linker and libraries that produced it. This answers which those
are, as installed versions of the packages the host's profile maps a list of
neutral needs to, so the same needs name `gcc-13-x86-64-linux-gnu` on Ubuntu
and `gcc` on Arch. A need with alternatives is answered by every alternative,
so whichever one is installed is in the identity; a package that is not
installed is answered as `None` rather than left out; and a profile gap or a
package database that cannot be read raises instead of answering less.
"""

from __future__ import annotations

# fixture-dependency: root/config/host-requirements.json

import os
from pathlib import Path
import sys
from typing import Sequence

sys.path.insert(0, os.path.dirname(os.path.abspath(__file__)))
import host_requirements  # noqa: E402

#: The needs whose packages compile and link native code: the C compiler and
#: its target driver, preprocessor and runtime library, the linker and
#: archiver, and the C library with its headers and start files. The Rust
#: compiler links through them too.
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
    name on this host, read from `root`'s `root/config/host-requirements.json`."""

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
