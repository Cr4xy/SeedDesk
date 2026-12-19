#!/usr/bin/env python3
"""Report application startup waits from the broker's retained performance record."""
from __future__ import annotations

import argparse
import configparser
import hashlib
import json
import math
import os
from pathlib import Path

from frame_stalls import (
    PERFORMANCE_DIRECTORY, boot_unix_seconds, read_json, read_snapshots, table,
)

STAGES = ("window", "process", "ended", "lost")


def entry_key(desktop_id: str) -> str:
    """Match the broker's case-sensitive, declared desktop-entry fingerprint."""
    return "entry." + hashlib.sha256(desktop_id.encode("utf-8")).hexdigest()


def entry_names(environ=None) -> dict[str, str]:
    """Resolve names locally; none of these names enter the performance store."""
    environ = os.environ if environ is None else environ
    home = Path(environ.get("HOME", ""))
    roots = [Path(environ.get("XDG_DATA_HOME") or home / ".local/share")]
    roots += [Path(p) for p in (environ.get("XDG_DATA_DIRS") or "/usr/local/share:/usr/share").split(":") if p]
    roots += [Path(environ.get("XDG_CONFIG_HOME") or home / ".config")]
    roots += [Path(p) for p in (environ.get("XDG_CONFIG_DIRS") or "/etc/xdg").split(":") if p]
    names = {}
    for root in roots:
        if not root.is_absolute():
            continue
        for subdirectory in ("applications", "autostart"):
            directory = root / subdirectory
            for path in sorted(directory.rglob("*.desktop")):
                desktop_id = "-".join(path.relative_to(directory).with_suffix("").parts)
                parser = configparser.ConfigParser(interpolation=None, strict=False)
                try:
                    parser.read_string(path.read_text(encoding="utf-8"))
                    name = parser.get("Desktop Entry", "Name")
                    key = entry_key(desktop_id)
                except (OSError, UnicodeError, configparser.Error):
                    continue
                # Desktop files can contain control characters. They must not
                # escape the report's row or issue terminal control sequences.
                name = "".join(c if c.isprintable() else " " for c in name)[:120]
                names.setdefault(key, name)
    return names


def latest_sessions(snapshots: list[dict], current: dict | None, since: str,
                    boot: float | None) -> list[dict]:
    """Use one cumulative report per session, never sum cumulative snapshots."""
    if not isinstance(current, dict):
        current = None
    latest = {}
    for snapshot in [*snapshots, *([current] if current else [])]:
        if not isinstance(snapshot, dict) or not snapshot.get("run_id"):
            continue
        run = snapshot["run_id"]
        if run not in latest or snapshot.get("sequence", 0) > latest[run].get("sequence", 0):
            latest[run] = snapshot
    selected = sorted(latest.values(), key=lambda s: s.get("captured_unix_seconds", 0))
    if since == "session":
        if current and current.get("run_id") in latest:
            return [latest[current["run_id"]]]
        return selected[-1:]
    if since == "boot":
        if boot is None:
            raise ValueError("Could not determine when this machine booted.")
        selected = [s for s in selected if s.get("captured_unix_seconds", 0) >= boot]
    return selected


def summarize(snapshots: list[dict], names: dict[str, str]) -> dict:
    groups = {}
    refused = 0
    for snapshot in snapshots:
        session = snapshot.get("session") or {}
        refused += (session.get("counters") or {}).get("samples_refused", 0)
        for key, tally in (session.get("application_launch") or {}).items():
            program, _, stage = key.rpartition(".")
            if not program or stage not in STAGES or not isinstance(tally, dict):
                continue
            count = tally.get("count")
            total = tally.get("total_ms")
            maximum = tally.get("max_ms")
            if (type(count) is not int or count <= 0
                    or not all(type(value) in (int, float) and math.isfinite(value) and value >= 0
                               for value in (total, maximum))
                    or maximum > total):
                continue
            stages = groups.setdefault(program, {})
            merged = stages.setdefault(stage, {"count": 0, "total_ms": 0, "max_ms": 0})
            merged["count"] += count
            merged["total_ms"] += total
            merged["max_ms"] = max(merged["max_ms"], maximum)
    rows = []
    for program, stages in groups.items():
        for tally in stages.values():
            tally["mean_ms"] = tally["total_ms"] / tally["count"]
        rows.append({"key": program, "name": names.get(program, program), "stages": stages})
    rows.sort(key=lambda row: (-row["stages"].get("window", {}).get("max_ms", 0), row["key"]))
    return {
        "measurement": "accepted launch request to first window content; not presentation or application readiness",
        "sessions": [{"run_id": s["run_id"], "sequence": s.get("sequence"),
                      "captured_unix_seconds": s.get("captured_unix_seconds"),
                      "broker_build_id": s.get("broker_build_id")} for s in snapshots],
        "samples_refused": refused,
        "programs": rows,
    }


def render_text(report: dict) -> str:
    rows = []
    for row in report["programs"]:
        stages = row["stages"]
        window = stages.get("window", {})
        mean = f'{window["mean_ms"]:.1f}' if window else "—"
        worst = f'{window["max_ms"]:.1f}' if window else "—"
        rows.append([row["name"], str(window.get("count", 0)), mean, worst,
                     str(stages.get("ended", {}).get("count", "—")),
                     str(stages.get("lost", {}).get("count", "—"))])
    lines = [f'Startup waits across {len(report["sessions"])} recorded session(s).',
             "From accepted launch request to first window content."]
    if rows:
        lines.append(table(["Program", "Windows", "Average ms", "Slowest ms", "No window", "Lost"],
                           rows, {1, 2, 3, 4, 5}))
    else:
        lines.append("No launch measurements in the selected snapshots.")
    lines.extend([
        "No window: the launch ended without supplying content; this can include headless commands or reuse of an existing instance.",
        "Lost: an unfinished measurement displaced by the tracker limit. — means no recorded observation, not proof of coverage.",
        "Still-running launches without content are absent. Programs launched inside terminals cannot be timed separately.",
        "Generic launcher rows (including older records) do not identify individual programs. First content does not prove the app is ready.",
    ])
    if report["samples_refused"]:
        lines.append(f'{report["samples_refused"]} performance samples were refused across all groups; coverage may be incomplete.')
    return "\n".join(lines)


def main(argv=None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--directory", type=Path, default=PERFORMANCE_DIRECTORY)
    parser.add_argument("--since", choices=("session", "boot", "retained"), default="session")
    parser.add_argument("--desktop-id", action="append", default=[],
                        help="resolve an additional exact desktop-entry ID, without .desktop")
    parser.add_argument("--json", action="store_true")
    args = parser.parse_args(argv)
    try:
        snapshots = latest_sessions(read_snapshots(args.directory),
                                    read_json(args.directory / "current.json"), args.since,
                                    boot_unix_seconds() if args.since == "boot" else None)
    except ValueError as error:
        parser.error(str(error))
    names = entry_names()
    names.update({entry_key(identity): identity for identity in args.desktop_id})
    report = summarize(snapshots, names)
    print(json.dumps(report, indent=2, allow_nan=False) if args.json else render_text(report))
    return 0 if snapshots else 1


if __name__ == "__main__":
    raise SystemExit(main())
