#!/usr/bin/env python3
"""Append-only per-job trace writer.

This module never selects, skips, reorders, or judges work. Trace records
contain fixed code identities and monotonic timings, never command lines or
output. Writers append one bounded JSON line to
`SEEDDESK_GATE_PROGRESS_DIRECTORY/events.jsonl` for the enclosing job run
(read by `SDScheduler` for live failed-check counting and zero-test guards).
A running gate's progress is no trace: the gate reports it to its attempt in
`SDScheduler` (`sdscheduler_client.AttemptReporter`).
"""
from __future__ import annotations

import argparse
from contextlib import contextmanager
import hashlib
import json
import os
from pathlib import Path
import sys
import time

# cargo.sh deliberately enters this observer with Python's isolated mode.
sys.path.insert(0, os.fspath(Path(__file__).resolve().parent))
from process_scope import cancellation_boundary, command_main, supervise

DIRECTORY_ENV = "SEEDDESK_GATE_PROGRESS_DIRECTORY"
PARENT_ENV = "SEEDDESK_GATE_PROGRESS_PARENT"
ATTEMPT_ENV = "SEEDDESK_GATE_PROGRESS_ATTEMPT"
MAX_EVENT = 4096
MAX_TRACE = 32 * 1024 * 1024
ROOT_KEY = "gate"
ROOT_WORD = ("estimate", "jobs", "projection")
JOB_COUNT_FIELDS = ("pending", "running", "passed", "proven", "failed")
MAX_JOB_COUNT = 100_000


def valid_attempt(attempt: str) -> bool:
    return (
        1 <= len(attempt) <= 80
        and all(character in "abcdefghijklmnopqrstuvwxyz0123456789-_" for character in attempt)
    )


def key(parent: str, name: str) -> str:
    return hashlib.sha256((parent + "\0" + name).encode()).hexdigest()[:24]


