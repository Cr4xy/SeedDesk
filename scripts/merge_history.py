#!/usr/bin/env python3
"""Rank recorded merge conflicts without changing Git or merge decisions."""
from __future__ import annotations

import argparse
from collections import defaultdict
import datetime
import json
from pathlib import Path
import subprocess
import sys

SCHEMA = 1


def read_documents(directory: Path) -> tuple[list[dict], list[str]]:
    records, errors = [], []
    for path in sorted(directory.glob("*.json")):
        try:
            record = json.loads(path.read_text(encoding="utf-8"))
            if not isinstance(record, dict) or record.get("schema") != SCHEMA:
                raise ValueError("unsupported document schema")
            records.append(record)
        except (OSError, ValueError) as error:
            errors.append(f"{path.name}: {error}")
    return records, errors


def summarize(attempts: list[dict], resolutions: list[dict], since: int = 0) -> dict:
    """
    Groups each unordered input pair as one incident (even across reversed handoffs); rates use only
    finished clean/conflicted observations with complete path coverage.
    The denominator is incidents where either side changed a path since a common base (unioned
    across multiple bases).
    """
    groups = defaultdict(list)
    errors = []
    for record in attempts:
        try:
            if (not isinstance(record["incident"], str)
                    or not isinstance(record["started_unix_ms"], int)
                    or record["outcome"] not in {"started", "clean", "conflicted", "failed"}):
                raise ValueError("invalid attempt fields")
            paths = record.get("conflict_paths")
            changes = record.get("changes")
            if paths is not None and (not isinstance(paths, list) or not all(isinstance(p, str) for p in paths)):
                raise ValueError("invalid conflict paths")
            if changes is not None and (not isinstance(changes, dict) or any(
                    not isinstance(changes.get(side), list) or not all(isinstance(p, str) for p in changes[side])
                    for side in ("ours", "theirs"))):
                raise ValueError("invalid changed paths")
            groups[record["incident"]].append(record)
        except (KeyError, ValueError, TypeError) as error:
            errors.append(f"invalid attempt: {error}")
    resolution_groups = defaultdict(list)
    for record in resolutions:
        if isinstance(record.get("incident"), str):
            resolution_groups[record["incident"]].append(record)
        else:
            errors.append("resolution without an incident")
    files = defaultdict(lambda: {"conflicts": 0, "merged": 0, "rate_conflicts": 0,
                                 "both_sides_changed": 0, "incidents": []})
    incidents = []
    incomplete = 0
    for key, records in groups.items():
        first = min(r["started_unix_ms"] for r in records)
        # A retry after the cutoff does not turn an older incident into a new one.
        if first < since:
            continue
        conflicts, touched = set(), set()
        complete = False
        has_conflict = any(r["outcome"] == "conflicted" for r in records)
        for record in records:
            paths = record.get("conflict_paths")
            changes = record.get("changes")
            if record["outcome"] == "conflicted" and isinstance(paths, list):
                conflicts.update(paths)
            if record["outcome"] not in {"clean", "conflicted"}:
                continue
            if (not isinstance(changes, dict) or not isinstance(changes.get("ours"), list)
                    or not isinstance(changes.get("theirs"), list) or not isinstance(paths, list)):
                continue
            left, right = set(changes["ours"]), set(changes["theirs"])
            touched.update(left | right | set(paths))
            complete = True
        if not complete:
            incomplete += 1
        # Orientation can reverse between observations, so intersection must
        # be computed per attempt rather than from the accumulated sides.
        both = set()
        for record in records:
            changes = record.get("changes")
            if changes:
                both.update(set(changes["ours"]) & set(changes["theirs"]))
        for path in touched:
            files[path]["merged"] += 1
            files[path]["both_sides_changed"] += path in both
        for path in conflicts:
            files[path]["conflicts"] += 1
            files[path]["rate_conflicts"] += path in touched
            files[path]["incidents"].append(key)
        incidents.append({"incident": key, "started_unix_ms": first,
                          "conflicted": has_conflict, "complete_paths": complete,
                          "attempts": records, "resolutions": resolution_groups[key]})
    ranking = [{"path": path, **counts,
                "conflict_rate": counts["rate_conflicts"] / counts["merged"] if counts["merged"] else None}
               for path, counts in files.items()]
    ranking.sort(key=lambda row: (-row["conflicts"], -row["merged"], row["path"]))
    return {"schema": SCHEMA, "basis": "recorded", "incidents": len(incidents),
            "conflicted_incidents": sum(i["conflicted"] for i in incidents),
            "incomplete_incidents": incomplete, "files": ranking,
            "details": sorted(incidents, key=lambda r: r["started_unix_ms"]), "errors": errors}


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--history", type=Path, help="merge-history directory (defaults to this repository)")
    parser.add_argument("--since", help="include incidents first observed on or after YYYY-MM-DD (UTC)")
    parser.add_argument("--limit", type=int, default=20)
    parser.add_argument("--json", action="store_true", help="include full attempts and resolution evidence")
    args = parser.parse_args(argv)
    if args.limit < 1:
        parser.error("--limit must be positive")
    try:
        since = int(datetime.datetime.strptime(args.since, "%Y-%m-%d").replace(
            tzinfo=datetime.timezone.utc).timestamp() * 1000) if args.since else 0
    except ValueError:
        parser.error("--since must be YYYY-MM-DD")
    history = args.history
    if history is None:
        common = subprocess.run(["git", "rev-parse", "--path-format=absolute", "--git-common-dir"],
                                check=True, capture_output=True, text=True).stdout.strip()
        history = Path(common) / "seeddesk" / "merge-history"
    attempts, attempt_errors = read_documents(history / "attempts")
    resolutions, resolution_errors = read_documents(history / "resolutions")
    report = summarize(attempts, resolutions, since)
    report["errors"].extend(attempt_errors + resolution_errors)
    report["history_available"] = history.is_dir()
    if args.json:
        print(json.dumps(report, indent=2, ensure_ascii=True))
    else:
        if not history.is_dir():
            print("Merge history is not available here. Recording begins when the updated SeedDesk is running.")
        print(f"Recorded incidents: {report['incidents']}; with conflicts: {report['conflicted_incidents']}; "
              f"incomplete observations: {report['incomplete_incidents']}")
        print("Conflicts  Merges touching file  Conflict rate  File")
        for row in report["files"][:args.limit]:
            rate = "unknown" if row["conflict_rate"] is None else f"{row['conflict_rate']:.1%}"
            print(f"{row['conflicts']:9}  {row['merged']:20}  {rate:>13}  {json.dumps(row['path'], ensure_ascii=True)}")
        print("Counts deduplicate retries and reversed handoffs. Rates exclude observations with incomplete paths.")
        for error in report["errors"]:
            print(f"Unreadable history: {error}", file=sys.stderr)
    return 1 if report["errors"] else 0


if __name__ == "__main__":
    raise SystemExit(main())
