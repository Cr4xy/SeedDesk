#!/usr/bin/env python3
"""
Content-free collector fed by test_job_gate.py into checks.json for out-of-sandbox ingestion by
check_history.rs (read by check_history.py); collection failures never alter gate results and
unreadable counters stay absent, never 0.
Records check/step outcomes, repo-relative job reasons, cgroup I/O & QEMU drive stats, restored
flags, and thinned job_trace.estimate samples.
"""
from __future__ import annotations

import json
import math
import os
from pathlib import Path
import re
import atomic_file

SCHEMA = 1
FILE = "checks.json"
ROOT_KEY = "gate"
OUTCOMES = ("passed", "failed", "skipped", "interrupted")
FAILING = ("failed", "interrupted")
# How `bounded_scheduler` learned the host cannot run the rest of its schedule.
HOST_UNAVAILABLE = ("reported-by-task", "detected-by-scheduler", "launch-refused")
MAX_FAILURES = 4096
MAX_FAILED_STEPS = 64
MAX_LANE_BYTES = 256
MAX_IDENTITY_BYTES = 1024
VALID_TIERS = ("harness", "root", "app", "vm")
MAX_DEPTH = 64
LANE_SEPARATOR = " > "
# What a job gate says about its Test Jobs (`test_job_gate.py` emits these).
JOB_PLAN_EVENT = "job_plan"
JOB_PLANNED_EVENT = "job_planned"
JOB_STARTED_EVENT = "job_started"
JOB_FINISHED_EVENT = "job_finished"
#: What a job cost the machine besides time, emitted just before it finishes.
JOB_MEASURED_EVENT = "job_measured"
#: One guest a VM job booted and what it wrote to each drive.
JOB_VM_RUN_EVENT = "job_vm_run"
#: The job gate's own estimate of its remaining time (`job_trace.estimate`).
ESTIMATE_EVENT = "estimate"
#: How many of a gate's estimates its record keeps; `MAX_ESTIMATES` in
#: crates/seeddesk-workflow/src/check_history.rs bounds the same list.
MAX_ESTIMATES = 64
#: Longer than any gate runs: an estimate past it is not one.
MAX_ESTIMATE_SECONDS = 10_000_000
#: A job cgroup's counters.
IO_FIELDS = ("read_bytes", "written_bytes", "read_operations", "write_operations",
             "io_some_ms", "io_full_ms", "dirty_bytes")
#: One guest drive's counters, from QEMU's `query-blockstats`.
DRIVE_FIELDS = ("read_bytes", "written_bytes", "read_operations", "write_operations",
                "flush_operations")
#: Why a guest's drives went unread: QEMU had already exited when the harness
#: stopped the guest (a guest that powered itself off), or QEMU did not answer.
VM_UNOBSERVED = ("exited", "unanswered")
MAX_VM_RUNS = 8
MAX_VM_DRIVES = 8
MAX_VM_CASES = 32
MAX_COUNTER = (1 << 63) - 1
_VM_NAME = re.compile(r"[a-z0-9]+(?:[-_][a-z0-9]+)*\Z")
_DRIVE_NAME = re.compile(r"[A-Za-z0-9][A-Za-z0-9_.-]{0,63}\Z")
JOB_KINDS = ("build", "check", "format", "tests", "vm")
JOB_OUTCOMES = ("passed", "failed", "proven", "not-run", "interrupted", "skipped", "host-unavailable")
# Why a job was pending: SDScheduler's reason kinds (`gate_plan.Reason.kind`), the two reasons the
# gate itself adds, and why a build of an asset repository's apps runs a job
# (`scripts/asset_repository_build.py`): it serves an app the build installs.
REASON_KINDS = ("file", "pulled", "new", "definition", "dependency", "canonical",
                "handed-over", "every-job", "installation", "compiler", "host-needs")
