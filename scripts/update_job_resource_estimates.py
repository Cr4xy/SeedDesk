#!/usr/bin/env python3
"""
Refreshes fallback `estimated_ram_mib`/`estimated_disk_mib` (excluded from proof keys; superseded by
any history, used with +50% margin only on cold machines so jobs parallelize).
Skips runs above the job's `memory_mib` ceiling (default 16 GiB), since runs measure RAM+swap
together and exceeding the RAM ceiling means swapping rather than real demand.
"""

from __future__ import annotations

import argparse
import csv
import json
import math
import os
from pathlib import Path
import re
import subprocess
import sys
from typing import Callable

SCRIPTS = Path(__file__).resolve().parent
if os.fspath(SCRIPTS) not in sys.path:
    sys.path.insert(0, os.fspath(SCRIPTS))

import atomic_file  # noqa: E402
import sdscheduler_client  # noqa: E402
from test_job_model import (  # noqa: E402
    ASSET_TEMPLATE_FIELD,
    DEFINITIONS_FILE,
    ESTIMATED_DISK_FIELD,
    ESTIMATED_RAM_FIELD,
    TEMPLATE_FIELD,
    app_definition_files,
    job_memory_ceiling,
)

MIB = 1024 * 1024
MAX_ESTIMATE_MIB = 1_048_576
INTERRUPTED_MARKER = "#interrupted"


def default_history_dir(root: Path) -> Path:
    common = subprocess.run(
        ["git", "-C", os.fspath(root), "rev-parse", "--path-format=absolute", "--git-common-dir"],
        check=True,
        capture_output=True,
        text=True,
    ).stdout.strip()
    return Path(common) / "seeddesk" / "sdscheduler" / "history"


def _declared_ceiling(entry: dict) -> int:
    try:
        return job_memory_ceiling(entry.get("memory_mib"))
    except ValueError:
        return job_memory_ceiling()


def job_memory_ceilings(root: Path) -> Callable[[str], int]:
    """Each job's memory ceiling, by job ID, as SDScheduler holds the job to it: its definition's `memory_mib` (a
    root job, a matching app or asset template, or a built-in app's own job), else the standing ceiling."""
    exact: dict[str, int] = {}
    templates: list[tuple[re.Pattern[str], int]] = []
    root_doc = json.loads((root / DEFINITIONS_FILE).read_text(encoding="utf-8"))
    for job in root_doc.get("jobs", []):
        if isinstance(job, dict) and isinstance(job.get("id"), str):
            exact[job["id"]] = _declared_ceiling(job)
    for template_key in (TEMPLATE_FIELD, ASSET_TEMPLATE_FIELD):
        for entry in root_doc.get(template_key, []):
            if isinstance(entry, dict) and isinstance(entry.get("id"), str):
                templates.append((_template_regex(entry["id"]), _declared_ceiling(entry)))
    for rel_path, app_path in sorted(app_definition_files(root).items()):
        if not rel_path.startswith("apps/"):
            continue
        for job in json.loads(app_path.read_text(encoding="utf-8")).get("jobs", []):
            if isinstance(job, dict) and isinstance(job.get("id"), str):
                exact[job["id"]] = _declared_ceiling(job)

    def ceiling(job_id: str) -> int:
        if job_id in exact:
            return exact[job_id]
        for matcher, bytes_ in templates:
            if matcher.fullmatch(job_id):
                return bytes_
        return job_memory_ceiling()

    return ceiling


def _parse_int(value: str) -> int | None:
    text = value.strip()
    if not text:
        return None
    try:
        parsed = int(text)
    except ValueError:
        return None
    return parsed if parsed >= 0 else None


