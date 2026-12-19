#!/usr/bin/env python3
"""Measure allocated private Cargo bytes separately from linked library objects.

Read-only: never follows directories or counts a shared library as private disk.
Hard links are counted once across the complete requested target. These are
filesystem allocation measurements, not apparent sizes or total-chat estimates.
"""
from __future__ import annotations

import argparse
from collections import Counter
import json
import os
from pathlib import Path
import stat


def measure(target: Path) -> dict:
    target = target.resolve(strict=True)
    if not target.is_dir():
        raise ValueError("the Cargo target must be a directory")
    inodes: dict[tuple[int, int], tuple[str, os.stat_result]] = {}
    names: Counter = Counter()
    shared: dict[tuple[int, int], int] = {}
    linked_libraries = 0
    stack = [target]
    while stack:
        directory = stack.pop()
        for path in sorted(directory.iterdir()):
            info = path.lstat()
            parts = path.relative_to(target).parts
            profile = next((part for part in parts if part in {"debug", "release"}), "other")
            if "incremental" in parts:
                category = "incremental"
            elif "build" in parts:
                build_index = parts.index("build")
                in_cargo_unit_out = (
                    len(parts) >= build_index + 5
                    and parts[build_index + 3] == "out"
                    and not (target / Path(*parts[: build_index + 3]) / "run").is_dir()
                    and not path.name.startswith("build_script_")
                )
                if in_cargo_unit_out and path.suffix in {".rlib", ".rmeta", ".so", ".a"}:
                    category = "libraries"
                elif in_cargo_unit_out and stat.S_ISREG(info.st_mode) and info.st_mode & 0o111:
                    category = "executables"
                elif len(parts) >= build_index + 4 and parts[build_index + 3] == "fingerprint":
                    category = "other"
                else:
                    category = "build_scripts"
            elif path.suffix in {".rlib", ".rmeta", ".so", ".a"}:
                category = "libraries"
            elif stat.S_ISREG(info.st_mode) and info.st_mode & 0o111:
                category = "executables"
            else:
                category = "other"
            key = (info.st_dev, info.st_ino)
            names[key] += 1
            inodes.setdefault(key, (f"{profile}/{category}", info))
            if stat.S_ISDIR(info.st_mode):
                stack.append(path)
            elif stat.S_ISLNK(info.st_mode) and path.suffix in {".rlib", ".rmeta", ".so"}:
                backing = path.stat()
                if stat.S_ISREG(backing.st_mode) and not path.resolve().is_relative_to(target):
                    linked_libraries += 1
                    shared[(backing.st_dev, backing.st_ino)] = backing.st_blocks * 512
    private: Counter = Counter()
    externally_hardlinked = 0
    for key, (category, info) in inodes.items():
        allocated = info.st_blocks * 512
        private[category] += allocated
        if stat.S_ISREG(info.st_mode) and info.st_nlink > names[key]:
            externally_hardlinked += allocated
    return {
        "target": str(target),
        "allocated_private_bytes": sum(private.values()),
        "private_by_profile_and_kind": dict(sorted(private.items())),
        "private_bytes_also_hardlinked_outside_target": externally_hardlinked,
        "referenced_shared_library_bytes": sum(shared.values()),
        "unique_shared_library_objects": len(shared),
        "shared_library_links": linked_libraries,
        "allocation_unit": "st_blocks * 512; each device/inode counted once",
    }


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("target", type=Path)
    args = parser.parse_args()
    print(json.dumps(measure(args.target), indent=2, sort_keys=True))


if __name__ == "__main__":
    main()