MAX_JOBS = 4096
MAX_JOB_BYTES = 96
MAX_REASONS = 32
MAX_REASON_TEXT_BYTES = 256
_JOB_IDENTITY = re.compile(r"[a-z0-9]+(?:-[a-z0-9]+)*\Z")
# `job_trace.cargo_command` names a node after a digest of its arguments.
# The digest moves with every argument change, so a lane keeps the operation.
_CARGO_DIGEST = re.compile(r"(Cargo [a-z]+) [0-9a-f]{16}")


def _lane_text(names: list[str]) -> str:
    text = LANE_SEPARATOR.join(_CARGO_DIGEST.fullmatch(name).group(1) if _CARGO_DIGEST.fullmatch(name)
                               else name for name in names)
    # Lane names are written in code, but a record must stay a record of
    # names: nothing path-shaped and nothing outside printable ASCII.
    text = "".join(character if " " <= character <= "~" and character not in "/\\" else "_"
                   for character in text)
    return text[:MAX_LANE_BYTES]


def _count(value: object, maximum: int = MAX_JOBS) -> int | None:
    if isinstance(value, int) and not isinstance(value, bool) and 0 <= value <= maximum:
        return value
    return None


def _job_identity(value: object) -> str | None:
    if isinstance(value, str) and len(value) <= MAX_JOB_BYTES and _JOB_IDENTITY.match(value):
        return value
    return None


def valid_check_identity(value: object) -> str | None:
    """Match `crates/seeddesk-workflow/src/check_history.rs::valid_identity`."""
    if not isinstance(value, str) or len(value) > MAX_IDENTITY_BYTES:
        return None
    if not all("!" <= ch <= "~" for ch in value):
        return None
    tier, sep, body = value.partition(":")
    if not sep or tier not in VALID_TIERS or not body:
        return None
    return value


def _reason_text(value: object) -> str | None:
    """A reason's subject, group or change: printable ASCII and bounded. A
    subject that is a file is a path inside the repository, never one that
    leaves it."""
    if not isinstance(value, str) or not value or len(value) > MAX_REASON_TEXT_BYTES:
        return None
    if any(not " " <= character <= "~" for character in value) or "\\" in value:
        return None
    if value.startswith("/") or ".." in value.split("/"):
        return None
    return value


def _counter(value: object) -> int | None:
    if isinstance(value, int) and not isinstance(value, bool) and 0 <= value <= MAX_COUNTER:
        return value
    return None


def normalize_io(document: object) -> dict | None:
    if not isinstance(document, dict):
        return None
    io = {field: _counter(document.get(field)) for field in IO_FIELDS}
    io = {field: value for field, value in io.items() if value is not None}
    return io or None


def normalize_vm_run(document: object) -> dict | None:
    """One guest's drive counters as the VM harness records them, reduced to
    names written in code and counters; None when it is not one."""
    if not isinstance(document, dict):
        return None
    mode, cases = document.get("mode"), document.get("cases")
    if not (isinstance(mode, str) and len(mode) <= MAX_JOB_BYTES and _VM_NAME.match(mode)):
        return None
    if not isinstance(cases, list) or len(cases) > MAX_VM_CASES or not all(
            isinstance(case, str) and len(case) <= MAX_JOB_BYTES and _VM_NAME.match(case) for case in cases):
        return None
    incarnation = _counter(document.get("incarnation"))
    run: dict = {"mode": mode, "cases": list(cases), "incarnation": incarnation}
    drives = document.get("drives")
    if drives is None:
        reason = document.get("unobserved")
        if reason not in VM_UNOBSERVED:
            return None
        run["drives"] = None
        run["unobserved"] = reason
        return run
    if not isinstance(drives, list) or len(drives) > MAX_VM_DRIVES:
        return None
    normalized = []
    for drive in drives:
        if not isinstance(drive, dict):
            return None
        name = drive.get("drive")
        if not (isinstance(name, str) and _DRIVE_NAME.match(name)):
            return None
        entry = {"drive": name}
        for field in DRIVE_FIELDS:
            value = _counter(drive.get(field))
            if value is not None:
                entry[field] = value
        normalized.append(entry)
    run["drives"] = normalized
    return run


