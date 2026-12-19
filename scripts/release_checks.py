#!/usr/bin/env python3
"""The Release Gate's checks: run one on canonical's newest commit, and read what every run left.

    release_checks.py checks [--json]                        the checks config/release_checks.json declares
    release_checks.py status [--json]                        each check's colour, counts on HEAD, loop status and active run
    release_checks.py history CHECK [--failed] [--commit C] [--json]
                                                             every kept run of one check, newest first
    release_checks.py failures [CHECK] [--commit C] [--json] every kept failed run with failure breakdown, logs and artifacts
    release_checks.py show RUN [--json]                      one run: commit, times, verdict, steps, failures and logs
    release_checks.py supervise ...                          the Mutator's supervisor of one run or continuous loop; never by hand

`config/release_checks.json` lists the checks the Release Gate page shows, each
a name, a line of description, whether the person may ask for several runs, and
the commands one run executes in order. The Mutator keeps a detached worktree
per check below this repository's `<git common dir>/seeddesk/release-checks/`,
brings it to canonical's newest commit when the person starts the check (or
enables its continuous loop), and starts `supervise` there in a protected
sandbox. The supervisor runs the commands at the priority the Mutator handed it
(`SDScheduler` tier `TIER_RELEASE_GATE`), records each run below `runs/<run>/`,
and in continuous mode repeats on canonical's newest commit after each run
finishes (with exponential backoff after consecutive failures, waking early if
canonical moves to a new commit). Chats read that directory read-only in their
sandbox; outside a SeedDesk checkout, name it with `--home`.

A check's colour reflects its decisive outcomes (`passed` or `failed`) on
canonical's newest commit: green when only passes were recorded on it, orange
when both passes and failures were recorded on it, red when only failures were
recorded on it (or when no run has finished on canonical's newest commit and
the newest older decisive run failed), yellow when no run has finished on
canonical's newest commit and the newest older decisive run passed, and grey
when no run ever finished. Cancelled and interrupted runs never change colour.
"""
from __future__ import annotations

import argparse
from collections import Counter
import contextlib
import ctypes
import datetime as dt
import hashlib
import json
import math
import os
from pathlib import Path
import re
import secrets
import select
import shutil
import signal
import socket
import subprocess
import sys
import time
from typing import Callable, Iterable

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, os.fspath(ROOT / "scripts"))

import atomic_file  # noqa: E402

CONFIG = Path("config/release_checks.json")
SCHEMA = 1
RECORD_SCHEMA = 1
LOOP_SCHEMA = 1
STATS_SCHEMA = 1
#: Below `<git common dir>/seeddesk/`; the Mutator names the same place.
HOME_RELATIVE = "release-checks"
RUNS_DIRECTORY = "runs"
LOOPS_DIRECTORY = "loops"
STATS_DIRECTORY = "stats"
RECORD_FILE = "run.json"
SUPERVISOR_LOG = "supervisor.log"
#: How many non-failed finished runs of each check stay on disk, newest first.
KEPT_RUNS = 20
#: How many newest passed runs keep their full heavy artifact directories.
KEPT_PASSED_ARTIFACTS = 1
#: How many failed runs of each check stay on disk across older commits
#: (failed runs on canonical's newest commit are never pruned).
KEPT_FAILED_RUNS = 100
#: How many newest failed runs of each check keep full heavy artifacts on disk;
#: older failed runs keep run.json, logs and extracted failure lines.
KEPT_FAILED_ARTIFACTS = 10
#: How many commits' pruned counts each check keeps in stats/<check>.json.
MAX_STATS_COMMITS = 64
#: Recent decisive/active runs reported for a check's cross-commit timeline.
RECENT_HISTORY_LIMIT = 15
#: Backoff delays (seconds) after consecutive failures in continuous mode:
#: 1 min, 2 min, 5 min, 10 min, capped at 15 min.
BACKOFF_SCHEDULE_SECONDS = (60, 120, 300, 600, 900)
#: Brief pause (seconds) between consecutive passing runs in continuous mode.
PASS_COOLDOWN_SECONDS = 2
#: How often a sleeping continuous supervisor checks for canonical HEAD updates.
BACKOFF_POLL_SECONDS = 2.0
#: The most runs one press may ask for.
MAX_RUNS = 20
#: How long a cancelled command has to end after SIGTERM before it is killed.
CANCEL_GRACE_SECONDS = 120
#: What a command leaves in the worktree that its record keeps.
RETAINED = ((".artifacts", ".artifacts"), ("tests/vm/artifacts", "vm-artifacts"))
#: The most failure lines one step's record keeps, each clipped.
MAX_FAILURE_LINES = 40
FAILURE_LINE_WIDTH = 600
CHECK_ID = re.compile(r"^[a-z0-9][a-z0-9-]{0,63}$")
RUN_ID = re.compile(r"^[0-9]{8}T[0-9]{6}Z-[a-z0-9-]{1,64}-[0-9a-f]{6}$")
COMMIT = re.compile(r"^[0-9a-f]{40}$")
#: Lines in a command's output that say what failed: a gate's failed job, a
#: failed test's diagnostic, a compiler error, a Python traceback's end.
FAILURE_PATTERN = re.compile(
    r"(?:^\S+: FAILED: |Failed test diagnostic:|^error(?:\[[^\]]+\])?: |^FAILED\b|"
    r"^test .+ \.\.\. FAILED$|panicked at |^[A-Za-z_.]*(?:Error|Exception): |^Failure: )"
)
ANSI = re.compile(r"\x1b\[[0-?]*[ -/]*[@-~]")

STATES = ("running", "passed", "failed", "cancelled", "interrupted")
DECISIVE = ("passed", "failed")
LOOP_STATES = ("running", "backoff", "stopped")


class ReleaseCheckError(RuntimeError):
    """A refusal the command line prints as it stands."""


class GraceOver(Exception):
    """A stopped command's grace ended while the supervisor waited for it."""




class Check:
    def __init__(self, document: dict, where: str):
        if not isinstance(document, dict):
            raise ReleaseCheckError(f"{where} is not an object")
        unknown = set(document) - {"id", "name", "description", "repeatable", "steps"}
        if unknown:
            raise ReleaseCheckError(f"{where} has unknown fields: {', '.join(sorted(unknown))}")
        identifier = document.get("id")
        if not isinstance(identifier, str) or not CHECK_ID.match(identifier):
            raise ReleaseCheckError(f"{where} needs an id of lowercase letters, digits and dashes")
        self.id = identifier
        self.name = _localized(document.get("name"), f"{where} name")
        self.description = _localized(document.get("description"), f"{where} description")
        repeatable = document.get("repeatable", False)
        if not isinstance(repeatable, bool):
            raise ReleaseCheckError(f"{where} repeatable is not true or false")
        self.repeatable = repeatable
        steps = document.get("steps")
        if not isinstance(steps, list) or not steps:
            raise ReleaseCheckError(f"{where} needs at least one step")
        self.steps: list[list[str]] = []
        for number, step in enumerate(steps, 1):
            if (not isinstance(step, list) or not step
                    or not all(isinstance(part, str) and part and "\0" not in part for part in step)):
                raise ReleaseCheckError(f"{where} step {number} is not a command: a list of words")
            self.steps.append(list(step))

    def as_json(self) -> dict:
        return {"id": self.id, "name": self.name, "description": self.description,
                "repeatable": self.repeatable, "steps": self.steps}


def _localized(value: object, where: str) -> dict[str, str]:
    if not isinstance(value, dict) or not isinstance(value.get("en"), str) or not value["en"].strip():
        raise ReleaseCheckError(f"{where} needs at least English text under \"en\"")
    if not all(isinstance(key, str) and isinstance(text, str) and text.strip() for key, text in value.items()):
        raise ReleaseCheckError(f"{where} has an empty or non-text translation")
    return dict(value)


