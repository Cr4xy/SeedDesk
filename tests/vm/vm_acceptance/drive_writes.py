"""Uses QMP query-blockstats because host cgroup counters cannot separate guest vs harness disk I/O;
powered-off or silent QEMU is recorded as unobserved, never zero. Observation-only: appends
content-free vm-runs.jsonl records (handed to scripts/test_job_runner.py) without failing, delaying
past one bounded monitor exchange, or altering outcomes.
"""

from __future__ import annotations

import json
import os
from pathlib import Path
import re

OUTPUT_ENVIRONMENT = "SEEDDESK_JOB_OUTPUT_DIRECTORY"
FILE = "vm-runs.jsonl"
COUNTERS = {
    "rd_bytes": "read_bytes",
    "wr_bytes": "written_bytes",
    "rd_operations": "read_operations",
    "wr_operations": "write_operations",
    "flush_operations": "flush_operations",
}
EXITED = "exited"
UNANSWERED = "unanswered"
MAX_DRIVES = 8
_DRIVE_NAME = re.compile(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,63}\Z")


def drives_from_blockstats(answer: object) -> list[dict] | None:
    """Each drive's counters from a `query-blockstats` reply; None when the
    reply is not one. A drive is named by QEMU's device name, or its node name
    where it has none; a name that is not a plain identifier is left out."""

    if not isinstance(answer, dict) or not isinstance(answer.get("return"), list):
        return None
    drives = []
    for device in answer["return"]:
        if not isinstance(device, dict) or not isinstance(device.get("stats"), dict):
            continue
        name = device.get("device") or device.get("node-name")
        if not isinstance(name, str) or not _DRIVE_NAME.match(name):
            continue
        entry: dict[str, object] = {"drive": name}
        for source, target in COUNTERS.items():
            value = device["stats"].get(source)
            if isinstance(value, int) and not isinstance(value, bool) and value >= 0:
                entry[target] = value
        drives.append(entry)
        if len(drives) >= MAX_DRIVES:
            break
    return drives


def overlay_document(path: Path, placement: str, planned_bytes: int) -> dict:
    """Reports guest overlay placement ("ram" or "disk"), current allocated size (None if
    unreadable), and mode plan (overlay_placement.typical_overlay_bytes). Scheduler adds disk
    overlays to run holdings since their pages sit in file cache, whereas RAM overlays sit in shmem.
    """
    try:
        allocated = path.stat(follow_symlinks=False).st_blocks * 512
    except OSError:
        allocated = None
    return {"placement": placement, "allocated_bytes": allocated, "planned_bytes": planned_bytes}


def run_document(mode: str, cases: tuple[str, ...], incarnation: int,
                 drives: list[dict] | None, unobserved: str | None = None, overlay: dict | None = None) -> dict:
    document: dict[str, object] = {"mode": mode, "cases": list(cases), "incarnation": incarnation,
                                   "drives": drives}
    if drives is None:
        document["unobserved"] = unobserved or UNANSWERED
    if overlay is not None:
        document["overlay"] = overlay
    return document


def record(document: dict, *, work: Path | None = None,
           environment: dict[str, str] | None = None) -> None:

    line = (json.dumps(document, separators=(",", ":")) + "\n").encode()
    environment = os.environ if environment is None else environment
    targets = [] if work is None else [work / FILE]
    output = environment.get(OUTPUT_ENVIRONMENT)
    if output:
        targets.append(Path(output) / FILE)
    for target in targets:
        try:
            descriptor = os.open(target, os.O_WRONLY | os.O_APPEND | os.O_CREAT | os.O_CLOEXEC, 0o644)
        except OSError:
            continue
        try:
            os.write(descriptor, line)
        except OSError:
            pass
        finally:
            os.close(descriptor)


def summary_line(document: dict) -> str:

    drives = document.get("drives")
    if drives is None:
        return (f"{document.get('mode')} VM drive writes (QEMU incarnation {document.get('incarnation')}): "
                f"unobserved ({document.get('unobserved')})")
    parts = []
    for drive in drives:
        parts.append(f"{drive['drive']} wrote {drive.get('written_bytes', '?')} bytes in "
                     f"{drive.get('write_operations', '?')} writes, {drive.get('flush_operations', '?')} flushes")
    return (f"{document.get('mode')} VM drive writes (QEMU incarnation {document.get('incarnation')}): "
            + ("; ".join(parts) if parts else "no drives"))