def read_history_peaks(
    history_dir: Path,
    ceiling: Callable[[str], int] = lambda _job_id: job_memory_ceiling(),
) -> dict[str, tuple[int, int]]:
    """Aggregates peak RAM (MiB, >= 1) and disk (MiB, >= 0) per job from SDScheduler CSVs, mirroring
    SDScheduler: dirty runs are used only if no clean measurement exists, and RAM peaks above
    `ceiling(job_id)` are ignored.
    """
    if not history_dir.is_dir():
        raise FileNotFoundError(f"SDScheduler history directory not found: {history_dir}")

    # job_id -> (clean_ram_bytes, clean_disk_bytes, dirty_ram_bytes, dirty_disk_bytes)
    raw: dict[str, list[int | None]] = {}
    for runner_dir in sorted(history_dir.iterdir()):
        if not runner_dir.is_dir():
            continue
        for csv_path in sorted(runner_dir.glob("*.csv")):
            if not csv_path.is_file():
                continue
            job_id = csv_path.stem
            try:
                with csv_path.open("r", encoding="utf-8", newline="") as stream:
                    reader = csv.reader(stream)
                    header = next(reader, None)
                    if not header or not header[0].startswith("timestamp_ms"):
                        continue
                    for row in reader:
                        if len(row) < 7 or row[-1].endswith(INTERRUPTED_MARKER):
                            continue
                        ram_bytes = _parse_int(row[2])
                        disk_bytes = _parse_int(row[4])
                        if ram_bytes is not None and ram_bytes > ceiling(job_id):
                            print(
                                f"Ignoring {job_id}'s memory peak of {ram_bytes} bytes in "
                                f"{runner_dir.name}/{csv_path.name}: it lies above the job's "
                                f"{ceiling(job_id) // MIB} MiB memory ceiling.",
                                file=sys.stderr,
                            )
                            ram_bytes = None
                        if ram_bytes is None and disk_bytes is None:
                            continue
                        dirty = len(row) >= 8 and row[7].strip() in ("dirty", "1")
                        bucket = raw.setdefault(job_id, [None, None, None, None])
                        ram_idx = 2 if dirty else 0
                        disk_idx = 3 if dirty else 1
                        if ram_bytes is not None:
                            prev = bucket[ram_idx]
                            bucket[ram_idx] = ram_bytes if prev is None else max(prev, ram_bytes)
                        if disk_bytes is not None:
                            prev = bucket[disk_idx]
                            bucket[disk_idx] = disk_bytes if prev is None else max(prev, disk_bytes)
            except OSError:
                continue

    estimates: dict[str, tuple[int, int]] = {}
    for job_id, (clean_ram, clean_disk, dirty_ram, dirty_disk) in raw.items():
        ram_bytes = clean_ram if clean_ram is not None else dirty_ram
        disk_bytes = clean_disk if clean_disk is not None else dirty_disk
        if ram_bytes is None:
            continue
        ram_mib = min(MAX_ESTIMATE_MIB, max(1, math.ceil(ram_bytes / MIB)))
        disk_mib = min(MAX_ESTIMATE_MIB, math.ceil((disk_bytes or 0) / MIB))
        estimates[job_id] = (ram_mib, disk_mib)
    return estimates


def read_ipc_history_peaks(root: Path) -> dict[str, tuple[int, int]] | None:
    """Queries clean-preferred RAM/disk peaks from SDScheduler's `HistoryStore`; returns `None` if
    SDScheduler is not running or lacks `job-stats` so callers fall back to offline CSV scanning.
    """
    try:
        reply = sdscheduler_client.job_stats(root=root, auto_start=False)
    except sdscheduler_client.SchedulerError:
        return None
    jobs = reply.get("jobs")
    if not isinstance(jobs, dict):
        return None
    estimates: dict[str, tuple[int, int]] = {}
    for job_id, entry in jobs.items():
        if not isinstance(job_id, str) or not isinstance(entry, dict):
            continue
        ram_bytes = entry.get("estimate_ram_peak_bytes")
        disk_bytes = entry.get("estimate_disk_peak_bytes")
        if not isinstance(ram_bytes, int) or isinstance(ram_bytes, bool) or ram_bytes < 0:
            continue
        disk_val = (
            disk_bytes
            if isinstance(disk_bytes, int) and not isinstance(disk_bytes, bool) and disk_bytes >= 0
            else 0
        )
        ram_mib = min(MAX_ESTIMATE_MIB, max(1, math.ceil(ram_bytes / MIB)))
        disk_mib = min(MAX_ESTIMATE_MIB, math.ceil(disk_val / MIB))
        estimates[job_id] = (ram_mib, disk_mib)
    return estimates


def _template_regex(pattern: str) -> re.Pattern[str]:
    parts = re.split(r"(\{[a-z0-9_]+\})", pattern)
    regex = "".join(".*" if part.startswith("{") and part.endswith("}") else re.escape(part) for part in parts)
    return re.compile(rf"\A{regex}\Z")


def _apply_estimates_to_entry(entry: dict, ram_mib: int, disk_mib: int) -> bool:
    changed = (
        entry.get(ESTIMATED_RAM_FIELD) != ram_mib
        or entry.get(ESTIMATED_DISK_FIELD) != disk_mib
    )
    entry[ESTIMATED_RAM_FIELD] = ram_mib
    entry[ESTIMATED_DISK_FIELD] = disk_mib
    return changed