def load_checks(root: Path) -> list[Check]:
    path = root / CONFIG
    try:
        document = json.loads(path.read_text(encoding="utf-8"))
    except FileNotFoundError:
        raise ReleaseCheckError(f"{CONFIG} does not exist in {root}") from None
    except (OSError, ValueError) as error:
        raise ReleaseCheckError(f"{CONFIG} cannot be read: {error}") from None
    if not isinstance(document, dict) or document.get("schema") != SCHEMA:
        raise ReleaseCheckError(f"{CONFIG} is not schema {SCHEMA}")
    checks = document.get("checks")
    if not isinstance(checks, list) or not checks:
        raise ReleaseCheckError(f"{CONFIG} declares no check")
    parsed = [Check(check, f"{CONFIG} check {number}") for number, check in enumerate(checks, 1)]
    seen: set[str] = set()
    for check in parsed:
        if check.id in seen:
            raise ReleaseCheckError(f"{CONFIG} declares the check {check.id} twice")
        seen.add(check.id)
    return parsed


def find_check(checks: list[Check], identifier: str) -> Check:
    for check in checks:
        if check.id == identifier:
            return check
    raise ReleaseCheckError(f"{CONFIG} declares no check {identifier}; it declares "
                            + ", ".join(check.id for check in checks))




def git_output(root: Path, *arguments: str) -> str:
    return subprocess.run(["git", "-C", os.fspath(root), *arguments], check=True, text=True,
                          stdout=subprocess.PIPE, stderr=subprocess.PIPE, stdin=subprocess.DEVNULL).stdout.strip()


def common_directory(root: Path) -> Path:
    return Path(git_output(root, "rev-parse", "--path-format=absolute", "--git-common-dir"))


def default_home(root: Path) -> Path:
    try:
        return common_directory(root) / "seeddesk" / HOME_RELATIVE
    except (OSError, subprocess.CalledProcessError):
        raise ReleaseCheckError(f"{root} is no Git checkout, so the Release Gate's runs cannot be found "
                                "from it; name them with --home <git common dir>/seeddesk/release-checks") from None


def canonical_head(root: Path) -> str | None:
    """Canonical's newest commit: what the primary checkout's HEAD names, read from the common directory."""
    try:
        common = common_directory(root)
        head = (common / "HEAD").read_text(encoding="utf-8").strip()
    except (OSError, subprocess.CalledProcessError):
        return None
    if head.startswith("ref: "):
        try:
            return git_output(root, "rev-parse", "--verify", "--quiet", head[5:] + "^{commit}") or None
        except subprocess.CalledProcessError:
            return None
    return head if COMMIT.match(head) else None




