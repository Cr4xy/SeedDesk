#!/usr/bin/env python3
"""Report sampled chat allocation peaks; never infer unobserved lifetime maxima."""
from __future__ import annotations

import argparse
import json
import math
import os
from pathlib import Path
import re
import stat
import statistics
import subprocess


def distribution(values: list[int]) -> dict:
    ordered = sorted(values)
    if not ordered:
        return {"chats": 0, "median_bytes": None, "p90_bytes": None, "max_bytes": None}
    return {"chats": len(ordered), "median_bytes": statistics.median(ordered),
            "p90_bytes": ordered[math.ceil(len(ordered) * 0.9) - 1], "max_bytes": ordered[-1]}


def report(directory: Path) -> dict:
    values: list[int] = []
    phases: dict[str, list[int]] = {}
    rejected = 0
    for path in sorted(directory.glob("*.json")):
        if not re.fullmatch(r"[0-9a-f]{32}\.json", path.name):
            continue
        try:
            descriptor = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC)
            with os.fdopen(descriptor, "rb") as source:
                info = os.fstat(source.fileno())
                if not stat.S_ISREG(info.st_mode) or info.st_size > 65536:
                    raise ValueError("invalid summary")
                record = json.loads(source.read(65537))
            if (not isinstance(record, dict) or record.get("schema") != 1
                    or not isinstance(record.get("phases"), dict)):
                raise ValueError("unsupported summary")
            phase_values = {name: peak["allocated_bytes"] for name, peak in record["phases"].items()}
            peak = record["peak"]["allocated_bytes"]
            if any(type(value) is not int or value < 0 for value in [peak, *phase_values.values()]):
                raise ValueError("invalid allocation")
            values.append(peak)
            for name, value in phase_values.items():
                phases.setdefault(name, []).append(value)
        except (OSError, ValueError, KeyError, TypeError):
            rejected += 1
    return {"observed_peaks_only": True,
            "limits": "Sampled allocated blocks; transient peaks may be missed. Per-chat references may share inodes, so do not sum them as physical usage. This retained cohort is not a random sample of all chats.",
            "all": distribution(values),
            "by_phase": {phase: distribution(peaks) for phase, peaks in sorted(phases.items())},
            "unreadable_summaries": rejected}


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--common-git-directory", type=Path)
    arguments = parser.parse_args()
    common = arguments.common_git_directory
    if common is None:
        common = Path(subprocess.check_output(
            ["git", "rev-parse", "--path-format=absolute", "--git-common-dir"], text=True).strip())
    print(json.dumps(report(common / "seeddesk" / "mutator-storage-peaks"), indent=2, sort_keys=True))


if __name__ == "__main__":
    main()