def _reason(document: object) -> dict | None:
    if not isinstance(document, dict) or document.get("kind") not in REASON_KINDS:
        return None
    reason = {"kind": document["kind"]}
    for field in ("subject", "group", "change"):
        if field in document:
            text = _reason_text(document[field])
            if text is None:
                return None
            reason[field] = text
    return reason


class Collector:
    """Feed it trace events in order; ask it for the attempt's document once."""

    def __init__(self) -> None:
        self.nodes: dict[str, tuple[str, str]] = {}
        self.running: dict[str, list[tuple[str, int | None, float]]] = {}
        self.failed_nodes: dict[str, float] = {}
        self.failed_below: set[str] = set()
        self.extra_failed_steps: list[str] = []
        self.executed: set[str] = set()
        self.durations: dict[str, list[float]] = {}
        self.failures: list[dict] = []
        self.dropped = 0
        self.skipped = 0
        self.unidentified = 0
        self.malformed = 0
        self.resumed = False
        self.origin: float | None = None
        self.last = 0.0
        self.host_unavailable: str | None = None
        # A job gate's Test Jobs, in the order it planned them.
        self.jobs: dict[str, dict] = {}
        self.jobs_dropped = 0
        self.proven_earlier: int | None = None
        # The gate's estimates as (when, remaining or None), oldest first.
        self.estimates: list[tuple[float, float | None]] = []

    def observe(self, event: dict) -> None:
        at = event.get("at")
        if not isinstance(at, (int, float)) or isinstance(at, bool) or not math.isfinite(at):
            self.malformed += 1
            return
        if self.origin is None:
            self.origin = at
        self.last = max(self.last, at)
        action = event.get("event")
        if action == JOB_PLAN_EVENT:
            proven = _count(event.get("proven_earlier"))
            if proven is not None:
                self.proven_earlier = proven
            return
        if action == JOB_PLANNED_EVENT:
            self._job_planned(event)
            return
        if action in (JOB_FINISHED_EVENT, JOB_STARTED_EVENT):
            self._job_moved(event, action)
            return
        if action == JOB_MEASURED_EVENT:
            self._job_measured(event)
            return
        if action == JOB_VM_RUN_EVENT:
            self._job_vm_run(event)
            return
        if action in (ESTIMATE_EVENT, "projection"):
            self._estimate(at, event.get("remaining"))
            return
        if action == "host_unavailable":
            reason = event.get("reason")
            if self.host_unavailable is None and reason in HOST_UNAVAILABLE:
                self.host_unavailable = reason
            return
        identifier = event.get("key")
        if not isinstance(identifier, str):
            return
        if action == "start":
            parent, name = event.get("parent"), event.get("name")
            if isinstance(parent, str) and isinstance(name, str):
                self.nodes[identifier] = (parent, name)
            check = event.get("check")
            repetition = event.get("repetition")
            if isinstance(check, str):
                self.running.setdefault(identifier, []).append(
                    (check, repetition if isinstance(repetition, int) and not isinstance(repetition, bool)
                     else None, at))
            elif event.get("kind") == "tests" and self.nodes.get(parent, ("", ""))[1].startswith("Rust tests "):
                # A libtest test whose package Cargo did not name to the runner.
                self.unidentified += 1
        elif action == "finish":
            executions = self.running.get(identifier)
            if executions:
                check, repetition, started = executions.pop(0)
                if not executions:
                    del self.running[identifier]
                outcome = event.get("outcome")
                if outcome not in OUTCOMES:
                    outcome = "passed" if event.get("success") is True else "failed"
                self._ended(identifier, check, repetition, started, at, outcome)
            elif event.get("success") is False:
                self.failed_nodes.setdefault(identifier, at)
                self._fails_parent(identifier)
        elif action == "reused" and event.get("resumed") is not False:
            self.resumed = True

    def _job_planned(self, event: dict) -> None:
        job = _job_identity(event.get("job"))
        kind = event.get("kind")
        if job is None or kind not in JOB_KINDS:
            return
        entry = self.jobs.get(job)
        if entry is None:
            if len(self.jobs) >= MAX_JOBS:
                self.jobs_dropped += 1
                return
            entry = self.jobs[job] = {"job": job, "kind": kind, "outcome": "not-run", "seconds": None,
                                      "reasons": [], "reasons_dropped": 0}
        # Measured afresh by the run this planning leads to.
        entry.update({"memory_peak_bytes": None, "io": None, "vm_runs": [], "vm_runs_dropped": 0,
                      "restored": None})
        # A job planned twice — a build the gate adds to hand its outputs
        # over — keeps both reasons.
        dropped = _count(event.get("reasons_dropped"), 1 << 31) or 0
        documents = event.get("reasons")
        for document in documents if isinstance(documents, list) else ():
            reason = _reason(document)
            if reason is None or len(entry["reasons"]) >= MAX_REASONS:
                dropped += 1
            elif reason not in entry["reasons"]:
                entry["reasons"].append(reason)
        entry["reasons_dropped"] = min(entry["reasons_dropped"] + dropped, 1 << 31)
        entry["outcome"] = "not-run"
        entry.pop("started", None)

    def _job_moved(self, event: dict, action: str) -> None:
        entry = self.jobs.get(_job_identity(event.get("job")) or "")
        if entry is None:
            return
        if action == JOB_STARTED_EVENT:
            entry["started"] = True
            return
        outcome = event.get("outcome")
        if outcome not in JOB_OUTCOMES:
            return
        entry["outcome"] = outcome
        seconds = event.get("seconds")
        if isinstance(seconds, (int, float)) and not isinstance(seconds, bool) \
                and math.isfinite(seconds) and seconds >= 0:
            entry["seconds"] = round(float(seconds), 3)
        entry.pop("started", None)

    def _job_measured(self, event: dict) -> None:
        entry = self.jobs.get(_job_identity(event.get("job")) or "")
        if entry is None:
            return
        peak = _counter(event.get("memory_peak_bytes"))
        if peak:
            entry["memory_peak_bytes"] = peak
        entry["io"] = normalize_io(event.get("io"))
        restored = event.get("restored")
        entry["restored"] = restored if isinstance(restored, bool) else None
        entry["vm_runs_dropped"] = min(entry["vm_runs_dropped"] + (_count(event.get("vm_runs_dropped"), 1 << 31)
                                                                    or 0), 1 << 31)

    def _job_vm_run(self, event: dict) -> None:
        entry = self.jobs.get(_job_identity(event.get("job")) or "")
        if entry is None:
            return
        run = normalize_vm_run(event.get("run"))
        if run is None or len(entry["vm_runs"]) >= MAX_VM_RUNS:
            entry["vm_runs_dropped"] = min(entry["vm_runs_dropped"] + 1, 1 << 31)
            return
        entry["vm_runs"].append(run)

    def observe_job_checks(self, job_id: str, checks: object, *, at: float | None = None) -> None:
        if not isinstance(checks, dict):
            return
        if isinstance(at, (int, float)) and not isinstance(at, bool) and math.isfinite(at):
            if self.origin is None:
                self.origin = float(at)
            self.last = max(self.last, float(at))
        skipped = _count(checks.get("skipped"), 1 << 31)
        if skipped is not None:
            self.skipped += skipped
        unidentified = _count(checks.get("unidentified"), 1 << 31)
        if unidentified is not None:
            self.unidentified += unidentified
        executed = checks.get("executed")
        if isinstance(executed, list):
            for item in executed:
                ident = valid_check_identity(item)
                if ident is not None:
                    self.executed.add(ident)
        durations = checks.get("durations")
        if isinstance(durations, dict):
            for key, raw in durations.items():
                ident = valid_check_identity(key)
                if ident is None or not isinstance(raw, (list, tuple)) or len(raw) != 2:
                    continue
                secs, cnt = raw[0], raw[1]
                if (isinstance(secs, (int, float)) and not isinstance(secs, bool)
                        and math.isfinite(secs) and secs >= 0.0
                        and isinstance(cnt, int) and not isinstance(cnt, bool) and cnt > 0):
                    spent = self.durations.setdefault(ident, [0.0, 0])
                    spent[0] += float(secs)
                    spent[1] += cnt
        failures_dropped = _count(checks.get("failures_dropped"), 1 << 31)
        if failures_dropped is not None:
            self.dropped += failures_dropped
        failures = checks.get("failures")
        if isinstance(failures, list):
            for raw_failure in failures:
                if not isinstance(raw_failure, dict):
                    continue
                ident = valid_check_identity(raw_failure.get("check"))
                outcome = raw_failure.get("outcome")
                if ident is None or outcome not in FAILING:
                    continue
                if len(self.failures) >= MAX_FAILURES:
                    self.dropped += 1
                    continue
                raw_lane = raw_failure.get("lane")
                lane_parts = [job_id]
                if isinstance(raw_lane, str) and raw_lane:
                    lane_parts.append(raw_lane)
                rep = raw_failure.get("repetition")
                repetition = rep if isinstance(rep, int) and not isinstance(rep, bool) else None
                raw_offset = raw_failure.get("offset_seconds")
                if (isinstance(raw_offset, (int, float)) and not isinstance(raw_offset, bool)
                        and math.isfinite(raw_offset) and raw_offset >= 0.0):
                    offset = round(float(raw_offset), 3)
                elif isinstance(at, (int, float)) and not isinstance(at, bool) and math.isfinite(at):
                    offset = round(max(0.0, float(at) - (self.origin or float(at))), 3)
                else:
                    offset = 0.0
                self.failures.append({
                    "check": ident,
                    "outcome": outcome,
                    "lane": _lane_text(lane_parts),
                    "qualification": False,
                    "repetition": repetition,
                    "offset_seconds": offset,
                    "changed_in_range": None,
                })
        failed_steps = checks.get("failed_steps")
        if isinstance(failed_steps, list):
            for raw_step in failed_steps:
                if not isinstance(raw_step, str):
                    continue
                parts = [job_id, raw_step] if raw_step else [job_id]
                step_text = _lane_text(parts)
                if step_text and step_text not in self.extra_failed_steps and len(self.extra_failed_steps) < MAX_FAILED_STEPS:
                    self.extra_failed_steps.append(step_text)

    def observe_job_telemetry(self, job_id: str, telemetry: object, *, at: float | None = None) -> None:
        if not isinstance(telemetry, dict):
            return
        now = float(at) if isinstance(at, (int, float)) and not isinstance(at, bool) and math.isfinite(at) else 0.0
        vm_runs = telemetry.get("vm_runs")
        if isinstance(vm_runs, list):
            for run in vm_runs:
                self._job_vm_run({"job": job_id, "run": run})
        peak = telemetry.get("memory_peak_bytes")
        if peak is None:
            peak = telemetry.get("ram_peak_bytes")
        has_measure = (
            peak is not None
            or telemetry.get("io") is not None
            or telemetry.get("restored") is not None
            or telemetry.get("vm_runs_dropped") is not None
        )
        if has_measure:
            self._job_measured({
                "job": job_id,
                "memory_peak_bytes": peak,
                "io": telemetry.get("io"),
                "restored": telemetry.get("restored"),
                "vm_runs_dropped": telemetry.get("vm_runs_dropped"),
            })
        checks = telemetry.get("checks")
        if isinstance(checks, dict):
            self.observe_job_checks(job_id, checks, at=now if at is not None else None)

    def _estimate(self, at: float, remaining: object) -> None:
        if remaining is not None and not (isinstance(remaining, (int, float)) and not isinstance(remaining, bool)
                                          and math.isfinite(remaining) and 0 <= remaining <= MAX_ESTIMATE_SECONDS):
            return
        self.estimates.append((at, None if remaining is None else float(remaining)))
        # A gate estimates every few seconds for as long as it runs; keeping
        # every other one keeps them spread as evenly while bounding a gate
        # that runs for days.
        if len(self.estimates) > 16 * MAX_ESTIMATES:
            self.estimates = self.estimates[::2]

    def _estimates_document(self) -> dict | None:
        if not self.estimates:
            return None
        origin = self.origin if self.origin is not None else self.estimates[0][0]
        return {
            "samples": [[round(at - origin, 1), None if remaining is None else round(remaining, 1)]
                        for at, remaining in thin(self.estimates, MAX_ESTIMATES)],
            "seconds": round(self.last - origin, 1),
        }

    def _jobs_document(self) -> dict | None:
        if not self.jobs and self.proven_earlier is None:
            return None
        ran = []
        for entry in self.jobs.values():
            entry = dict(entry)
            # Started and never finished: its process stopped under it.
            if entry.pop("started", False):
                entry["outcome"] = "interrupted"
            ran.append(entry)
        return {"proven_earlier": self.proven_earlier or 0, "ran": ran, "dropped": self.jobs_dropped}

    def _fails_parent(self, identifier: str) -> None:
        parent = self.nodes.get(identifier)
        if parent is not None:
            self.failed_below.add(parent[0])

    def _ancestors(self, identifier: str) -> list[str]:
        chain, current = [], self.nodes.get(identifier, ("", ""))[0]
        while current and current != ROOT_KEY and len(chain) < MAX_DEPTH:
            chain.append(current)
            current = self.nodes.get(current, ("", ""))[0]
        return chain

    def lane(self, identifier: str, *, including: bool = False) -> str:
        chain = self._ancestors(identifier)[::-1]
        if including:
            chain.append(identifier)
        return _lane_text([self.nodes[node][1] for node in chain if node in self.nodes])

    def _ended(self, identifier: str, check: str, repetition: int | None, started: float,
               at: float, outcome: str) -> None:
        if outcome in FAILING:
            self._fails_parent(identifier)
        if outcome == "skipped":
            self.skipped += 1
            return
        self.executed.add(check)
        if outcome != "interrupted":
            spent = self.durations.setdefault(check, [0.0, 0])
            spent[0] += max(0.0, at - started)
            spent[1] += 1
        if outcome in FAILING:
            self._failure(check, outcome, identifier, repetition, at)

    def _failure(self, check: str, outcome: str, identifier: str, repetition: int | None,
                 at: float) -> None:
        if len(self.failures) >= MAX_FAILURES:
            self.dropped += 1
            return
        # `qualification` and `changed_in_range` are what the retired
        # admission lane added. Every reader of this record still requires the
        # first and reads the second, so they stay, always false and unknown.
        self.failures.append({"check": check, "outcome": outcome, "lane": self.lane(identifier),
                              "qualification": False, "repetition": repetition,
                              "offset_seconds": round(max(0.0, at - (self.origin or at)), 3),
                              "changed_in_range": None})

    def document(self, *, attempt: str, scope: str, exit_status: int | None, signal: int | None,
                 truncated: bool, host: dict, durations: bool) -> dict:
        # Still running when the attempt ended: its process stopped under it.
        for identifier, executions in list(self.running.items()):
            for check, repetition, started in executions:
                self._ended(identifier, check, repetition, started, self.last, "interrupted")
        self.running.clear()
        failures = sorted((dict(failure) for failure in self.failures),
                          key=lambda failure: failure["offset_seconds"])
        steps = sorted((at, identifier) for identifier, at in self.failed_nodes.items()
                       if identifier not in self.failed_below)
        failed_step_names = [self.lane(identifier, including=True) for _, identifier in steps[:MAX_FAILED_STEPS]]
        for extra_step in self.extra_failed_steps:
            if len(failed_step_names) >= MAX_FAILED_STEPS:
                break
            if extra_step not in failed_step_names:
                failed_step_names.append(extra_step)
        document = {
            "schema": SCHEMA,
            "attempt": attempt,
            "scope": scope,
            "exit_status": exit_status,
            "signal": signal or None,
            "complete": not truncated and not self.malformed,
            "resumed": self.resumed,
            "executed": sorted(self.executed),
            "skipped": self.skipped,
            "unidentified": self.unidentified,
            "failures": failures,
            "failures_dropped": self.dropped,
            "failed_steps": failed_step_names,
            # What the retired admission lane decided; no gate decides it now.
            "qualification": None,
            "host": {**host, "unavailable": self.host_unavailable},
        }
        jobs = self._jobs_document()
        if jobs is not None:
            document["jobs"] = jobs
        estimates = self._estimates_document()
        if estimates is not None:
            document["estimates"] = estimates
        if durations:
            document["durations"] = {check: [round(seconds, 3), count]
                                     for check, (seconds, count) in sorted(self.durations.items())}
        return document