def read_record(directory: Path) -> dict | None:
    try:
        document = json.loads((directory / RECORD_FILE).read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return None
    if (not isinstance(document, dict) or document.get("schema") != RECORD_SCHEMA
            or document.get("run_id") != directory.name or document.get("state") not in STATES):
        return None
    return document


def read_runs(home: Path) -> list[dict]:
    runs_directory = home / RUNS_DIRECTORY
    try:
        entries = list(runs_directory.iterdir())
    except OSError:
        return []
    records = []
    for entry in entries:
        if RUN_ID.match(entry.name) and entry.is_dir() and not entry.is_symlink():
            record = read_record(entry)
            if record is not None:
                records.append(record)
    records.sort(key=lambda record: (record.get("requested_unix_ms") or 0, record["run_id"]), reverse=True)
    return records


def loop_want_path(home: Path, check_id: str) -> Path:
    return home / LOOPS_DIRECTORY / f"{check_id}.want.json"


def loop_state_path(home: Path, check_id: str) -> Path:
    return home / LOOPS_DIRECTORY / f"{check_id}.state.json"


def loop_log_path(home: Path, check_id: str) -> Path:
    return home / LOOPS_DIRECTORY / f"{check_id}.log"


def stats_path(home: Path, check_id: str) -> Path:
    return home / STATS_DIRECTORY / f"{check_id}.json"


def read_loop_want(home: Path, check_id: str) -> bool:
    try:
        document = json.loads(loop_want_path(home, check_id).read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return False
    return (isinstance(document, dict) and document.get("schema") == LOOP_SCHEMA
            and document.get("check") == check_id and document.get("enabled") is True)


def write_loop_want(home: Path, check_id: str, enabled: bool) -> None:
    path = loop_want_path(home, check_id)
    path.parent.mkdir(parents=True, exist_ok=True)
    document = {
        "schema": LOOP_SCHEMA,
        "check": check_id,
        "enabled": bool(enabled),
        "updated_unix_ms": now_ms(),
    }
    atomic_file.write_text(path, json.dumps(document, indent=1) + "\n", encoding="utf-8")


def read_loop_state(home: Path, check_id: str) -> dict | None:
    try:
        document = json.loads(loop_state_path(home, check_id).read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return None
    if (not isinstance(document, dict) or document.get("schema") != LOOP_SCHEMA
            or document.get("check") != check_id or document.get("state") not in LOOP_STATES):
        return None
    return document


def write_loop_state(home: Path, check_id: str, document: dict) -> None:
    path = loop_state_path(home, check_id)
    path.parent.mkdir(parents=True, exist_ok=True)
    atomic_file.write_text(path, json.dumps(document, indent=1) + "\n", encoding="utf-8")


def read_pruned_stats(home: Path, check_id: str) -> dict[str, tuple[int, int]]:
    try:
        document = json.loads(stats_path(home, check_id).read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return {}
    if (not isinstance(document, dict) or document.get("schema") != STATS_SCHEMA
            or document.get("check") != check_id):
        return {}
    raw = document.get("pruned")
    if not isinstance(raw, dict):
        return {}
    counts: dict[str, tuple[int, int]] = {}
    for commit, entry in raw.items():
        if not isinstance(commit, str) or not COMMIT.match(commit) or not isinstance(entry, dict):
            continue
        passed = entry.get("passed", 0)
        failed = entry.get("failed", 0)
        if isinstance(passed, int) and isinstance(failed, int) and passed >= 0 and failed >= 0:
            counts[commit] = (passed, failed)
    return counts


def record_pruned_outcomes(home: Path, check_id: str, additions: dict[str, tuple[int, int]],
                           keep_commit: str | None = None) -> None:
    if not additions:
        return
    path = stats_path(home, check_id)
    existing: dict[str, dict[str, int]] = {}
    order: list[str] = []
    try:
        document = json.loads(path.read_text(encoding="utf-8"))
        if (isinstance(document, dict) and document.get("schema") == STATS_SCHEMA
                and document.get("check") == check_id and isinstance(document.get("pruned"), dict)):
            for commit, entry in document["pruned"].items():
                if isinstance(commit, str) and COMMIT.match(commit) and isinstance(entry, dict):
                    passed = entry.get("passed", 0)
                    failed = entry.get("failed", 0)
                    if isinstance(passed, int) and isinstance(failed, int) and passed >= 0 and failed >= 0:
                        existing[commit] = {"passed": passed, "failed": failed}
                        order.append(commit)
    except (OSError, ValueError):
        pass
    for commit, (passed, failed) in additions.items():
        if not COMMIT.match(commit) or (passed <= 0 and failed <= 0):
            continue
        entry = existing.setdefault(commit, {"passed": 0, "failed": 0})
        entry["passed"] += passed
        entry["failed"] += failed
        if commit in order:
            order.remove(commit)
        order.append(commit)
    while len(order) > MAX_STATS_COMMITS:
        oldest = next((commit for commit in order if commit != keep_commit), order[0])
        order.remove(oldest)
        existing.pop(oldest, None)
    path.parent.mkdir(parents=True, exist_ok=True)
    payload = {
        "schema": STATS_SCHEMA,
        "check": check_id,
        "pruned": {commit: existing[commit] for commit in order if commit in existing},
    }
    atomic_file.write_text(path, json.dumps(payload, indent=1) + "\n", encoding="utf-8")


def backoff_seconds_for(consecutive_failures: int,
                        schedule: tuple[int, ...] = BACKOFF_SCHEDULE_SECONDS) -> int:
    if consecutive_failures <= 0 or not schedule:
        return 0
    return schedule[min(consecutive_failures - 1, len(schedule) - 1)]


def live_supervisor(pid: object, check_id: str) -> bool:
    if not isinstance(pid, int) or isinstance(pid, bool) or pid <= 1:
        return False
    try:
        # command line: exempt read-only status check of an already-announced supervisor PID; empty cmdline on exit conservatively reports inactive
        cmdline = Path(f"/proc/{pid}/cmdline").read_bytes()
    except OSError:
        return False
    words = cmdline.split(b"\0")
    has_script = any(word.decode("utf-8", errors="replace").endswith("release_checks.py") for word in words)
    has_subcommand = b"supervise" in words
    has_check = any(words[index] == b"--check" and index + 1 < len(words)
                    and words[index + 1] == check_id.encode("utf-8")
                    for index in range(len(words)))
    return has_script and has_subcommand and has_check


def loop_summary(home: Path, check_id: str, active: dict | None = None) -> dict:
    want_enabled = read_loop_want(home, check_id)
    state = read_loop_state(home, check_id)
    pid = state.get("supervisor_pid") if state else None
    if pid is None and active is not None:
        pid = active.get("supervisor_pid")
    alive = live_supervisor(pid, check_id)
    raw_state = state.get("state") if state else None
    was_continuous = bool(state.get("continuous")) if state else False
    if not alive:
        phase = "off"
        enabled = False
        consecutive = 0
        backoff = 0
        next_run = None
        detail = state.get("detail") if state and raw_state == "stopped" else None
    elif raw_state == "backoff":
        phase = "backoff" if want_enabled else "stopping"
        enabled = want_enabled
        consecutive = int(state.get("consecutive_failures") or 0) if state else 0
        backoff = int(state.get("backoff_seconds") or 0) if state else 0
        next_run = state.get("next_run_unix_ms") if state else None
        detail = state.get("detail") if state else None
    elif want_enabled:
        phase = "running"
        enabled = True
        consecutive = int(state.get("consecutive_failures") or 0) if state else 0
        backoff = 0
        next_run = None
        detail = state.get("detail") if state else None
    elif was_continuous:
        phase = "stopping"
        enabled = False
        consecutive = int(state.get("consecutive_failures") or 0) if state else 0
        backoff = 0
        next_run = None
        detail = state.get("detail") if state else None
    else:
        phase = "off"
        enabled = False
        consecutive = 0
        backoff = 0
        next_run = None
        detail = None
    return {
        "enabled": enabled,
        "phase": phase,
        "supervisor_pid": pid if alive else None,
        "consecutive_failures": consecutive,
        "backoff_seconds": backoff,
        "next_run_unix_ms": next_run,
        "detail": detail,
    }


def run_outcome_counts(record: dict) -> tuple[int, int]:
    state = record.get("state")
    if state not in DECISIVE:
        return (0, 0)
    attempts = record.get("attempts") or []
    passed = sum(1 for attempt in attempts if isinstance(attempt, dict) and attempt.get("state") == "passed")
    failed = sum(1 for attempt in attempts if isinstance(attempt, dict) and attempt.get("state") == "failed")
    if passed == 0 and failed == 0:
        return (1, 0) if state == "passed" else (0, 1)
    if state == "failed" and failed == 0:
        return (passed, 1)
    return (passed, failed)


def is_mixed_run(record: dict) -> bool:
    passed, failed = run_outcome_counts(record)
    return passed > 0 and failed > 0


def standing(check_id: str, runs: Iterable[dict], head: str | None, *,
             pruned_stats: dict[str, tuple[int, int]] | None = None,
             loop: dict | None = None) -> dict:
    decisive = None
    active = None
    last_failed_on_head = None
    failed_runs_on_head: list[str] = []
    head_passed = 0
    head_failed = 0
    recent: list[dict] = []
    if head is not None and pruned_stats and head in pruned_stats:
        head_passed, head_failed = pruned_stats[head]
    for record in runs:
        if record.get("check") != check_id:
            continue
        state = record["state"]
        if state == "running" and active is None:
            active = record
        if state in DECISIVE and decisive is None:
            decisive = record
        if head is not None and record.get("commit") == head and state in DECISIVE:
            passed, failed = run_outcome_counts(record)
            head_passed += passed
            head_failed += failed
            if state == "failed":
                if last_failed_on_head is None:
                    last_failed_on_head = record
                failed_runs_on_head.append(record["run_id"])
        if len(recent) < RECENT_HISTORY_LIMIT and (state in DECISIVE or state == "running"):
            recent.append({
                "run_id": record["run_id"],
                "commit": record.get("commit"),
                "state": state,
                "mixed": is_mixed_run(record),
                "on_canonical": head is not None and record.get("commit") == head,
                "when_unix_ms": record.get("finished_unix_ms") or record.get("started_unix_ms") or record.get("requested_unix_ms"),
            })
    recent.reverse()
    if head is not None and (head_passed > 0 or head_failed > 0):
        if head_passed > 0 and head_failed > 0:
            colour = "orange"
        elif head_failed > 0:
            colour = "red"
        else:
            colour = "green"
    elif decisive is None:
        colour = "grey"
    elif decisive["state"] == "failed":
        colour = "red"
    elif head is None:
        # Passed, on a commit that cannot be compared with canonical's newest
        # from here: green or yellow, which this reader cannot tell.
        colour = "passed"
    else:
        colour = "yellow"
    result = {
        "check": check_id,
        "colour": colour,
        "last": decisive,
        "last_failed_on_head": last_failed_on_head,
        "failed_runs_on_head": failed_runs_on_head,
        "head_counts": {"passed": head_passed, "failed": head_failed},
        "recent_history": recent,
        "active": active,
    }
    if loop is not None:
        result["loop"] = loop
    return result




def clock(unix_ms: object) -> str:
    if not isinstance(unix_ms, int):
        return "-"
    return dt.datetime.fromtimestamp(unix_ms / 1000).astimezone().strftime("%Y-%m-%d %H:%M")


def short(commit: object) -> str:
    return commit[:10] if isinstance(commit, str) else "?"


def run_dir(home: Path, run_id: str) -> Path:
    if not RUN_ID.match(run_id):
        raise ReleaseCheckError(f"{run_id} is not a run of the Release Gate")
    directory = home / RUNS_DIRECTORY / run_id
    if not directory.is_dir():
        raise ReleaseCheckError(f"no run {run_id} is kept in {home / RUNS_DIRECTORY}")
    return directory


def describe_run_line(record: dict) -> str:
    state = record["state"]
    when = clock(record.get("finished_unix_ms") or record.get("started_unix_ms"))
    attempts = record.get("attempts") or []
    runs = f"{len(attempts)} of {record.get('runs', 1)} runs" if record.get("runs", 1) > 1 else ""
    parts = [state, f"on {short(record.get('commit'))}", f"at {when}"]
    if runs:
        parts.append(runs)
    if record.get("continuous"):
        parts.append("loop")
    if record.get("artifacts_pruned"):
        parts.append("artifacts pruned")
    return " ".join(parts) + f" · run {record['run_id']}"


def log_tail(path: Path, lines: int = 40, max_bytes: int = 256 * 1024) -> list[str]:
    try:
        with path.open("rb") as stream:
            stream.seek(0, os.SEEK_END)
            size = stream.tell()
            stream.seek(max(0, size - max_bytes))
            data = stream.read()
    except OSError:
        return []
    text = ANSI.sub("", data.decode("utf-8", errors="replace"))
    return text.splitlines()[-lines:]


def render_show(home: Path, record: dict) -> str:
    directory = home / RUNS_DIRECTORY / record["run_id"]
    out = [
        f"Release Gate run {record['run_id']}",
        f"  check:     {record.get('name') or record.get('check')} ({record.get('check')})",
        f"  commit:    {record.get('commit')}",
        f"  verdict:   {record['state']}",
        f"  requested: {clock(record.get('requested_unix_ms'))}",
        f"  finished:  {clock(record.get('finished_unix_ms'))}",
        f"  runs:      {len(record.get('attempts') or [])} of {record.get('runs', 1)}",
        f"  directory: {directory}",
    ]
    if record.get("continuous"):
        out.append("  mode:      continuous loop")
    if record.get("artifacts_pruned"):
        out.append(f"  artifacts: pruned (heavy artifacts are kept for the {KEPT_FAILED_ARTIFACTS} newest failed runs; logs and failure lines stay)")
    if record.get("detail"):
        out.append(f"  detail:    {record['detail']}")
    failing_log = None
    for attempt in record.get("attempts") or []:
        out.append(f"  run {attempt.get('number')}: {attempt.get('state')}")
        for step in attempt.get("steps") or []:
            exit_code = step.get("exit_code")
            out.append(f"    {' '.join(step.get('command') or [])}")
            out.append(f"      exit status: {'-' if exit_code is None else exit_code}")
            if step.get("log"):
                out.append(f"      output:      {directory / step['log']}")
            if step.get("artifacts"):
                out.append(f"      artifacts:   {directory / step['artifacts']}")
            elif step.get("artifacts_pruned"):
                out.append("      artifacts:   pruned (logs and failure lines kept)")
            for line in step.get("failures") or []:
                out.append(f"      failed:      {line}")
            if exit_code not in (0, None) and step.get("log"):
                failing_log = directory / step["log"]
    if failing_log is not None:
        out.append(f"  last lines of {failing_log}:")
        out.extend(f"    {line}" for line in log_tail(failing_log))
    return "\n".join(out)


def run_failures(record: dict) -> list[str]:
    found: list[str] = []
    if record.get("detail"):
        found.append(str(record["detail"]))
    for attempt in record.get("attempts") or []:
        for step in attempt.get("steps") or []:
            for line in step.get("failures") or []:
                found.append(str(line))
    return found


def render_failures(home: Path, records: list[dict], *, check_id: str | None = None,
                    commit: str | None = None, head: str | None = None,
                    head_counts: dict[str, int] | None = None) -> str:
    scope = []
    if check_id:
        scope.append(f"check {check_id}")
    if commit:
        scope.append(f"commit {commit}")
    header = "Release Gate failed runs"
    if scope:
        header += f" ({', '.join(scope)})"
    out = [header]
    if head_counts is not None:
        out.append(f"  commit totals: {head_counts['passed']} passed, {head_counts['failed']} failed")
    if not records:
        out.append("  No failed runs kept for this filter.")
        return "\n".join(out)
    out.append(f"  kept failed runs: {len(records)}")
    summary = Counter()
    for record in records:
        lines = run_failures(record)
        summary[lines[0] if lines else "(no failure line captured)"] += 1
    out.append("  breakdown by first failure:")
    for line, count in summary.most_common():
        out.append(f"    {count}x  {line}")
    out.append("  runs (newest first):")
    for record in records:
        directory = home / RUNS_DIRECTORY / record["run_id"]
        out.append(f"  - {describe_run_line(record)}")
        out.append(f"    directory: {directory}")
        if record.get("detail"):
            out.append(f"    detail:    {record['detail']}")
        for attempt in record.get("attempts") or []:
            for step in attempt.get("steps") or []:
                exit_code = step.get("exit_code")
                if exit_code not in (0, None) or step.get("failures"):
                    out.append(f"    step:      {' '.join(step.get('command') or [])} (exit {exit_code})")
                    if step.get("log"):
                        out.append(f"    log:       {directory / step['log']}")
                    if step.get("artifacts"):
                        out.append(f"    artifacts: {directory / step['artifacts']}")
                    elif step.get("artifacts_pruned"):
                        out.append("    artifacts: pruned (logs and failure lines kept)")
                    for line in step.get("failures") or []:
                        out.append(f"    failed:    {line}")
    return "\n".join(out)




def now_ms() -> int:
    return time.time_ns() // 1_000_000


def new_run_id(check_id: str) -> str:
    stamp = dt.datetime.now(dt.timezone.utc).strftime("%Y%m%dT%H%M%SZ")
    return f"{stamp}-{check_id}-{secrets.token_hex(3)}"


def clip(line: str) -> str:
    line = ANSI.sub("", line).rstrip()
    return line if len(line) <= FAILURE_LINE_WIDTH else line[:FAILURE_LINE_WIDTH - 1] + "…"


def failure_lines(log: Path, moved: dict[str, str]) -> list[str]:
    """The lines of a command's output that say what failed, with paths into the
    worktree's retained folders pointing at where the record keeps them."""
    found: list[str] = []
    try:
        with log.open(encoding="utf-8", errors="replace") as stream:
            for line in stream:
                plain = ANSI.sub("", line).strip()
                if FAILURE_PATTERN.search(plain):
                    for before, after in moved.items():
                        plain = plain.replace(before, after)
                    found.append(clip(plain))
                    if len(found) >= MAX_FAILURE_LINES:
                        break
    except OSError:
        pass
    return found


def fresh_install_failures(artifacts: Path) -> list[str]:
    found = []
    for summary in sorted((artifacts / ".artifacts" / "fresh-install").glob("*/summary.json")):
        try:
            document = json.loads(summary.read_text(encoding="utf-8"))
        except (OSError, ValueError):
            continue
        verdict = document.get("verdict")
        if verdict != "passed":
            found.append(clip(f"fresh install {document.get('mode', '?')} {verdict}: "
                              f"{document.get('error') or 'no error recorded'}; report: {summary}"))
    return found


def _file_sha256(path: Path) -> str | None:
    try:
        return hashlib.sha256(path.read_bytes()).hexdigest()
    except OSError:
        return None


def _script_supports_continuous_exec(path: Path) -> bool:
    try:
        text = path.read_text(encoding="utf-8", errors="replace")
    except OSError:
        return False
    return "--continuous" in text and "--host-pid" in text


class Supervisor:
    def __init__(self, root: Path, home: Path, check: Check, runs: int, commit: str, *,
                 continuous: bool = False, host_pid: int | None = None,
                 consecutive_failures: int = 0,
                 backoff_schedule: tuple[int, ...] = BACKOFF_SCHEDULE_SECONDS,
                 pass_cooldown_seconds: float = PASS_COOLDOWN_SECONDS,
                 backoff_poll_seconds: float = BACKOFF_POLL_SECONDS,
                 head_reader: Callable[[Path], str | None] = canonical_head,
                 clock_ms: Callable[[], int] = now_ms,
                 exec_on_script_change: bool = True,
                 max_iterations: int | None = None):
        self.root = root
        self.home = home
        self.check = check
        self.runs = runs
        self.commit = commit
        self.continuous = continuous
        self.host_pid = host_pid
        self.consecutive_failures = max(0, consecutive_failures)
        self.backoff_schedule = backoff_schedule
        self.pass_cooldown_seconds = pass_cooldown_seconds
        self.backoff_poll_seconds = backoff_poll_seconds
        self.head_reader = head_reader
        self.clock_ms = clock_ms
        self.exec_on_script_change = exec_on_script_change
        self.max_iterations = max_iterations
        self.child: subprocess.Popen | None = None
        self.cancelled = False
        self.recheck_requested = False
        self.run_now_requested = False
        self.reaping = False
        self.kill_at: float | None = None
        self.record: dict = {}
        self.directory = Path()
        self.published_loop_state = False
        self.last_run_id: str | None = None
        self.stop_detail: str | None = None
        self._wake_r: int | None = None
        self._wake_w: int | None = None
        self._startup_script_sha = _file_sha256(self.root / "scripts" / "release_checks.py")

    def _open_wake_pipe(self) -> None:
        if self._wake_r is not None:
            return
        read_fd, write_fd = os.pipe()
        os.set_blocking(read_fd, False)
        os.set_blocking(write_fd, False)
        self._wake_r = read_fd
        self._wake_w = write_fd

    def _close_wake_pipe(self) -> None:
        for attr in ("_wake_r", "_wake_w"):
            fd = getattr(self, attr)
            if fd is not None:
                setattr(self, attr, None)
                with contextlib.suppress(OSError):
                    os.close(fd)

    def _signal_wake(self) -> None:
        fd = self._wake_w
        if fd is not None:
            with contextlib.suppress(BlockingIOError, OSError):
                os.write(fd, b"w")

    def _drain_wake(self) -> None:
        fd = self._wake_r
        if fd is None:
            return
        while True:
            try:
                if not os.read(fd, 64):
                    return
            except (BlockingIOError, OSError):
                return

    def write(self) -> None:
        atomic_file.write_text(self.directory / RECORD_FILE, json.dumps(self.record, indent=1) + "\n",
                               encoding="utf-8")

    def publish_loop_state(self, state: str, *, active_run_id: str | None = None,
                           backoff_seconds: int = 0, next_run_unix_ms: int | None = None,
                           detail: str | None = None) -> None:
        pid = self.host_pid if self.host_pid is not None else os.getpid()
        document = {
            "schema": LOOP_SCHEMA,
            "check": self.check.id,
            "supervisor_pid": pid,
            "continuous": self.continuous,
            "state": state,
            "consecutive_failures": self.consecutive_failures,
            "backoff_seconds": backoff_seconds,
            "next_run_unix_ms": next_run_unix_ms,
            "active_run_id": active_run_id,
            "last_run_id": self.last_run_id,
            "last_commit": self.commit,
            "updated_unix_ms": self.clock_ms(),
            "detail": detail,
        }
        write_loop_state(self.home, self.check.id, document)
        self.published_loop_state = True

    def _redirect_output(self, path: Path) -> None:
        path.parent.mkdir(parents=True, exist_ok=True)
        with path.open("ab") as log:
            os.dup2(log.fileno(), 1)
            os.dup2(log.fileno(), 2)

    def begin(self, ready_socket: str | None) -> None:
        runs_directory = self.home / RUNS_DIRECTORY
        runs_directory.mkdir(parents=True, exist_ok=True)
        run_id = new_run_id(self.check.id)
        self.directory = runs_directory / run_id
        self.directory.mkdir()
        started = self.clock_ms()
        self.record = {
            "schema": RECORD_SCHEMA,
            "run_id": run_id,
            "check": self.check.id,
            "name": self.check.name["en"],
            "commit": self.commit,
            "runs": self.runs,
            "continuous": self.continuous,
            "requested_unix_ms": started,
            "started_unix_ms": started,
            "finished_unix_ms": None,
            "state": "running",
            "supervisor_pid": self.host_pid if self.host_pid is not None else os.getpid(),
            "detail": None,
            "attempts": [],
        }

        def publish(pid: int) -> None:
            self.host_pid = pid
            self.record["supervisor_pid"] = pid
            self.write()
            self.publish_loop_state("running", active_run_id=run_id)

        try:
            if self.host_pid is None:
                announce(ready_socket, publish)
            else:
                publish(self.host_pid)
        except BaseException:
            # A run the Mutator never acknowledged leaves nothing behind.
            shutil.rmtree(self.directory, ignore_errors=True)
            raise
        self.last_run_id = run_id

    def finish(self, state: str, detail: str | None = None) -> None:
        self.record["state"] = state
        self.record["finished_unix_ms"] = self.clock_ms()
        if detail:
            self.record["detail"] = detail
        self.write()

    def cancel(self, _number=None, _frame=None) -> None:
        # A second request while the first is honoured keeps its deadline.
        again = self.cancelled and _number is not None
        self.cancelled = True
        self._signal_wake()
        child = self.child
        if child is not None and child.returncode is None and not again:
            with contextlib.suppress(ProcessLookupError, PermissionError):
                os.killpg(child.pid, signal.SIGTERM)
            self.kill_at = time.monotonic() + CANCEL_GRACE_SECONDS
            signal.alarm(CANCEL_GRACE_SECONDS)

    def on_recheck(self, _number=None, _frame=None) -> None:
        self.recheck_requested = True
        self._signal_wake()

    def on_run_now(self, _number=None, _frame=None) -> None:
        self.run_now_requested = True
        self._signal_wake()

    def kill(self, _number=None, _frame=None) -> None:
        child = self.child
        if child is not None and child.returncode is None:
            with contextlib.suppress(ProcessLookupError, PermissionError):
                os.killpg(child.pid, signal.SIGKILL)
        if self.reaping:
            raise GraceOver

    def reap_after_cancel(self) -> None:
        """Wait for what a stopped command left behind, which may still be
        withdrawing its requests from SDScheduler, until the stop's grace ends;
        whatever outlasts it ends with this supervisor's sandbox."""
        if self.kill_at is None:
            self.kill_at = time.monotonic() + CANCEL_GRACE_SECONDS
        left = math.ceil(self.kill_at - time.monotonic())
        if left <= 0:
            return
        try:
            self.reaping = True
            signal.alarm(left)
            reap_descendants()
            signal.alarm(0)
        except GraceOver:
            pass
        finally:
            self.reaping = False

    def clear_retained(self) -> None:
        for relative, _ in RETAINED:
            path = self.root / relative
            if path.is_symlink() or path.is_file():
                path.unlink()
            elif path.is_dir():
                shutil.rmtree(path)

    def retain(self, destination: Path) -> dict[str, str]:
        moved = {}
        for relative, name in RETAINED:
            source = self.root / relative
            if source.is_dir() and not source.is_symlink():
                destination.mkdir(parents=True, exist_ok=True)
                shutil.move(os.fspath(source), os.fspath(destination / name))
                moved[os.fspath(source)] = os.fspath(destination / name)
        return moved

    def run_step(self, attempt: int, number: int, command: list[str]) -> dict:
        prefix = f"run-{attempt}-step-{number}"
        step = {"command": command, "started_unix_ms": self.clock_ms(), "finished_unix_ms": None,
                "exit_code": None, "log": f"{prefix}.log", "artifacts": None, "failures": []}
        self.record["attempts"][-1]["steps"].append(step)
        self.write()
        self.clear_retained()
        log = self.directory / step["log"]
        with log.open("wb") as output:  # atomic-write: exempt a command's output streams into its log while it runs
            try:
                self.child = subprocess.Popen(command, cwd=self.root, stdin=subprocess.DEVNULL, stdout=output,
                                              stderr=subprocess.STDOUT, start_new_session=True)
            except OSError as error:
                # A command that cannot start fails its run as one that ran
                # and failed would, saying why.
                step.update(exit_code=127, finished_unix_ms=self.clock_ms(),
                            failures=[clip(f"{command[0]} could not start: {error}")])
                self.write()
                return step
            if self.cancelled:
                # Asked to stop while the command was starting.
                self.cancel()
            exit_code = self.child.wait()
            if self.cancelled:
                self.reap_after_cancel()
        signal.alarm(0)
        self.child = None
        reap_finished()
        artifacts = self.directory / f"{prefix}-artifacts"
        try:
            moved = self.retain(artifacts)
        except OSError as error:
            moved = {}
            step["failures"].append(clip(f"the step's artifacts could not be kept: {error}"))
        if moved:
            step["artifacts"] = artifacts.name
        step["exit_code"] = exit_code
        step["finished_unix_ms"] = self.clock_ms()
        if exit_code != 0:
            # A stopped step keeps what its output already said had failed.
            step["failures"].extend(failure_lines(log, moved))
            if moved:
                step["failures"].extend(fresh_install_failures(artifacts))
            del step["failures"][MAX_FAILURE_LINES:]
        self.write()
        return step

    def verify_source(self) -> str | None:
        try:
            head = git_output(self.root, "rev-parse", "HEAD")
            changed = git_output(self.root, "status", "--porcelain", "--untracked-files=no")
        except subprocess.CalledProcessError as error:
            return f"Git could not read the check's worktree: {error.stderr.strip()}"
        if head != self.commit:
            return f"the check's worktree stands on {head}, not on {self.commit}"
        if changed:
            return "the check's worktree has changes to tracked files"
        return None

    def wait_before_next(self, delay_seconds: float, *, backoff: bool) -> bool:
        """Sleep between continuous iterations, waking immediately on SIGTERM,
        SIGUSR1 (loop turned off), SIGUSR2 (run now), or canonical moving to a
        newer commit."""
        self.run_now_requested = False
        if delay_seconds <= 0:
            return not self.cancelled and read_loop_want(self.home, self.check.id)
        self._open_wake_pipe()
        deadline_ms = self.clock_ms() + int(round(delay_seconds * 1000))
        if backoff:
            self.publish_loop_state(
                "backoff",
                active_run_id=None,
                backoff_seconds=int(round(delay_seconds)),
                next_run_unix_ms=deadline_ms,
            )
        while not self.cancelled:
            if not read_loop_want(self.home, self.check.id):
                return False
            if self.run_now_requested:
                self.run_now_requested = False
                return True
            target = self.head_reader(self.root)
            if target is not None and COMMIT.match(target) and target != self.commit:
                self.consecutive_failures = 0
                return True
            remaining = (deadline_ms - self.clock_ms()) / 1000.0
            if remaining <= 0:
                return True
            wait_for = min(remaining, self.backoff_poll_seconds)
            assert self._wake_r is not None
            with contextlib.suppress(InterruptedError, OSError):
                select.select([self._wake_r], [], [], max(0.0, wait_for))
            self._drain_wake()
        return False

    def prepare_next_iteration(self, *, own_output: bool) -> bool:
        """Advance the check's detached worktree to canonical's newest commit,
        clean untracked files, reload its check definition, and re-exec if
        scripts/release_checks.py itself changed."""
        target = self.head_reader(self.root)
        moved = False
        if target is not None and COMMIT.match(target) and target != self.commit:
            self.commit = target
            self.consecutive_failures = 0
            moved = True
        try:
            git_output(self.root, "checkout", "--quiet", "--detach", "--force", self.commit)
            git_output(self.root, "clean", "-f", "-d", "-q")
        except subprocess.CalledProcessError as error:
            self.stop_detail = f"could not prepare worktree at {short(self.commit)}: {error.stderr.strip()}"
            return False
        if moved:
            try:
                self.check = find_check(load_checks(self.root), self.check.id)
            except ReleaseCheckError as error:
                self.stop_detail = f"stopped continuous loop on {short(self.commit)}: {error}"
                return False
            script = self.root / "scripts" / "release_checks.py"
            new_sha = _file_sha256(script)
            if (self.exec_on_script_change and new_sha is not None
                    and new_sha != self._startup_script_sha
                    and _script_supports_continuous_exec(script)):
                if own_output:
                    self._redirect_output(loop_log_path(self.home, self.check.id))
                sys.stdout.flush()
                sys.stderr.flush()
                self._close_wake_pipe()
                os.execv(sys.executable, [
                    sys.executable, "-B", os.fspath(script),
                    "--home", os.fspath(self.home),
                    "supervise",
                    "--check", self.check.id,
                    "--runs", "1",
                    "--commit", self.commit,
                    "--continuous",
                    "--host-pid", str(self.host_pid or os.getpid()),
                    "--consecutive-failures", str(self.consecutive_failures),
                ])
        self.runs = 1
        return True

    def supervise(self, ready_socket: str | None, *, own_output: bool = True) -> int:
        """Run the check (once, or repeatedly while continuous mode is enabled)
        and record every run. `own_output` sends this process's own output to
        each run's supervisor log once published."""
        become_subreaper()
        self._open_wake_pipe()
        signal.signal(signal.SIGTERM, self.cancel)
        signal.signal(signal.SIGINT, self.cancel)
        signal.signal(signal.SIGALRM, self.kill)
        signal.signal(signal.SIGUSR1, self.on_recheck)
        signal.signal(signal.SIGUSR2, self.on_run_now)
        iterations = 0
        exit_status = 0
        try:
            while True:
                self.begin(ready_socket if iterations == 0 else None)
                if own_output:
                    self._redirect_output(self.directory / SUPERVISOR_LOG)
                try:
                    exit_status = self.run_attempts()
                except Exception as error:  # noqa: BLE001 - the record must say how the run ended
                    self.finish("failed", f"the supervisor failed: {error!r}; its supervisor.log has the details")
                    raise
                prune(self.home, self.check.id, self.commit)
                iterations += 1
                if self.cancelled:
                    return exit_status
                if self.max_iterations is not None and iterations >= self.max_iterations:
                    return exit_status
                if not read_loop_want(self.home, self.check.id):
                    return exit_status
                self.continuous = True
                if own_output:
                    self._redirect_output(loop_log_path(self.home, self.check.id))
                verdict = self.record.get("state")
                if verdict == "passed":
                    self.consecutive_failures = 0
                    keep_going = self.wait_before_next(self.pass_cooldown_seconds, backoff=False)
                else:
                    self.consecutive_failures += 1
                    delay = backoff_seconds_for(self.consecutive_failures, self.backoff_schedule)
                    keep_going = self.wait_before_next(delay, backoff=True)
                if not keep_going or self.cancelled:
                    return 0
                if not self.prepare_next_iteration(own_output=own_output):
                    return 0
        finally:
            if self.published_loop_state:
                with contextlib.suppress(OSError):
                    self.publish_loop_state(
                        "stopped",
                        active_run_id=None,
                        backoff_seconds=0,
                        next_run_unix_ms=None,
                        detail=self.stop_detail,
                    )
            self._close_wake_pipe()

    def run_attempts(self) -> int:
        prune(self.home, self.check.id, self.commit)
        problem = self.verify_source()
        if problem is not None:
            self.finish("failed", problem)
            return 1
        for attempt in range(1, self.runs + 1):
            self.record["attempts"].append({"number": attempt, "state": "running", "steps": []})
            passed = True
            for number, command in enumerate(self.check.steps, 1):
                if not self.cancelled:
                    step = self.run_step(attempt, number, command)
                if self.cancelled:
                    self.record["attempts"][-1]["state"] = "cancelled"
                    # A stop does not hide a failure an earlier run found.
                    if any(earlier["state"] == "failed" for earlier in self.record["attempts"]):
                        self.finish("failed", "stopped after one of its runs had failed")
                    else:
                        self.finish("cancelled")
                    return 0
                if step["exit_code"] != 0:
                    passed = False
                    break
            self.record["attempts"][-1]["state"] = "passed" if passed else "failed"
            problem = self.verify_source()
            if problem is not None:
                self.record["attempts"][-1]["state"] = "failed"
                self.finish("failed", f"the run changed its own source: {problem}")
                return 0
            self.write()
        failed = any(attempt["state"] == "failed" for attempt in self.record["attempts"])
        self.finish("failed" if failed else "passed")
        return 0


PR_SET_CHILD_SUBREAPER = 36


def become_subreaper() -> None:
    """Adopt what a command leaves behind, so a stop can wait for all of it."""
    with contextlib.suppress(OSError, AttributeError):
        ctypes.CDLL(None, use_errno=True).prctl(PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0)


def reap_finished() -> None:
    while True:
        try:
            pid, _ = os.waitpid(-1, os.WNOHANG)
        except ChildProcessError:
            return
        if pid == 0:
            return


def reap_descendants() -> None:
    while True:
        try:
            os.waitpid(-1, 0)
        except ChildProcessError:
            return


def announce(ready_socket: str | None, publish: Callable[[int], None]) -> None:
    """Learn this supervisor's host PID from the Mutator, publish the record with
    it, and acknowledge. The Mutator reads our PID through SO_PEERCRED; inside the
    sandbox's PID namespace `os.getpid()` is not the one it can signal."""
    if ready_socket is None:
        publish(os.getpid())
        return
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as peer:
        peer.connect(ready_socket)
        message = bytearray()
        while len(message) < 32:
            byte = peer.recv(1)
            if byte == b"\n":
                break
            if not byte:
                raise ReleaseCheckError("the Mutator ended before acknowledging the supervisor")
            message.extend(byte)
        if not message.isdigit() or int(message) <= 1:
            raise ReleaseCheckError("the Mutator sent an invalid supervisor PID")
        publish(int(message))
        peer.sendall(b"R")
        with contextlib.suppress(OSError):
            peer.shutdown(socket.SHUT_RDWR)


def prune_run_artifacts(home: Path, record: dict) -> bool:
    """Remove heavy step artifact directories from a kept run while preserving
    run.json, step logs, supervisor.log, and extracted failure lines."""
    directory = home / RUNS_DIRECTORY / record["run_id"]
    changed = False
    for attempt in record.get("attempts") or []:
        if not isinstance(attempt, dict):
            continue
        for step in attempt.get("steps") or []:
            if not isinstance(step, dict):
                continue
            artifacts_name = step.get("artifacts")
            if isinstance(artifacts_name, str) and artifacts_name and "/" not in artifacts_name and "\\" not in artifacts_name:
                target = directory / artifacts_name
                if target.is_dir() and not target.is_symlink():
                    shutil.rmtree(target, ignore_errors=True)
                step["artifacts"] = None
                step["artifacts_pruned"] = True
                changed = True
    if changed or (record.get("artifacts_pruned") is not True and any(
            isinstance(step, dict) and step.get("artifacts_pruned")
            for attempt in record.get("attempts") or []
            if isinstance(attempt, dict)
            for step in attempt.get("steps") or [])):
        record["artifacts_pruned"] = True
        with contextlib.suppress(OSError):
            atomic_file.write_text(directory / RECORD_FILE, json.dumps(record, indent=1) + "\n", encoding="utf-8")
        return True
    return False


def prune(home: Path, check_id: str, head: str | None = None) -> None:
    """Two-tier retention for a check's finished runs:
    - Keep every failed run on `head` (never deleted while canonical stands on it)
      and up to KEPT_FAILED_RUNS failed runs across older commits.
    - Keep full heavy artifacts only for the KEPT_FAILED_ARTIFACTS newest failed
      runs and KEPT_PASSED_ARTIFACTS newest passed runs; older kept runs keep
      run.json, logs and failure lines with `artifacts_pruned: true`.
    - Keep up to KEPT_RUNS newest non-failed finished runs, plus the newest
      decisive run overall and the newest passed run on `head`.
    - Persist pruned decisive outcome counts in stats/<check>.json so per-commit
      totals and Orange status survive pruning.
    """
    finished = [record for record in read_runs(home)
                if record.get("check") == check_id and record["state"] != "running"]
    decisive = next((record for record in finished if record["state"] in DECISIVE), None)
    newest_passed_on_head = next(
        (record for record in finished if record["state"] == "passed" and head is not None and record.get("commit") == head),
        None,
    )
    failed_runs = [record for record in finished if record["state"] == "failed"]
    other_runs = [record for record in finished if record["state"] != "failed"]
    deleted: set[str] = set()
    pruned_additions: dict[str, tuple[int, int]] = {}

    def delete_run(record: dict) -> None:
        run_id = record["run_id"]
        if run_id in deleted:
            return
        if record["state"] in DECISIVE:
            commit = record.get("commit")
            if isinstance(commit, str) and COMMIT.match(commit):
                passed, failed = run_outcome_counts(record)
                prev_p, prev_f = pruned_additions.get(commit, (0, 0))
                pruned_additions[commit] = (prev_p + passed, prev_f + failed)
        shutil.rmtree(home / RUNS_DIRECTORY / run_id, ignore_errors=True)
        deleted.add(run_id)

    for record in other_runs[KEPT_RUNS:]:
        if record is not decisive and record is not newest_passed_on_head:
            delete_run(record)

    for record in failed_runs[KEPT_FAILED_RUNS:]:
        if record is decisive:
            continue
        if head is not None and record.get("commit") == head:
            continue
        delete_run(record)

    if pruned_additions:
        record_pruned_outcomes(home, check_id, pruned_additions, keep_commit=head)

    kept_failed = [record for record in failed_runs if record["run_id"] not in deleted]
    for record in kept_failed[KEPT_FAILED_ARTIFACTS:]:
        prune_run_artifacts(home, record)

    kept_passed = [record for record in other_runs if record["state"] == "passed" and record["run_id"] not in deleted]
    for record in kept_passed[KEPT_PASSED_ARTIFACTS:]:
        prune_run_artifacts(home, record)




def home_of(arguments: argparse.Namespace) -> Path:
    return Path(arguments.home) if arguments.home else default_home(ROOT)


def resolve_commit_filter(raw: str | None) -> str | None:
    if raw is None:
        return None
    if raw == "HEAD":
        head = canonical_head(ROOT)
        if head is None:
            raise ReleaseCheckError("canonical's newest commit cannot be read from here; pass a full commit id")
        return head
    if not re.match(r"^[0-9a-f]{4,40}$", raw):
        raise ReleaseCheckError(f"--commit expects HEAD or 4-40 lowercase hex characters, got {raw!r}")
    return raw


def commit_matches(record_commit: object, target: str | None) -> bool:
    if target is None:
        return True
    return isinstance(record_commit, str) and record_commit.startswith(target)


def command_checks(arguments: argparse.Namespace) -> int:
    checks = load_checks(ROOT)
    if arguments.json:
        print(json.dumps([check.as_json() for check in checks], indent=1))
        return 0
    for check in checks:
        runs = " (several runs possible)" if check.repeatable else ""
        print(f"{check.id}: {check.name['en']}{runs}")
        print(f"  {check.description['en']}")
        for step in check.steps:
            print(f"  $ {' '.join(step)}")
    return 0


def command_status(arguments: argparse.Namespace) -> int:
    checks = load_checks(ROOT)
    home = home_of(arguments)
    runs = read_runs(home)
    head = canonical_head(ROOT)
    standings = []
    for check in checks:
        active = next((record for record in runs if record.get("check") == check.id and record["state"] == "running"), None)
        entry = standing(
            check.id,
            runs,
            head,
            pruned_stats=read_pruned_stats(home, check.id),
            loop=loop_summary(home, check.id, active),
        )
        standings.append(entry)
    if arguments.json:
        print(json.dumps({"canonical": head, "checks": standings}, indent=1))
        return 0
    print(f"Release Gate checks; canonical's newest commit is {short(head)}; runs are kept in {home / RUNS_DIRECTORY}")
    for check, entry in zip(checks, standings):
        last = entry["last"]
        said = describe_run_line(last) if last else "never finished a run"
        counts = entry["head_counts"]
        count_note = ""
        if head is not None and (counts["passed"] > 0 or counts["failed"] > 0):
            count_note = f" [{counts['passed']} passed, {counts['failed']} failed on {short(head)}]"
        print(f"  {entry['colour']:<6} {check.name['en']} ({check.id}): {said}{count_note}")
        if entry["active"]:
            print(f"         under way: {describe_run_line(entry['active'])}")
        loop = entry.get("loop") or {}
        phase = loop.get("phase")
        if phase == "running":
            print("         continuous loop: running")
        elif phase == "backoff":
            print(f"         continuous loop: waiting until {clock(loop.get('next_run_unix_ms'))} "
                  f"(after {loop.get('consecutive_failures', 0)} consecutive failures)")
        elif phase == "stopping":
            print("         continuous loop: stopping after current run")
        if entry["failed_runs_on_head"]:
            print(f"         failed runs on {short(head)}: {len(entry['failed_runs_on_head'])} "
                  f"(inspect with: release_checks.py failures {check.id} --commit {head})")
    return 0


def command_history(arguments: argparse.Namespace) -> int:
    home = home_of(arguments)
    target_commit = resolve_commit_filter(arguments.commit)
    runs = [
        record for record in read_runs(home)
        if record.get("check") == arguments.check
        and (not arguments.failed or record["state"] == "failed")
        and commit_matches(record.get("commit"), target_commit)
    ]
    if arguments.json:
        print(json.dumps(runs, indent=1))
        return 0
    if not runs:
        print(f"No matching run of {arguments.check} is kept in {home / RUNS_DIRECTORY}.")
        return 0
    for record in runs:
        print(describe_run_line(record))
    return 0


def command_failures(arguments: argparse.Namespace) -> int:
    home = home_of(arguments)
    target_commit = resolve_commit_filter(arguments.commit)
    head = canonical_head(ROOT)
    all_runs = read_runs(home)
    failed = [
        record for record in all_runs
        if record["state"] == "failed"
        and (arguments.check is None or record.get("check") == arguments.check)
        and commit_matches(record.get("commit"), target_commit)
    ]
    head_counts = None
    if arguments.check is not None and target_commit is not None and COMMIT.match(target_commit):
        pruned = read_pruned_stats(home, arguments.check)
        passed_total, failed_total = pruned.get(target_commit, (0, 0))
        for record in all_runs:
            if record.get("check") == arguments.check and record.get("commit") == target_commit and record["state"] in DECISIVE:
                passed, failed_n = run_outcome_counts(record)
                passed_total += passed
                failed_total += failed_n
        head_counts = {"passed": passed_total, "failed": failed_total}
    if arguments.json:
        enriched = []
        for record in failed:
            directory = home / RUNS_DIRECTORY / record["run_id"]
            logs = []
            artifacts = []
            for attempt in record.get("attempts") or []:
                for step in attempt.get("steps") or []:
                    if step.get("log"):
                        logs.append(os.fspath(directory / step["log"]))
                    if step.get("artifacts"):
                        artifacts.append(os.fspath(directory / step["artifacts"]))
            enriched.append({
                **record,
                "directory": os.fspath(directory),
                "logs": logs,
                "artifacts": artifacts,
                "failures": run_failures(record),
            })
        print(json.dumps({
            "canonical": head,
            "check": arguments.check,
            "commit": target_commit,
            "commit_totals": head_counts,
            "failed_runs": enriched,
        }, indent=1))
        return 0
    print(render_failures(home, failed, check_id=arguments.check, commit=target_commit,
                          head=head, head_counts=head_counts))
    return 0


def command_show(arguments: argparse.Namespace) -> int:
    home = home_of(arguments)
    record = read_record(run_dir(home, arguments.run))
    if record is None:
        raise ReleaseCheckError(f"the run {arguments.run} left no readable {RECORD_FILE}")
    if arguments.json:
        print(json.dumps(record, indent=1))
        return 0
    print(render_show(home, record))
    return 0


def command_supervise(arguments: argparse.Namespace) -> int:
    if not COMMIT.match(arguments.commit):
        raise ReleaseCheckError("--commit needs a full commit id")
    check = find_check(load_checks(ROOT), arguments.check)
    runs = 1 if arguments.continuous else (arguments.runs if check.repeatable else 1)
    if not 1 <= runs <= MAX_RUNS:
        raise ReleaseCheckError(f"--runs must lie between 1 and {MAX_RUNS}")
    if arguments.host_pid is not None and arguments.host_pid <= 1:
        raise ReleaseCheckError("--host-pid must be greater than 1")
    return Supervisor(
        ROOT,
        Path(arguments.home),
        check,
        runs,
        arguments.commit,
        continuous=arguments.continuous,
        host_pid=arguments.host_pid,
        consecutive_failures=arguments.consecutive_failures,
    ).supervise(arguments.ready_socket)


def parser() -> argparse.ArgumentParser:
    top = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    top.add_argument("--home", help="the Release Gate's directory (default: <git common dir>/seeddesk/release-checks)")
    commands = top.add_subparsers(dest="command", required=True)
    checks = commands.add_parser("checks", help="the checks config/release_checks.json declares")
    checks.add_argument("--json", action="store_true")
    checks.set_defaults(handler=command_checks)
    status = commands.add_parser("status", help="each check's colour, counts on HEAD, loop status and last run")
    status.add_argument("--json", action="store_true")
    status.set_defaults(handler=command_status)
    history = commands.add_parser("history", help="every kept run of one check, newest first")
    history.add_argument("check")
    history.add_argument("--failed", action="store_true", help="only failed runs")
    history.add_argument("--commit", help="filter by commit SHA prefix or HEAD")
    history.add_argument("--json", action="store_true")
    history.set_defaults(handler=command_history)
    failures = commands.add_parser("failures", help="every kept failed run, with failure breakdown, logs and artifacts")
    failures.add_argument("check", nargs="?", help="optional check id")
    failures.add_argument("--commit", help="filter by commit SHA prefix or HEAD")
    failures.add_argument("--json", action="store_true")
    failures.set_defaults(handler=command_failures)
    show = commands.add_parser("show", help="one run in full: verdict, steps, failures and logs")
    show.add_argument("run")
    show.add_argument("--json", action="store_true")
    show.set_defaults(handler=command_show)
    supervise = commands.add_parser("supervise", help="the Mutator's supervisor of one run or continuous loop")
    supervise.add_argument("--check", required=True)
    supervise.add_argument("--runs", type=int, default=1)
    supervise.add_argument("--commit", required=True)
    supervise.add_argument("--continuous", action="store_true")
    supervise.add_argument("--host-pid", type=int)
    supervise.add_argument("--consecutive-failures", type=int, default=0)
    supervise.add_argument("--ready-socket")
    supervise.set_defaults(handler=command_supervise)
    return top


def main_with(argv: list[str]) -> int:
    arguments = parser().parse_args(argv)
    if arguments.command == "supervise" and not arguments.home:
        print("supervise needs --home", file=sys.stderr)
        return 2
    try:
        return arguments.handler(arguments)
    except ReleaseCheckError as error:
        print(f"release_checks: {error}", file=sys.stderr)
        return 1
    except subprocess.CalledProcessError as error:
        print(f"release_checks: {' '.join(error.cmd)} failed: {(error.stderr or '').strip()}", file=sys.stderr)
        return 1


def main() -> int:
    return main_with(sys.argv[1:])


if __name__ == "__main__":
    sys.exit(main())