def update_definitions(
    root: Path,
    estimates: dict[str, tuple[int, int]],
    *,
    write: bool = True,
) -> dict[str, int]:
    stats = {
        "files_changed": 0,
        "root_jobs_updated": 0,
        "templates_updated": 0,
        "app_jobs_updated": 0,
        "root_jobs_missing": 0,
    }

    root_path = root / DEFINITIONS_FILE
    root_doc = json.loads(root_path.read_text(encoding="utf-8"))
    root_changed = False

    for job in root_doc.get("jobs", []):
        job_id = job.get("id")
        if not isinstance(job_id, str):
            continue
        est = estimates.get(job_id)
        if est is None:
            stats["root_jobs_missing"] += 1
            continue
        if _apply_estimates_to_entry(job, est[0], est[1]):
            root_changed = True
            stats["root_jobs_updated"] += 1

    for template_key in (TEMPLATE_FIELD, ASSET_TEMPLATE_FIELD):
        for entry in root_doc.get(template_key, []):
            pattern = entry.get("id")
            if not isinstance(pattern, str):
                continue
            matcher = _template_regex(pattern)
            matches = [vals for jid, vals in estimates.items() if matcher.fullmatch(jid)]
            if not matches:
                continue
            ram_mib = max(m[0] for m in matches)
            disk_mib = max(m[1] for m in matches)
            if _apply_estimates_to_entry(entry, ram_mib, disk_mib):
                root_changed = True
                stats["templates_updated"] += 1

    if root_changed:
        stats["files_changed"] += 1
        if write:
            atomic_file.write_text(
                root_path,
                json.dumps(root_doc, indent=2) + "\n",
                encoding="utf-8",
            )

    for rel_path, app_path in sorted(app_definition_files(root).items()):
        if not rel_path.startswith("apps/"):
            continue
        app_doc = json.loads(app_path.read_text(encoding="utf-8"))
        app_changed = False
        for job in app_doc.get("jobs", []):
            job_id = job.get("id")
            if isinstance(job_id, str) and job_id in estimates:
                ram_mib, disk_mib = estimates[job_id]
                if _apply_estimates_to_entry(job, ram_mib, disk_mib):
                    app_changed = True
                    stats["app_jobs_updated"] += 1
        if app_changed:
            stats["files_changed"] += 1
            if write:
                atomic_file.write_text(
                    app_path,
                    json.dumps(app_doc, indent=2) + "\n",
                    encoding="utf-8",
                )

    return stats


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(
        description="Update fallback estimated_ram_mib and estimated_disk_mib in TestJobDefinitions.json "
                    "from local SDScheduler CSV history."
    )
    parser.add_argument("--root", type=Path, default=Path("."), help="Repository checkout root (default: .)")
    parser.add_argument(
        "--history-dir",
        type=Path,
        default=None,
        help="SDScheduler history directory (default: <git-common-dir>/seeddesk/sdscheduler/history)",
    )
    mode = parser.add_mutually_exclusive_group()
    mode.add_argument("--check", action="store_true", help="Exit with status 1 if any definition would change")
    mode.add_argument("--dry-run", action="store_true", help="Report planned updates without modifying files")
    args = parser.parse_args(argv)

    root = args.root.resolve()
    ceiling = job_memory_ceilings(root)
    source_desc: str
    if args.history_dir is not None:
        history_dir = args.history_dir.resolve()
        estimates = read_history_peaks(history_dir, ceiling)
        source_desc = os.fspath(history_dir)
    else:
        ipc_estimates = read_ipc_history_peaks(root)
        if ipc_estimates is not None:
            above = sorted(
                job_id for job_id, (ram_mib, _disk) in ipc_estimates.items() if ram_mib * MIB > ceiling(job_id)
            )
            if above:
                # An SDScheduler started before it passed over such runs still holds them in its estimate.
                print(
                    f"SDScheduler's estimate for {', '.join(above)} lies above the job's memory ceiling; "
                    "reading the history files instead.",
                    file=sys.stderr,
                )
                ipc_estimates = None
        if ipc_estimates is not None:
            estimates = ipc_estimates
            source_desc = "SDScheduler HistoryStore IPC"
        else:
            history_dir = default_history_dir(root)
            estimates = read_history_peaks(history_dir, ceiling)
            source_desc = os.fspath(history_dir)
    stats = update_definitions(root, estimates, write=not (args.check or args.dry_run))

    action = "Would update" if (args.check or args.dry_run) else "Updated"
    print(
        f"{action} fallback resource estimates from {source_desc} ({len(estimates)} jobs in history): "
        f"{stats['root_jobs_updated']} root job(s), {stats['templates_updated']} template entry/entries, "
        f"{stats['app_jobs_updated']} custom app job(s) across {stats['files_changed']} file(s) "
        f"({stats['root_jobs_missing']} root job(s) without history)."
    )
    if args.check and stats["files_changed"] > 0:
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