def thin(samples: list[tuple[float, float | None]], limit: int) -> list[tuple[float, float | None]]:
    """Returns up to limit oldest-first samples by picking at each evenly spaced timestamp the
    latest sample at or before it (matching what a watcher saw), always keeping first and last.
    """

    if len(samples) <= limit:
        return list(samples)
    first, last = samples[0][0], samples[-1][0]
    chosen: list[int] = []
    index = 0
    for step in range(limit):
        moment = last if step == limit - 1 else first + (last - first) * step / (limit - 1)
        while index + 1 < len(samples) and samples[index + 1][0] <= moment:
            index += 1
        if not chosen or chosen[-1] != index:
            chosen.append(index)
    return [samples[index] for index in chosen]


def oom_kills() -> tuple[int, dict[str, int]] | None:
    """Returns (host_oom_kills, background_cgroup_memory_events) so host_facts can separate
    host-wide OOMs from job/test cgroup-ceiling kills; None if host count is unreadable.
    """
    try:
        with open("/proc/vmstat", encoding="ascii") as stream:
            for line in stream:
                name, _, value = line.partition(" ")
                if name == "oom_kill":
                    return int(value), background_events()
    except (OSError, ValueError):
        pass
    return None


#: Mirrors crates/seeddesk-core::BACKGROUND_WORK_SERVICE_NAME and gate_slots::TEST_WORKER_CGROUP_ENV
#: without importing them so gate fixture closures don't pull in Test Worker Pool;
#: tests/vm/test_check_history.py verifies sync.
BACKGROUND_GROUP = "seeddesk-background-work.service"
BACKGROUND_GROUP_ENV = "SEEDDESK_TEST_WORKER_CGROUP"


