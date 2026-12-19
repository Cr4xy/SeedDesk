#!/usr/bin/env python3
"""Append-only per-environment failure log (`gate-failures.jsonl`) used strictly for job ordering:
never adds, skips, or fails a gate on I/O error. Only each environment's newest entry counts; legacy
schema-1 entries are skipped.
"""
from __future__ import annotations

from collections.abc import Sequence
import json
import os
from pathlib import Path
import re
import subprocess
import time

#: Names the environment. Absent means there is no environment, which is what
#: a canonical checkout, a flake-hunt run and a bare `scripts/test-all.sh`
#: are: they keep the declared job order.
ENVIRONMENT_ENV = "SEEDDESK_GATE_ENVIRONMENT"
#: Resolved once by the gate and passed down, so no test process has to ask Git
#: where the shared state directory is.
FILE_ENV = "SEEDDESK_GATE_HISTORY_FILE"

RECORD_FILE_NAME = "gate-failures.jsonl"

#: Tail window read from the unbounded append-only log, bounding read cost while holding thousands
#: of entries.
MAX_READ_BYTES = 256 * 1024
#: The longest one encoded entry may be. A longer list of failed jobs keeps
#: the jobs that fit, so a pathological entry can never make the record
#: unreadable.
MAX_RECORD_BYTES = 1024

_ENVIRONMENT = re.compile(r"[a-z0-9][a-z0-9_-]{0,79}\Z")


def valid_environment(value: object) -> bool:
    return isinstance(value, str) and bool(_ENVIRONMENT.match(value))


def environment_key(environment: dict[str, str] | None = None) -> str | None:

    values = os.environ if environment is None else environment
    key = values.get(ENVIRONMENT_ENV)
    return key if valid_environment(key) else None


def shared_state_directory(root: Path) -> Path:

    common = subprocess.run(
        ["git", "-C", os.fspath(root), "rev-parse", "--path-format=absolute",
         "--git-common-dir"],
        check=True, capture_output=True, text=True,
    ).stdout.strip()
    if not common:
        raise ValueError("this checkout has no Git common directory")
    return Path(common) / "seeddesk"


def history_path(
    root: Path | None = None, environment: dict[str, str] | None = None
) -> Path | None:

    values = os.environ if environment is None else environment
    declared = values.get(FILE_ENV)
    if declared:
        path = Path(declared)
        return path if path.is_absolute() else None
    if root is None:
        return None
    try:
        return shared_state_directory(root) / RECORD_FILE_NAME
    except (OSError, ValueError, subprocess.SubprocessError):
        return None


JOB_RECORD_SCHEMA = 2
_JOB = re.compile(r"[a-z0-9]+(?:-[a-z0-9]+)*\Z")


def append_failed_jobs(
    path: Path, environment: str, failed: Sequence[str], *, commit: str | None = None
) -> bool:
    """Best-effort append of failed jobs (empty on pass); overlong lists keep the earliest jobs that
    fit.
    """

    if not valid_environment(environment):
        return False
    jobs = [job for job in dict.fromkeys(failed) if isinstance(job, str) and _JOB.match(job) and len(job) <= 96]
    entry: dict[str, object] = {
        "schema": JOB_RECORD_SCHEMA,
        "environment": environment,
        "failed_jobs": jobs,
        "at": int(time.time()),
    }
    if isinstance(commit, str) and re.fullmatch(r"[0-9a-f]{40}", commit):
        entry["commit"] = commit
    encoded = (json.dumps(entry, separators=(",", ":")) + "\n").encode("utf-8")
    while len(encoded) > MAX_RECORD_BYTES and jobs:
        jobs.pop()
        encoded = (json.dumps(entry, separators=(",", ":")) + "\n").encode("utf-8")
    try:
        path.parent.mkdir(parents=True, exist_ok=True)
        descriptor = os.open(path, os.O_WRONLY | os.O_APPEND | os.O_CREAT, 0o644)
        try:
            os.write(descriptor, encoded)
        finally:
            os.close(descriptor)
    except OSError:
        return False
    return True


def read_failed_jobs(path: Path, environment: str) -> tuple[str, ...]:
    """Return failed jobs from the environment's newest entry (unreadable = none); passing gates
    write an empty entry so fixed jobs drop out of priority order.
    """

    if not valid_environment(environment):
        return ()
    try:
        with open(path, "rb") as source:
            size = source.seek(0, os.SEEK_END)
            start = max(0, size - MAX_READ_BYTES)
            source.seek(start)
            content = source.read()
    except OSError:
        return ()
    lines = content.split(b"\n")
    if start and lines:
        # The first line is whatever the window cut in half.
        lines.pop(0)
    for line in reversed(lines):
        if not line:
            continue
        try:
            entry = json.loads(line)
        except ValueError:
            continue
        if (not isinstance(entry, dict) or entry.get("schema") != JOB_RECORD_SCHEMA
                or entry.get("environment") != environment):
            continue
        jobs = entry.get("failed_jobs")
        if not isinstance(jobs, list):
            return ()
        return tuple(dict.fromkeys(job for job in jobs if isinstance(job, str) and _JOB.match(job)))
    return ()


__all__ = [
    "ENVIRONMENT_ENV",
    "FILE_ENV",
    "JOB_RECORD_SCHEMA",
    "MAX_READ_BYTES",
    "RECORD_FILE_NAME",
    "append_failed_jobs",
    "environment_key",
    "history_path",
    "read_failed_jobs",
    "shared_state_directory",
    "valid_environment",
]