def emit(event: str, **fields: object) -> None:
    directory = os.environ.get(DIRECTORY_ENV)
    if not directory:
        return
    record = dict(event=event, at=time.monotonic(), **fields)
    encoded = (json.dumps(record, separators=(",", ":")) + "\n").encode()
    if event == "vm_case_outcome" and len(encoded) > MAX_EVENT:
        # Bound the serialized event, including escaped/non-ASCII reasons,
        # while preserving the outcome itself in the trace.
        reason = record.get("reason")
        while isinstance(reason, str) and reason and len(encoded) > MAX_EVENT:
            reason = reason[:len(reason) // 2]
            record["reason"] = reason + " [truncated]"
            encoded = (json.dumps(record, separators=(",", ":")) + "\n").encode()
    if len(encoded) > MAX_EVENT:
        return
    try:
        fd = os.open(Path(directory) / "events.jsonl", os.O_WRONLY | os.O_APPEND)
        try:
            if (fields.get("key") == ROOT_KEY and event in ROOT_WORD) or os.fstat(fd).st_size < MAX_TRACE:
                os.write(fd, encoded)
        finally:
            os.close(fd)
    except OSError:
        pass


def category(name: str) -> str:
    name = name.lower()
    if "queue" in name or "slot" in name or "preflight" in name:
        return "setup"
    if "non-vm" in name:
        return "build"
    if "vm" in name or name.startswith(("vkms:", "full:", "desktop:", "mutator:")):
        return "vm"
    if "test" in name or "checks" in name:
        return "tests"
    return "build"


def start(name: str, *, parent: str | None = None, kind: str | None = None,
          check: str | None = None, repetition: int | None = None) -> str:
    """Begin one node. `check` names the `check_identity` this node executes."""
    parent = parent or os.environ.get(PARENT_ENV, ROOT_KEY)
    identifier = key(parent, name)
    identity: dict[str, object] = {} if check is None else {"check": check}
    if repetition is not None:
        identity["repetition"] = repetition
    emit("start", key=identifier, parent=parent, name=name[:256], kind=kind or category(name), **identity)
    return identifier


def finish(identifier: str, success: bool, outcome: str | None = None, *,
           memory_peak_bytes: int | None = None) -> None:
    emit("finish", key=identifier, success=success,
         **({} if outcome is None else {"outcome": outcome}),
         **({} if memory_peak_bytes is None else {"memory_peak_bytes": int(memory_peak_bytes)}))


@contextmanager
def span(name: str, *, kind: str | None = None, check: str | None = None,
         repetition: int | None = None):
    if not os.environ.get(DIRECTORY_ENV):
        yield
        return
    parent = os.environ.get(PARENT_ENV)
    identifier = start(name, kind=kind, check=check, repetition=repetition)
    os.environ[PARENT_ENV] = identifier
    outcome = "interrupted"
    try:
        yield
        outcome = "passed"
    except Exception:
        outcome = "failed"
        raise
    finally:
        if parent is None:
            os.environ.pop(PARENT_ENV, None)
        else:
            os.environ[PARENT_ENV] = parent
        finish(identifier, outcome == "passed", outcome if check is not None else None)


def estimate(remaining: float | None) -> None:
    emit("estimate", key=ROOT_KEY,
         remaining=None if remaining is None else round(max(0.0, float(remaining)), 1))


def jobs(counts: dict[str, int]) -> None:
    emit("jobs", key=ROOT_KEY, **{field: int(counts.get(field, 0)) for field in JOB_COUNT_FIELDS})


def projection(counts: dict[str, int] | None, remaining: float | None, *,
               updating: bool, reset: bool) -> None:
    emit("projection", key=ROOT_KEY, jobs=counts, remaining=remaining, updating=updating, reset=reset)


def valid_job_counts(event: dict) -> dict[str, int] | None:
    counts = {}
    for field in JOB_COUNT_FIELDS:
        value = event.get(field)
        if not isinstance(value, int) or isinstance(value, bool) or not 0 <= value <= MAX_JOB_COUNT:
            return None
        counts[field] = value
    return counts


def plan(names: list[str], *, workers: int = 1, prerequisites: dict | None = None,
         groups: dict | None = None, limits: dict | None = None) -> None:
    parent = os.environ.get(PARENT_ENV, ROOT_KEY)
    emit("plan", key=parent, workers=max(1, workers), limits=limits or {})
    for index, name in enumerate(names):
        emit("declare", key=key(parent, name), parent=parent, name=name[:256],
             kind=category(name), order=index,
             prerequisites=[key(parent, item) for item in (prerequisites or {}).get(name, [])],
             group=(groups or {}).get(name, ""))
    emit("planned", key=parent)


@cancellation_boundary
def command(name: str, arguments: list[str]) -> int:
    with span(name):
        completed = supervise(arguments)
        if completed.exit_code:
            raise SystemExit(completed.exit_code)
    return 0


def cargo_command(root: Path, arguments: list[str]) -> int:
    identity = []
    skip = False
    for argument in arguments[1:]:
        if skip:
            skip = False
            continue
        if argument in ("--target-dir", "--build-id", "--app-format-receipt-fd",
                        "--app-shared-test-receipt-fd", "--app-format-receipt-path",
                        "--app-shared-test-receipt-path"):
            skip = True
            continue
        identity.append(argument.replace(str(root), "$ROOT"))
    digest = hashlib.sha256(json.dumps(identity).encode()).hexdigest()[:16]
    operation = next((item for item in identity if item in ("test", "build", "clippy", "fmt", "make")), "work")
    os.environ["SEEDDESK_GATE_PROGRESS_CARGO_ACTIVE"] = "1"
    return command(f"Cargo {operation} {digest}", arguments)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    subparsers = parser.add_subparsers(dest="subcommand", required=True)
    run_parser = subparsers.add_parser("run")
    run_parser.add_argument("--name", required=True)
    run_parser.add_argument("arguments", nargs=argparse.REMAINDER)
    cargo_parser = subparsers.add_parser("cargo")
    cargo_parser.add_argument("--root", type=Path, required=True)
    cargo_parser.add_argument("arguments", nargs=argparse.REMAINDER)
    plan_parser = subparsers.add_parser("plan")
    plan_parser.add_argument("--workers", type=int, default=1)
    plan_parser.add_argument("names", nargs="+")
    parsed = parser.parse_args(argv)
    if parsed.subcommand == "plan":
        plan(parsed.names, workers=parsed.workers)
        return 0
    arguments = parsed.arguments[1:] if parsed.arguments[:1] == ["--"] else parsed.arguments
    if not arguments:
        parser.error("missing command")
    if parsed.subcommand == "cargo":
        return cargo_command(parsed.root.resolve(), arguments)
    return command(parsed.name, arguments)


if __name__ == "__main__":
    raise SystemExit(command_main(main))