def background_events(root: Path = Path("/sys/fs/cgroup")) -> dict[str, int]:
    """Reads SeedDesk background-group cgroup memory events (including child job/test cgroups) from
    cgroup root or system.slice per systemd placement; empty if unreadable.
    """
    declared = os.environ.get(BACKGROUND_GROUP_ENV)
    groups = [Path(declared)] if declared else [root / BACKGROUND_GROUP, root / "system.slice" / BACKGROUND_GROUP]
    for group in groups:
        events = {}
        try:
            text = (group / "memory.events").read_text(encoding="ascii")
        except OSError:
            continue
        for line in text.splitlines():
            name, _, count = line.partition(" ")
            if count.strip().isdigit():
                events[name] = int(count)
        return events
    return {}


def free_bytes(path: Path) -> int | None:
    try:
        status = os.statvfs(path)
    except OSError:
        return None
    return status.f_bavail * status.f_frsize


def host_facts(root: Path, oom_kills_before: tuple[int, dict[str, int]] | None) -> dict:
    """Measures host facts without drawing conclusions: host oom_kills excludes background-cgroup
    kills when a job/test memory ceiling was reached (those are per-job/test failures, even if host
    also ran out).
    """
    after = oom_kills()
    if after is None or oom_kills_before is None or after[0] < oom_kills_before[0]:
        return {"oom_kills": None, "free_bytes": free_bytes(root)}
    kills = after[0] - oom_kills_before[0]
    (_, before_events), (_, after_events) = oom_kills_before, after
    if after_events.get("oom", 0) > before_events.get("oom", 0):
        kills -= max(0, after_events.get("oom_kill", 0) - before_events.get("oom_kill", 0))
    return {"oom_kills": max(0, kills), "free_bytes": free_bytes(root)}


def write(directory: Path, document: dict) -> None:
    temporary = directory / (FILE + ".tmp")
    atomic_file.write_text(temporary, json.dumps(document, separators=(",", ":")) + "\n", encoding="utf-8")
    temporary.replace(directory / FILE)
