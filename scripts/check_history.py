#!/usr/bin/env python3
"""What the repository's check history says about each check at HEAD.

Every authoritative gate — a chat's `make check` and every merge-manager
validation — leaves one `run` record and one `failure` record per failing
check execution in `<git common dir>/seeddesk/check-history/`
(`crates/seeddesk-workflow/src/check_history.rs`). This command reads them and reports, for every
check identity that exists at the current HEAD, how often it ran, over what
period, how often it failed and how those failures classify, and which checks
never failed, ranked by what they cost in the newest complete run that
passed: a full-route gate before the job gate, a Full Repository run
(`make test-all-profile`) since.

Only this report classifies. The records hold raw facts, and the classes
below are this reader's reading of them, in this order of precedence:

``qualification``  one of the admission repetitions of a new or changed check
``interrupted``    still running when its process stopped
``host``           its run recorded a host-unusable finding or an OOM kill
                   that no job's or test's own memory ceiling explains
``flake``          the same check passed in a later run of the same commit
``cascade``        one of at least ``--cascade`` failures in one lane of one run
``writing``        failed in the chat whose own range added or changed it
``catch``          none of the above

A check that never ran at all is not a check that never failed, and neither
is one that ran on no route in the period: the report counts runs from the
executed sets, never from the absence of failures. Nothing reads this report
to decide anything; it is for people deciding what to change.

The Mutator's builds of asset repositories' apps are recorded in the same
history under the source `app-repository-build`, as they go
(`crates/seeddesk-workflow/src/check_history/builds.rs`). They run no gate's checks, so the report
leaves them out; `--builds` lists them instead, newest first: why each
started, which job runs now and for how long or that none does while it waits
for the Test Worker Pool, which jobs earlier gates had proved, and how it
ended and what became of its result.

``--estimates`` reports something else from the same records: how far each
passing job gate's own estimate of its remaining time put its end from where
it ended, at a tenth, a quarter, half, three quarters and nine tenths of its
life since its first estimate. That is the measure of a change to the
estimate (`estimate_remaining` in `scripts/test_job_gate.py`). With
``--trace`` it reads retained gate-progress traces instead
(`.artifacts/gate-progress/<attempt>/` in any checkout), which hold the same
estimates for attempts from before the history kept them.

``--job-cost JOB ...`` says what named Test Jobs cost the gates of a window
(``--since``, ``--until``, ``--source``): in how many gates each was pending
and how it ended there, how many of its runs took another checkout's outputs
from the store instead of producing them, its wall seconds, and its CPU — each
run's seconds times the CPUs the Test Worker Pool measured its job keeping
busy on average over its recent passing runs (`mean_average_cpus`), a
restoration's by its own `<job>:restore` record — in total and per gate.
``--with`` says in how many of those gates other jobs ran too and prices the
union of runs with and without any of them, and their pending consumer union
(including not-run, excluding proven), each counted once; ``--reasons``
splits its runs and their CPU by why they ran, followed back through the jobs
that pulled them in, and ``--paths`` says which of them changes below the
named paths alone made pending. It reads the pool's shared file without
writing or locking it, and works from the read-only canonical copy as well as
from a checkout.

``--host-cost --since 7d`` summarises every job kind's wall-hours,
CPU-hours, peak-memory-hours, GiB per busy CPU and host writes per day,
and per-gate cost distributions by source. It counts work in completed
gates, including failed work; current pool averages price CPU and fill
gaps in older memory/write records. Coverage and hourly completion rates
include idle hours and make missing measurements explicit.

``--merge-reruns`` says how much of the Merge Manager's job time in a window
(``--since``, ``--until``) re-ran jobs the merged proposal's own chat had
already run in its gates, how much ran jobs none of them ran, and how much
took outputs from another checkout's build. It compares only validations
that merged exactly one proposal, finds that proposal and its own commits in
the repository's Git history, and so needs a checkout rather than the
read-only canonical copy. It is the measure of a chat's gate going on with
canonical as it stands (``SEEDDESK_GATE_CANONICAL_REFRESH`` in
`scripts/test_job_gate.py`): compare a window before such gates with one
after.
"""
from __future__ import annotations

import argparse
from collections import Counter, defaultdict
from dataclasses import dataclass, field
import datetime
import json
import math
import os
from pathlib import Path
import fnmatch
import re
import statistics
import subprocess
import sys
import time
from typing import Callable, Iterator

ROOT = Path(__file__).resolve().parents[1]
sys.path.insert(0, os.fspath(ROOT / "scripts"))

import check_identity  # noqa: E402
from repository_state import pool_file, shared_state  # noqa: E402

SCHEMA = 1
DIRECTORY_NAME = "check-history"
#: The source a build of an asset repository's apps records under
#: (`BUILD_SOURCE` in `crates/seeddesk-workflow/src/check_history/builds.rs`).
BUILD_SOURCE = "app-repository-build"
CLASSES = ("catch", "flake", "cascade", "writing", "qualification", "interrupted", "host")
DEFAULT_CASCADE = 3


def default_history(root: Path) -> Path:
    return shared_state(root) / DIRECTORY_NAME


def container(identity: str) -> str:
    """Returns the schedulable test unit for a check identity: a VM case is its own unit, while
    other tiers group checks into a harness module or Rust package.
    """
    tier, _, body = identity.partition(":")
    if tier == "harness":
        return f"{tier}:{body.split('.', 1)[0]}"
    if tier == "vm":
        return identity
    return f"{tier}:{body.split('::', 1)[0]}"


def iter_records(history: Path) -> Iterator[dict]:
    """Stream the history; host summaries need no check failures in memory."""
    try:
        months = sorted(path for path in history.iterdir() if path.suffix == ".jsonl")
    except FileNotFoundError:
        return
    for month in months:
        with month.open(encoding="utf-8", errors="replace") as stream:
            for line in stream:
                try:
                    record = json.loads(line)
                except ValueError:
                    continue
                if isinstance(record, dict) and record.get("schema") == SCHEMA:
                    yield record


def read_records(history: Path) -> list[dict]:
    return list(iter_records(history))


def read_set(history: Path, digest: str) -> frozenset[str]:
    identities: set[str] = set()
    manifest = (history / "sets" / f"{digest}.txt").read_text(encoding="utf-8")
    for chunk in manifest.split():
        identities.update((history / "chunks" / f"{chunk}.txt").read_text(encoding="utf-8").split())
    return frozenset(identities)


def read_costs(history: Path) -> dict | None:
    try:
        document = json.loads((history / "costs.json").read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return None
    return document if isinstance(document, dict) and document.get("schema") == SCHEMA else None




def _tracked(root: Path, *patterns: str) -> list[str]:
    output = subprocess.run(["git", "-C", os.fspath(root), "ls-files", "-z", "--", *patterns],
                            check=True, capture_output=True).stdout
    return [entry.decode("utf-8", errors="replace") for entry in output.split(b"\0") if entry]


def checks_at_head(root: Path) -> set[str]:

    identities: set[str] = set()
    for path in _tracked(root, "tests/vm/test_*.py", "root/tests/test_*.py"):
        if "/" in path.removeprefix("tests/vm/").removeprefix("root/tests/"):
            continue
        source = (root / path).read_text(encoding="utf-8", errors="replace")
        identities.update(check.identity for check in check_identity.harness_checks(path, source)
                          if check.excluded is None)
    registry = root / check_identity.REGISTRY_PATH
    if registry.is_file():
        for declaration in check_identity.vm_case_declarations(registry.read_text(encoding="utf-8")):
            check = check_identity.vm_check(declaration, source_path=check_identity.REGISTRY_PATH)
            if check.excluded is None:
                identities.add(check.identity)
    owners: dict[Path, tuple[str, str, Path] | None] = {}
    modules = check_identity.RustModules(root, "HEAD")
    try:
        for path in _tracked(root, "*.rs"):
            directory = (root / path).parent
            if directory not in owners:
                owners[directory] = check_identity.cargo_package(root, path)
            owner = owners[directory]
            if owner is None:
                continue
            package, tier, package_directory = owner
            relative = package_directory.relative_to(root).as_posix()
            relative = "" if relative == "." else relative
            module = modules.module(relative, path, at_base=False)
            if module is None:
                continue
            source = (root / path).read_text(encoding="utf-8", errors="replace")
            identities.update(check.identity for check in check_identity.rust_checks(
                path, source, package=package, tier=tier, container=package, module=module)
                if check.excluded is None)
    finally:
        modules.close()
    return identities


def _contains(root: Path, commit: str) -> bool:
    return subprocess.run(["git", "-C", os.fspath(root), "merge-base", "--is-ancestor", commit, "HEAD"],
                          capture_output=True).returncode == 0


def ran_every_check(run: dict) -> bool:
    """True if a run aimed to execute every check: scope=='full' (make test-all-profile) or legacy
    route=='full'; scope=='jobs' only ran pending jobs, so its executed set is incomplete.
    """
    return run.get("scope") == "full" or run.get("route") == "full"


def executed_at_head(root: Path, history: Path, runs: list[dict], scanned: set[str],
                     *, candidates: int = 200) -> tuple[set[str], str | None]:
    """Checks executed by the newest clean full run whose unit still exists at HEAD, recovering
    macro-generated tests and inherited test methods missed by static scanning.
    """
    units = {container(identity) for identity in scanned}
    ordered = sorted((run for run in runs if ran_every_check(run) and run.get("verdict") == "passed"
                      and run.get("observation") == "complete" and isinstance(run.get("executed_set"), str)),
                     key=lambda run: -run.get("ended_unix_ms", 0))
    for run in ordered[:candidates]:
        if not isinstance(run.get("commit"), str) or not _contains(root, run["commit"]):
            continue
        try:
            executed = read_set(history, run["executed_set"])
        except OSError:
            continue
        return {identity for identity in executed if container(identity) in units}, run["run"]
    return set(), None




@dataclass
class Check:
    runs: int = 0
    first: int | None = None
    last: int | None = None
    failures: Counter = field(default_factory=Counter)

    def ran(self, count: int, first: int, last: int) -> None:
        self.runs += count
        self.first = first if self.first is None else min(self.first, first)
        self.last = last if self.last is None else max(self.last, last)

    @property
    def failed(self) -> int:
        return sum(count for name, count in self.failures.items() if name not in ("interrupted",))


def classify(failures: list[dict], runs: dict[str, dict], passes_after: dict, cascade: int) -> list[str]:
    lanes = Counter((failure["run"], failure.get("lane")) for failure in failures)
    classes = []
    for failure in failures:
        run = runs.get(failure["run"], {})
        host = run.get("host") or {}
        if failure.get("qualification"):
            classes.append("qualification")
        elif failure.get("outcome") == "interrupted":
            classes.append("interrupted")
        elif run.get("host_unusable") or (host.get("oom_kills") or 0) > 0:
            classes.append("host")
        elif passes_after(failure):
            classes.append("flake")
        elif lanes[(failure["run"], failure.get("lane"))] >= cascade:
            classes.append("cascade")
        elif failure.get("source") == "chat" and failure.get("changed_in_range") is True:
            classes.append("writing")
        else:
            classes.append("catch")
    return classes


def in_window(ended_unix_ms: object, since_ms: int | None, until_ms: int | None) -> bool:

    ended = ended_unix_ms if isinstance(ended_unix_ms, int) and not isinstance(ended_unix_ms, bool) else 0
    return (since_ms is None or ended >= since_ms) and (until_ms is None or ended < until_ms)


def analyse(history: Path, inventory: set[str], *, since_ms: int | None = None, until_ms: int | None = None,
            cascade: int = DEFAULT_CASCADE) -> dict:
    records = read_records(history)
    runs = {record["run"]: record for record in records
            if record.get("record") == "run" and isinstance(record.get("run"), str)
            and record.get("source") != BUILD_SOURCE
            and in_window(record.get("ended_unix_ms"), since_ms, until_ms)}
    failures = [record for record in records
                if record.get("record") == "failure" and record.get("run") in runs
                and isinstance(record.get("check"), str)]
    sets: dict[str, frozenset[str]] = {}
    by_set: dict[str, list[dict]] = defaultdict(list)
    unreadable_sets = 0
    for run in runs.values():
        digest = run.get("executed_set")
        if isinstance(digest, str):
            by_set[digest].append(run)
    for digest in by_set:
        try:
            sets[digest] = read_set(history, digest)
        except OSError:
            unreadable_sets += 1
    checks: dict[str, Check] = defaultdict(Check)
    for digest, members in by_set.items():
        if digest not in sets:
            continue
        ended = [run.get("ended_unix_ms", 0) for run in members]
        for identity in sets[digest]:
            checks[identity].ran(len(members), min(ended), max(ended))

    failed_in = {(failure["run"], failure["check"]) for failure in failures
                 if not failure.get("qualification")}
    by_commit: dict[str, list[dict]] = defaultdict(list)
    for run in runs.values():
        by_commit[run.get("commit")].append(run)

    def passes_after(failure: dict) -> bool:
        failed_run = runs[failure["run"]]
        for later in by_commit.get(failure.get("commit"), ()):
            if later.get("ended_unix_ms", 0) <= failed_run.get("ended_unix_ms", 0):
                continue
            ran = sets.get(later.get("executed_set"), frozenset())
            if failure["check"] in ran and (later["run"], failure["check"]) not in failed_in:
                return True
        return False

    for failure, kind in zip(failures, classify(failures, runs, passes_after, cascade)):
        checks[failure["check"]].failures[kind] += 1

    costs = read_costs(history)
    measured = (costs or {}).get("checks", {})
    at_head = {identity: checks.get(identity, Check()) for identity in sorted(inventory)}
    never_failed = [identity for identity, check in at_head.items() if check.runs and not check.failed]
    containers: dict[str, dict] = {}
    for identity, check in at_head.items():
        entry = containers.setdefault(container(identity), {
            "container": container(identity), "checks": 0, "ran": 0, "failed": 0,
            "runs": 0, "seconds": 0.0, "measured": 0})
        entry["checks"] += 1
        entry["ran"] += bool(check.runs)
        entry["failed"] += bool(check.failed)
        entry["runs"] = max(entry["runs"], check.runs)
        if identity in measured:
            entry["seconds"] += measured[identity][0]
            entry["measured"] += 1
    period = [run.get("ended_unix_ms", 0) for run in runs.values()]
    return {
        "history": os.fspath(history),
        "period": [min(period), max(period)] if period else None,
        "runs": len(runs),
        # A gate from before the job gate recorded its route; a job gate
        # records its scope, `jobs` or `full`.
        "runs_by": Counter(f"{run.get('source')} {run.get('route') or run.get('scope') or 'jobs'} "
                           f"{run.get('verdict')}"
                           for run in runs.values()),
        "observations": Counter(run.get("observation") for run in runs.values()),
        "unreadable_sets": unreadable_sets,
        "costs": None if costs is None else {"run": costs.get("run"), "commit": costs.get("commit"),
                                             "ended_unix_ms": costs.get("ended_unix_ms")},
        "checks": at_head,
        "never_failed": never_failed,
        "measured": measured,
        "containers": containers,
        "unmeasured_never_failed": sum(identity not in measured for identity in never_failed),
    }




def _time(unix_ms: int | None) -> str:
    if unix_ms is None:
        return "-"
    return datetime.datetime.fromtimestamp(unix_ms / 1000).strftime("%Y-%m-%d %H:%M")


def report(result: dict, *, limit: int) -> str:
    lines = [f"Check history: {result['history']}"]
    if result["period"] is None:
        lines.append("No gate has been recorded yet.")
        return "\n".join(lines) + "\n"
    first, last = result["period"]
    lines.append(f"Period: {_time(first)} to {_time(last)}, {result['runs']} runs.")
    for key, count in sorted(result["runs_by"].items()):
        lines.append(f"  {count:6d}  {key}")
    lines.append("Observations: " + ", ".join(f"{count} {name}" for name, count in
                                              sorted(result["observations"].items(), key=str)))
    if result["unreadable_sets"]:
        lines.append(f"  {result['unreadable_sets']} executed sets could not be read.")
    checks = result["checks"]
    tiers = Counter(identity.split(":", 1)[0] for identity in checks)
    ran = sum(bool(check.runs) for check in checks.values())
    failed = sum(bool(check.failed) for check in checks.values())
    lines.append(f"Checks at HEAD: {len(checks)} (" + ", ".join(
        f"{tiers[tier]} {tier}" for tier in check_identity.TIERS) + ")")
    inventory = result.get("inventory")
    if inventory and inventory["added_from_run"]:
        lines.append(f"  {inventory['added_from_run']} of them no source scan names, but {inventory['run']} "
                     "ran them on a commit HEAD contains")
    lines.append(f"  ran at least once: {ran}; never recorded running: {len(checks) - ran}; "
                 f"failed at least once: {failed}; never failed: {len(result['never_failed'])}")
    costs = result["costs"]
    if costs is None:
        lines.append("No complete run has measured what checks cost yet; a passing make test-all-profile does.")
    else:
        lines.append(f"Costs from {costs['run']} ({str(costs['commit'])[:12]}, {_time(costs['ended_unix_ms'])}); "
                     f"{result['unmeasured_never_failed']} never-failed checks have no measurement.")
        rows = sorted((entry for entry in result["containers"].values()
                       if entry["ran"] and not entry["failed"] and entry["measured"]),
                      key=lambda entry: -entry["seconds"])[:limit]
        lines.append("")
        lines.append("Slowest units that never failed (a VM case, a Rust package or a harness module):")
        lines.append(f"  {'seconds':>9}  {'runs':>5}  {'checks':>6}  unit")
        for entry in rows:
            lines.append(f"  {entry['seconds']:9.1f}  {entry['runs']:5d}  {entry['checks']:6d}  {entry['container']}")
        measured = result["measured"]
        rows = sorted((identity for identity in result["never_failed"] if identity in measured),
                      key=lambda identity: -measured[identity][0])[:limit]
        lines.append("")
        lines.append("Slowest single checks that never failed:")
        lines.append(f"  {'seconds':>9}  {'runs':>5}  {'since':16}  check")
        for identity in rows:
            check = checks[identity]
            lines.append(f"  {measured[identity][0]:9.1f}  {check.runs:5d}  {_time(check.first):16}  {identity}")
    failing = sorted((identity for identity, check in checks.items() if check.failures),
                     key=lambda identity: -sum(checks[identity].failures.values()))[:limit]
    lines.append("")
    lines.append("Checks with failures, by class:")
    lines.append(f"  {'runs':>5}  " + "  ".join(f"{name[:6]:>6}" for name in CLASSES) + "  check")
    for identity in failing:
        check = checks[identity]
        lines.append(f"  {check.runs:5d}  " + "  ".join(f"{check.failures[name]:6d}" for name in CLASSES)
                     + f"  {identity}")
    return "\n".join(lines) + "\n"


def as_json(result: dict) -> dict:
    return {
        "history": result["history"],
        "period": result["period"],
        "runs": result["runs"],
        "runs_by": dict(result["runs_by"]),
        "observations": {str(name): count for name, count in result["observations"].items()},
        "costs": result["costs"],
        "checks": {identity: {"runs": check.runs, "first_unix_ms": check.first, "last_unix_ms": check.last,
                              "failures": dict(check.failures),
                              "cost_seconds": (result["measured"].get(identity) or [None])[0]}
                   for identity, check in result["checks"].items()},
        "units": sorted(result["containers"].values(), key=lambda entry: entry["container"]),
        "inventory": result.get("inventory"),
    }




@dataclass
class Build:
    run: str
    started: dict | None = None
    ended: dict | None = None
    #: Jobs that started and have no `job` record yet, by job.
    running: dict[str, dict] = field(default_factory=dict)
    jobs: list[dict] = field(default_factory=list)

    @property
    def started_unix_ms(self) -> int:
        record = self.started or self.ended or {}
        value = record.get("started_unix_ms")
        return value if isinstance(value, int) else 0


def builds(records: list[dict]) -> list[Build]:
    """Every build the history records, newest first."""

    by_run: dict[str, Build] = {}
    for record in records:
        if record.get("source") != BUILD_SOURCE or not isinstance(record.get("run"), str):
            continue
        build = by_run.setdefault(record["run"], Build(record["run"]))
        kind = record.get("record")
        if kind == "started":
            build.started = record
        elif kind == "job-started" and isinstance(record.get("job"), str):
            build.running[record["job"]] = record
        elif kind == "job" and isinstance(record.get("job"), str):
            build.running.pop(record["job"], None)
            build.jobs.append(record)
        elif kind == "run":
            build.ended = record
    return sorted(by_run.values(), key=lambda build: -build.started_unix_ms)


def _clock(unix_ms: object) -> str:
    if not isinstance(unix_ms, int):
        return "-"
    return datetime.datetime.fromtimestamp(unix_ms / 1000).strftime("%Y-%m-%d %H:%M:%S")


def _for(since_ms: object, now_ms: int) -> str:
    if not isinstance(since_ms, int):
        return ""
    seconds = max(0, (now_ms - since_ms) // 1000)
    return f"{seconds} s" if seconds < 120 else f"{seconds // 60} min"


def _commit(value: object) -> str:
    return value[:12] if isinstance(value, str) else "?"


def _why(reason: dict) -> str:
    kind = reason.get("kind")
    if kind == "first-build":
        return "nothing was installed from it before"
    if kind == "seeddesk-moved":
        return f"SeedDesk moved from {_commit(reason.get('from'))}"
    if kind == "repository-moved":
        return f"the clone moved from {_commit(reason.get('from'))}"
    if kind == "repository-cleaned":
        return "its clone no longer holds uncommitted changes"
    if kind == "retry":
        return "its last build of these commits came to no verdict"
    return str(kind)


def builds_report(found: list[Build], *, limit: int, now_ms: int) -> str:

    lines = ["Builds of asset repositories' apps, newest first:"]
    if not found:
        lines.append("  None recorded yet.")
        return "\n".join(lines) + "\n"
    # A build with no end whose repository built again later ended with the
    # guardian that ran it.
    newest: dict[str, str] = {}
    for build in found:
        repository = (build.started or build.ended or {}).get("repository")
        newest.setdefault(repository, build.run)
    for build in found[:limit]:
        start = build.started or build.ended or {}
        repository = start.get("repository")
        reasons = start.get("reasons") if isinstance(start.get("reasons"), list) else []
        because = "; ".join(_why(reason) for reason in reasons if isinstance(reason, dict))
        lines.append("")
        lines.append(f"{repository} at {_commit(start.get('repository_commit'))} against SeedDesk "
                     f"{_commit(start.get('commit'))}, started {_clock(build.started_unix_ms or None)}"
                     + (f" because {because}" if because else "") + f" ({build.run})")
        if build.ended is not None:
            handover = build.ended.get("handover")
            lines.append(f"  ended {_clock(build.ended.get('ended_unix_ms'))}: {build.ended.get('verdict')}"
                         + (f"; its result was {handover}" if handover else "; it handed nothing over"))
            reason = build.ended.get("reason")
            if isinstance(reason, str) and reason:
                lines.extend("  why: " + line if index == 0 else "    " + line
                             for index, line in enumerate(reason.splitlines()))
        elif newest.get(repository) != build.run:
            lines.append("  never ended: the guardian running it stopped, and a later build superseded it")
        elif build.running:
            lines.append("  running: " + ", ".join(
                f"{job} for {_for(record.get('started_unix_ms'), now_ms)}"
                for job, record in sorted(build.running.items())))
        else:
            lines.append(f"  waiting for the Test Worker Pool: no job of it runs, {len(build.jobs)} ended so far"
                         f" ({_for(build.started_unix_ms or None, now_ms)} since it started)")
        outcomes = Counter(job.get("outcome") for job in build.jobs)
        if outcomes:
            lines.append("  jobs: " + ", ".join(f"{count} {outcome}" for outcome, count in sorted(
                outcomes.items(), key=lambda item: str(item[0]))))
        for job in build.jobs:
            seconds = job.get("seconds")
            took = f" in {seconds:.0f} s" if isinstance(seconds, (int, float)) else ""
            reused = " (an earlier gate proved it)" if job.get("outcome") == "proven" else ""
            lines.append(f"    {job.get('job')}: {job.get('outcome')}{took}{reused}")
    return "\n".join(lines) + "\n"


def newest_clean_full_run(root: Path, history: Path) -> tuple[dict, frozenset[str]] | None:

    runs = sorted((run for run in read_records(history)
                   if run.get("record") == "run" and ran_every_check(run)
                   and run.get("verdict") == "passed" and run.get("observation") == "complete"
                   and isinstance(run.get("executed_set"), str) and isinstance(run.get("commit"), str)),
                  key=lambda run: -run.get("ended_unix_ms", 0))
    for run in runs:
        if _contains(root, run["commit"]):
            return run, read_set(history, run["executed_set"])
    return None


def job_coverage(root: Path, history: Path, *, build: bool) -> int:

    import test_job_coverage

    found = newest_clean_full_run(root, history)
    if found is None:
        print(f"The check history in {history} holds no clean run of every check HEAD contains; "
              "a passing make test-all-profile records one.")
        return 1
    run, executed = found
    print(f"Newest clean run of every check HEAD contains: {run['run']} at {run['commit'][:12]}, "
          f"{len(executed)} executed check identities.")
    missing, problems = test_job_coverage.uncovered(root, executed, build=build)
    for line in test_job_coverage.coverage_report(executed, missing, problems):
        print(line)
    return 1 if missing or problems else 0



#: The moments of a gate's life its estimate is judged at, as shares of the
#: time from its first estimate to its end.
ESTIMATE_POINTS = (0.1, 0.25, 0.5, 0.75, 0.9)


@dataclass(frozen=True)
class Forecast:

    run: str
    source: str
    ended_unix_ms: int | None
    jobs: int | None
    #: Seconds from its first estimate to its end.
    life: float
    #: At each of `ESTIMATE_POINTS`, how many seconds after where the gate
    #: ended the estimate shown then put its end (negative: before it), or
    #: None where the gate showed none then.
    errors: tuple[float | None, ...]


def _number(value: object) -> bool:
    return isinstance(value, (int, float)) and not isinstance(value, bool) and math.isfinite(value)


def estimate_errors(estimates: object) -> tuple[float, tuple[float | None, ...]] | None:
    """Returns (life, errors) at ESTIMATE_POINTS using the newest sample at or before each point
    (sample_time + remaining - end), or None if estimates is invalid or spans zero time.
    """

    if not isinstance(estimates, dict):
        return None
    samples, end = estimates.get("samples"), estimates.get("seconds")
    if not isinstance(samples, list) or not samples or not _number(end):
        return None
    parsed: list[tuple[float, float | None]] = []
    for sample in samples:
        if not (isinstance(sample, list) and len(sample) == 2 and _number(sample[0])
                and (sample[1] is None or _number(sample[1]))):
            return None
        parsed.append((float(sample[0]), None if sample[1] is None else float(sample[1])))
    first = parsed[0][0]
    life = float(end) - first
    if life <= 0:
        return None
    errors: list[float | None] = []
    for share in ESTIMATE_POINTS:
        moment = first + share * life
        shown = None
        for at, remaining in parsed:
            if at > moment:
                break
            shown = (at, remaining)
        errors.append(None if shown is None or shown[1] is None else shown[0] + shown[1] - float(end))
    return life, tuple(errors)


def forecasts_from_history(records: list[dict], *, since_ms: int | None = None,
                           until_ms: int | None = None) -> list[Forecast]:
    """Every passing job gate's run record that kept its estimates. A gate
    that failed stopped starting jobs at its first failure, so where it ended
    says nothing of what it estimated."""

    forecasts = []
    for record in records:
        if record.get("record") != "run" or record.get("verdict") != "passed":
            continue
        ended = record.get("ended_unix_ms")
        if (since_ms is not None or until_ms is not None) and (
                not isinstance(ended, int) or not in_window(ended, since_ms, until_ms)):
            continue
        judged = estimate_errors(record.get("estimates"))
        if judged is None:
            continue
        jobs = record.get("jobs")
        forecasts.append(Forecast(str(record.get("run")), str(record.get("source")),
                                  ended if isinstance(ended, int) else None,
                                  jobs.get("ran") if isinstance(jobs, dict) else None, *judged))
    return forecasts


def forecasts_from_traces(paths: list[Path], *, since_ms: int | None = None,
                          until_ms: int | None = None) -> list[Forecast]:
    """The same, read from retained gate-progress traces: an attempt
    directory or its `events.jsonl`. A trace says passed where every job it
    planned passed or was proven elsewhere."""

    import check_observation

    forecasts = []
    for path in paths:
        events = path / "events.jsonl" if path.is_dir() else path
        try:
            ended = int(events.stat().st_mtime * 1000)
            text = events.read_text(encoding="utf-8", errors="replace")
        except OSError:
            continue
        if not in_window(ended, since_ms, until_ms):
            continue
        collector = check_observation.Collector()
        for line in text.splitlines():
            try:
                event = json.loads(line)
            except ValueError:
                continue
            if isinstance(event, dict):
                collector.observe(event)
        attempt = events.parent.name
        document = collector.document(attempt=attempt, scope="jobs", exit_status=None, signal=None,
                                      truncated=False, host={}, durations=False)
        ran = (document.get("jobs") or {}).get("ran") or []
        if not ran or any(job["outcome"] not in ("passed", "proven") for job in ran):
            continue
        judged = estimate_errors(document.get("estimates"))
        if judged is not None:
            forecasts.append(Forecast(f"trace:{attempt}", "trace", ended, len(ran), *judged))
    return forecasts


def _seconds(value: float | None) -> str:
    return "-" if value is None else f"{value:+.0f}"


def estimates_summary(forecasts: list[Forecast]) -> list[dict]:

    summary = []
    for index, share in enumerate(ESTIMATE_POINTS):
        shown = [(forecast.errors[index], forecast.life) for forecast in forecasts
                 if forecast.errors[index] is not None]
        summary.append({
            "share": share,
            "gates": len(shown),
            "median_seconds": statistics.median(error for error, _ in shown) if shown else None,
            "median_share_of_life": statistics.median(error / life for error, life in shown) if shown else None,
            "too_early": sum(1 for error, _ in shown if error < 0) / len(shown) if shown else None,
        })
    return summary


def estimates_report(forecasts: list[Forecast], *, origin: str, limit: int) -> str:
    lines = [f"How far each passing job gate's own estimate of its remaining time put its end from where it "
             f"ended, from {origin}.",
             "At each share of a gate's life since its first estimate, the estimate it showed then; negative "
             "promised an earlier end than it reached."]
    if not forecasts:
        lines.append("No passing job gate there kept its estimates.")
        return "\n".join(lines) + "\n"
    sources = Counter(forecast.source for forecast in forecasts)
    lines.append(f"{len(forecasts)} gates (" + ", ".join(f"{name} {count}" for name, count in sorted(sources.items()))
                 + ").")
    summary = estimates_summary(forecasts)
    points = "".join(f"{round(entry['share'] * 100):>9}%" for entry in summary)

    def row(title: str, cell) -> str:
        return f"  {title:<26}" + "".join(f"{cell(entry):>10}" for entry in summary)

    lines += ["", f"  {'share of its life':<26}{points}",
              row("median error, of its life", lambda entry: "-" if entry["median_share_of_life"] is None
                  else f"{entry['median_share_of_life']:+.0%}"),
              row("median error, seconds", lambda entry: _seconds(entry["median_seconds"])),
              row("promised an earlier end", lambda entry: "-" if entry["too_early"] is None
                  else f"{entry['too_early']:.0%}"),
              row("gates showing an estimate", lambda entry: str(entry["gates"])),
              "", "Newest gates, error in seconds:",
              f"  {'ended':<16}  {'run':<45} {'jobs':>5} {'life':>7}"
              + "".join(f"{round(share * 100):>7}%" for share in ESTIMATE_POINTS)]
    newest = sorted(forecasts, key=lambda forecast: -(forecast.ended_unix_ms or 0))[:limit]
    for forecast in newest:
        lines.append(f"  {_time(forecast.ended_unix_ms):<16}  {forecast.run[:45]:<45} "
                     f"{'-' if forecast.jobs is None else forecast.jobs:>5} {forecast.life:>6.0f}s"
                     + "".join(f"{_seconds(error):>8}" for error in forecast.errors))
    return "\n".join(lines) + "\n"


def estimates_json(forecasts: list[Forecast], *, origin: str) -> dict:
    return {
        "origin": origin,
        "points": list(ESTIMATE_POINTS),
        "summary": estimates_summary(forecasts),
        "gates": [{"run": forecast.run, "source": forecast.source, "ended_unix_ms": forecast.ended_unix_ms,
                   "jobs": forecast.jobs, "life_seconds": round(forecast.life, 1),
                   "error_seconds": [None if error is None else round(error, 1) for error in forecast.errors]}
                  for forecast in forecasts],
    }



#: A job record's outcomes whose job started in its gate and so spent the
#: machine's time there. A `not-run` job never started, and a `proven` one
#: waited for another requester's run of the same key.
STARTED_OUTCOMES = ("passed", "failed", "interrupted", "host-unavailable")
JOB_OUTCOMES = (*STARTED_OUTCOMES, "not-run", "proven", "skipped")
#: The Test Worker Pool identity a restoration is measured as
#: (`checked_test_reuse.RESTORE_SUFFIX`).
RESTORE_SUFFIX = ":restore"
#: How the report names a reason that is no changed file
#: (`gate_plan.Reason.describe`).
REASON_LABELS = {
    "new": "new job",
    "definition": "its definition changed",
    "dependency": "a dependency's definition changed",
    "handed-over": "handed over",
    "every-job": "every job",
    "canonical": "no base",
    "installation": "installation",
    "compiler": "the Rust release changed",
    "host-needs": "its host needs changed",
}
REASONS_NOT_KEPT = "(reasons not kept)"
#: How many directories of a changed file's path `--reasons` groups it by.
DEFAULT_DEPTH = 2
#: How long a read of the pool's measurements is retried while a writer
#: rewrites the record in place.
POOL_READ_SECONDS = 2.0
AGO = re.compile(r"(\d+(?:\.\d+)?)\s*([dhm])")
AGO_SECONDS = {"d": 86_400, "h": 3_600, "m": 60}


def moment(text: str, *, now_ms: int, end_of_day: bool = False) -> int:
    """`text` as unix milliseconds: a local date (YYYY-MM-DD; with
    `end_of_day`, the end of that day), a local moment (YYYY-MM-DD HH:MM),
    or a span before now (2d, 12h, 90m)."""

    spoken = text.strip()
    match = AGO.fullmatch(spoken)
    if match:
        return now_ms - round(float(match[1]) * AGO_SECONDS[match[2]] * 1000)
    for form in ("%Y-%m-%d %H:%M", "%Y-%m-%dT%H:%M", "%Y-%m-%d"):
        try:
            parsed = datetime.datetime.strptime(spoken, form)
        except ValueError:
            continue
        if form == "%Y-%m-%d" and end_of_day:
            parsed += datetime.timedelta(days=1)
        return int(parsed.timestamp() * 1000)
    raise ValueError(f"{text!r} is no date (YYYY-MM-DD), moment (YYYY-MM-DD HH:MM) or span (2d, 12h, 90m)")


@dataclass
class Gate:

    run: str
    source: str
    ended_unix_ms: int
    jobs: dict[str, list[dict]] = field(default_factory=dict)
    _causes: dict[str, frozenset[str]] = field(default_factory=dict, repr=False)
    details: dict = field(default_factory=dict, repr=False)

    def ran(self, job: str) -> bool:
        return any(record.get("outcome") in STARTED_OUTCOMES for record in self.jobs.get(job, ()))

    @property
    def ran_a_job(self) -> bool:
        return any(self.ran(job) for job in self.jobs)

    def causes(self, job: str, visiting: frozenset[str] = frozenset()) -> frozenset[str]:
        """What made `job` pending here, followed back through the jobs that
        pulled it in: every changed file, by its path, and every other reason
        by its label in parentheses."""

        if job in self._causes:
            return self._causes[job]
        if job in visiting:
            return frozenset()
        found: set[str] = set()
        for record in self.jobs.get(job, ()):
            if record.get("reasons_dropped"):
                found.add(REASONS_NOT_KEPT)
            for reason in record.get("reasons") or ():
                kind, subject = reason.get("kind"), reason.get("subject")
                if kind == "file" and isinstance(subject, str):
                    found.add(subject)
                elif kind == "pulled" and isinstance(subject, str):
                    found |= (self.causes(subject, visiting | {job}) if subject in self.jobs
                              else {"(pulled in by a job the gate did not record)"})
                else:
                    found.add(f"({REASON_LABELS.get(kind, kind)})")
        if not found:
            found.add("(no reason recorded)")
        self._causes[job] = frozenset(found)
        return self._causes[job]

    def reasons(self, job: str) -> frozenset[str]:
        """Why `job` itself was pending here, one label per kind of reason,
        a pull by the kind of the job that pulled it in."""

        found: set[str] = set()
        for record in self.jobs.get(job, ()):
            if record.get("reasons_dropped"):
                found.add(REASONS_NOT_KEPT)
            for reason in record.get("reasons") or ():
                kind, subject = reason.get("kind"), reason.get("subject")
                if kind == "file":
                    found.add("a file naming it changed")
                elif kind == "pulled":
                    puller = self.jobs.get(subject) if isinstance(subject, str) else None
                    found.add(f"pulled in by a {puller[0].get('kind')} job" if puller
                              else "pulled in by a job the gate did not record")
                else:
                    found.add(REASON_LABELS.get(kind, str(kind)))
        return frozenset(found or {"(no reason recorded)"})


def gates_in(records: list[dict], *, sources: set[str] | None = None, since_ms: int | None = None,
             until_ms: int | None = None) -> list[Gate]:
    """Every gate of the window with its job records, oldest first: by
    default every source but builds of asset repositories' apps."""

    found: dict[str, Gate] = {}
    for record in records:
        if record.get("record") != "run" or not isinstance(record.get("run"), str):
            continue
        source = str(record.get("source"))
        if (source not in sources if sources is not None else source == BUILD_SOURCE):
            continue
        ended = record.get("ended_unix_ms")
        if type(ended) is int and in_window(ended, since_ms, until_ms):
            found[record["run"]] = Gate(record["run"], source, ended, details=record)
    for record in records:
        gate = found.get(record.get("run")) if record.get("record") == "job" else None
        if gate is not None and isinstance(record.get("job"), str):
            gate.jobs.setdefault(record["job"], []).append(record)
    return sorted(found.values(), key=lambda gate: gate.ended_unix_ms)


def read_pool_measurements(path: Path) -> dict[str, dict] | None:
    """Every job's measurements from SDScheduler's history CSVs beside `path`,
    read without writing, creating or locking anything; None where none can be read."""

    import sdscheduler_client as sds

    try:
        state_root = path.parent / "sdscheduler"
        if not (state_root / "history").is_dir():
            return None
        env = dict(os.environ, **{sds.STATE_DIR_ENV: os.fspath(state_root)})
        measured = sds.read_measurements(env=env)
        return measured if measured else None
    except OSError:
        return None


def _measured(record: dict | None, name: str) -> float | None:
    value = record.get(name) if isinstance(record, dict) else None
    return float(value) if _number(value) and value >= 0 else None


@dataclass(frozen=True)
class Pricing:

    identity: str
    #: The CPUs its runs kept busy on average, waits for a CPU included where
    #: its cgroup counted them; None where nothing measured it.
    cpus: float | None = None
    #: The record's field `cpus` came from: `mean_average_cpus`, the average
    #: over its recent passing runs, or for a record from before the pool
    #: kept that, its last runs' `average_cpus`.
    origin: str | None = None
    runs: int | None = None
    #: The longest passing run it measured, in seconds.
    longest: float | None = None

    def document(self) -> dict:
        return {"identity": self.identity, "cpus": self.cpus, "from": self.origin, "runs": self.runs,
                "longest_seconds": self.longest}


def pricing(measurements: dict[str, dict] | None, identity: str) -> Pricing:
    record = (measurements or {}).get(identity)
    if record is None:
        return Pricing(identity)
    cpus, origin = _measured(record, "mean_average_cpus"), "mean_average_cpus"
    if cpus is None:
        cpus, origin = _measured(record, "average_cpus"), "average_cpus"
    if cpus is None:
        spent, seconds = _measured(record, "cpu_seconds"), _measured(record, "seconds")
        cpus, origin = (spent / seconds, "cpu_seconds/seconds") if spent is not None and seconds else (None, None)
    runs = _measured(record, "runs")
    longest = _measured(record, "max_seconds")
    if longest is None:
        longest = _measured(record, "seconds")
    return Pricing(identity, None if cpus is None else round(cpus, 3), origin,
                   None if runs is None else int(runs), longest)


def _seconds_of(record: dict) -> float | None:
    seconds = record.get("seconds")
    return float(seconds) if _number(seconds) and seconds >= 0 else None


def restored_run(record: dict, restoration: Pricing) -> tuple[bool, bool]:
    """Returns (restored, inferred). Legacy records lacking a boolean restored field are inferred as
    restored when the job has restoration measurements and ran no longer than the longest measured
    restoration.
    """

    said = record.get("restored")
    if isinstance(said, bool):
        return said, False
    if restoration.longest is None:
        return False, False
    seconds = _seconds_of(record)
    return seconds is not None and seconds <= restoration.longest, True


def path_group(cause: str, depth: int) -> str:

    if cause.startswith("("):
        return cause
    directories = cause.split("/")[:-1]
    return "/".join(directories[:depth]) + "/" if directories else cause


def below(cause: str, paths: list[str]) -> bool:
    return not cause.startswith("(") and any(cause == path or cause.startswith(path + "/") for path in paths)


def _cpu(entries: list[tuple[float | None, float | None]]) -> float:
    return sum(cpu for _, cpu in entries if cpu is not None)


def job_cost(gates: list[Gate], job: str, measurements: dict[str, dict] | None, *,
             with_jobs: list[str] = (), depth: int = DEFAULT_DEPTH, paths: list[str] = ()) -> dict:

    own, restoration = pricing(measurements, job), pricing(measurements, job + RESTORE_SUFFIX)
    outcomes: Counter = Counter()
    kinds: Counter = Counter()
    runs: list[tuple[Gate, dict, bool, bool, float | None, float | None]] = []
    for gate in gates:
        for record in gate.jobs.get(job, ()):
            outcomes[record.get("outcome")] += 1
            kinds[record.get("kind")] += 1
            if record.get("outcome") not in STARTED_OUTCOMES:
                continue
            restored, inferred = restored_run(record, restoration)
            seconds = _seconds_of(record)
            cpus = (restoration if restored else own).cpus
            runs.append((gate, record, restored, inferred, seconds,
                         None if seconds is None or cpus is None else seconds * cpus))
    pending_in = {gate.run for gate in gates if job in gate.jobs}
    ran_in = [gate for gate in gates if gate.ran(job)]
    timed = [seconds for *_, seconds, _ in runs if seconds is not None]

    def mean(values: list[float]) -> float | None:
        return round(statistics.fmean(values), 3) if values else None

    result = {
        "job": job,
        "kind": kinds.most_common(1)[0][0] if kinds else None,
        "pending_in": len(pending_in),
        "outcomes": {name: outcomes[name] for name in JOB_OUTCOMES},
        "ran_in": len(ran_in),
        "runs": len(runs),
        "own_runs": sum(not restored for _, _, restored, *_ in runs),
        "restored_runs": sum(restored for _, _, restored, *_ in runs),
        "inferred_runs": sum(inferred for *_, inferred, _, _ in runs),
        "inferred_restored_runs": sum(restored and inferred for _, _, restored, inferred, *_ in runs),
        "seconds": {
            "total": round(sum(timed), 3),
            "mean": mean(timed),
            "own_mean": mean([seconds for _, _, restored, _, seconds, _ in runs
                              if not restored and seconds is not None]),
            "restored_mean": mean([seconds for _, _, restored, _, seconds, _ in runs
                                   if restored and seconds is not None]),
            "untimed_runs": len(runs) - len(timed),
        },
        "pricing": {"own": own.document(), "restoration": restoration.document()},
        "cpu_seconds": round(_cpu([(seconds, cpu) for *_, seconds, cpu in runs]), 3),
        "own_cpu_seconds": round(_cpu([(seconds, cpu) for _, _, restored, _, seconds, cpu in runs
                                       if not restored]), 3),
        "restored_cpu_seconds": round(_cpu([(seconds, cpu) for _, _, restored, _, seconds, cpu in runs
                                            if restored]), 3),
        "unpriced_runs": sum(1 for *_, seconds, cpu in runs if seconds is not None and cpu is None),
        "with": {other: {"also_ran": sum(gate.ran(other) for gate in ran_in),
                         "ran_without": sum(1 for gate in gates if gate.ran(other) and not gate.ran(job))}
                 for other in with_jobs},
    }

    if with_jobs:
        # Price the union once so gates with multiple consumers aren't double-counted; pending
        # consumers count even after an earlier failure stopped the gate, and proven consumers need
        # no build dependency.
        cohorts = {name: {"runs": 0, "own_runs": 0, "restored_runs": 0,
                          "cpu_seconds": 0.0, "untimed_runs": 0, "unpriced_runs": 0}
                   for name in ("needed", "not_needed")}
        for gate, _, restored, _, seconds, cpu in runs:
            needed = any(record.get("outcome") != "proven" for other in with_jobs
                         for record in gate.jobs.get(other, ()))
            cohort = cohorts["needed" if needed else "not_needed"]
            cohort["runs"] += 1
            cohort["restored_runs" if restored else "own_runs"] += 1
            cohort["cpu_seconds"] += cpu or 0.0
            cohort["untimed_runs"] += seconds is None
            cohort["unpriced_runs"] += seconds is not None and cpu is None
        for cohort in cohorts.values():
            cohort["cpu_seconds"] = round(cohort["cpu_seconds"], 3)
        result["with_any"] = {"jobs": list(with_jobs), **cohorts}

    def table(labels_of) -> list[dict]:
        rows: dict[str, dict] = {}
        for gate, _, _, _, _, cpu in runs:
            labels = labels_of(gate)
            for label in labels:
                row = rows.setdefault(label, {"label": label, "runs": 0, "cpu_seconds": 0.0,
                                              "sole_runs": 0, "sole_cpu_seconds": 0.0})
                row["runs"] += 1
                row["cpu_seconds"] += cpu or 0.0
                if len(labels) == 1:
                    row["sole_runs"] += 1
                    row["sole_cpu_seconds"] += cpu or 0.0
        for row in rows.values():
            row["cpu_seconds"] = round(row["cpu_seconds"], 3)
            row["sole_cpu_seconds"] = round(row["sole_cpu_seconds"], 3)
        return sorted(rows.values(), key=lambda row: (-row["cpu_seconds"], -row["runs"], row["label"]))

    result["reasons"] = table(lambda gate: gate.reasons(job))
    result["causes"] = table(lambda gate: frozenset(path_group(cause, depth) for cause in gate.causes(job)))
    if with_jobs:
        result["ran_with_any"] = {
            "jobs": list(with_jobs),
            **{name: {
                "runs": sum(any(gate.ran(other) for other in with_jobs) == present
                            for gate, *_ in runs),
                "cpu_seconds": round(sum(cpu or 0.0 for gate, *_, cpu in runs
                                         if any(gate.ran(other) for other in with_jobs) == present), 3),
            } for name, present in (("with", True), ("without", False))},
        }
    if paths:
        classes = {name: {"runs": 0, "cpu_seconds": 0.0} for name in ("only", "some", "none")}
        for gate, _, _, _, _, cpu in runs:
            causes = gate.causes(job)
            inside = [below(cause, paths) for cause in causes]
            name = "only" if all(inside) else "some" if any(inside) else "none"
            classes[name]["runs"] += 1
            classes[name]["cpu_seconds"] += cpu or 0.0
        for entry in classes.values():
            entry["cpu_seconds"] = round(entry["cpu_seconds"], 3)
        result["paths"] = {"paths": list(paths), **classes}
    return result


def expand_jobs(patterns: list[str], gates: list[Gate]) -> list[str]:
    """Every job a pattern names, in the order the patterns name them: a
    name as it is, a shell pattern (`build-rust-*`) by every job the
    window's gates had pending that matches it."""

    known = sorted({job for gate in gates for job in gate.jobs})
    jobs: list[str] = []
    for pattern in patterns:
        matched = fnmatch.filter(known, pattern) if any(mark in pattern for mark in "*?[") else [pattern]
        jobs.extend(job for job in matched if job not in jobs)
    return jobs


def job_costs(gates: list[Gate], patterns: list[str], measurements: dict[str, dict] | None, *,
              with_patterns: list[str] = (), depth: int = DEFAULT_DEPTH, paths: list[str] = ()) -> dict:

    with_jobs = expand_jobs(list(with_patterns), gates)
    jobs = expand_jobs(patterns, gates)
    return {
        "gates": len(gates),
        "gates_that_ran_a_job": sum(gate.ran_a_job for gate in gates),
        "sources": dict(Counter(gate.source for gate in gates)),
        "period": [gates[0].ended_unix_ms, gates[-1].ended_unix_ms] if gates else None,
        "unmatched": [pattern for pattern in patterns if not expand_jobs([pattern], gates)],
        "jobs": [job_cost(gates, job, measurements, with_jobs=[other for other in with_jobs if other != job],
                          depth=depth, paths=paths) for job in jobs],
    }



GIB = 1024 ** 3
HOUR_MS = 3_600_000


def read_gate_window(history: Path, **window) -> list[Gate]:
    """Joins runs and jobs in two streaming passes, keeping only this window's jobs to avoid loading
    hundreds of megabytes of unrelated check failures.
    """

    gates = gates_in([record for record in iter_records(history) if record.get("record") == "run"], **window)
    found = {gate.run: gate for gate in gates}
    for record in iter_records(history):
        gate = found.get(record.get("run")) if record.get("record") == "job" else None
        if gate is not None and isinstance(record.get("job"), str):
            gate.jobs.setdefault(record["job"], []).append(record)
    return gates


@dataclass
class HostCost:
    runs: int = 0
    wall_seconds: float = 0.0
    cpu_seconds: float = 0.0
    peak_memory_byte_seconds: float = 0.0
    paired_cpu_seconds: float = 0.0
    paired_memory_byte_seconds: float = 0.0
    written_bytes: int = 0
    coverage: Counter = field(default_factory=Counter)

    def add(self, record: dict, job: str, measurements: dict[str, dict] | None) -> None:
        self.runs += 1
        restored, inferred = restored_run(record, pricing(measurements, job + RESTORE_SUFFIX))
        if restored:
            self.coverage["restored"] += 1
            self.coverage["restored_inferred"] += int(inferred)
        identity = job + RESTORE_SUFFIX if restored else job
        measured = (measurements or {}).get(identity)
        seconds = _seconds_of(record)
        cpus = pricing(measurements, identity).cpus
        memory = _measured(record, "memory_peak_bytes")
        if not memory:  # Zero is an unsampled peak, not a memory-free run.
            memory = _measured(measured, "peak") or None
            memory_origin = "pool"
        else:
            memory_origin = "recorded"
        io = record.get("io")
        written = _measured(io, "written_bytes")
        if written is None:
            written = _measured(measured, "written_bytes")
            write_origin = "pool"
        else:
            write_origin = "recorded"
        if seconds is not None:
            self.wall_seconds += seconds
            self.coverage["duration"] += 1
            if cpus is not None:
                self.cpu_seconds += seconds * cpus
                self.coverage["cpu"] += 1
            if memory is not None:
                self.peak_memory_byte_seconds += seconds * memory
                self.coverage["memory_" + memory_origin] += 1
                if cpus is not None:
                    self.paired_cpu_seconds += seconds * cpus
                    self.paired_memory_byte_seconds += seconds * memory
                    self.coverage["paired"] += 1
        if written is not None:
            self.written_bytes += int(written)
            self.coverage["writes_" + write_origin] += 1

    def document(self, days: float) -> dict:
        coverage = {name: self.coverage[name] for name in (
            "duration", "cpu", "memory_recorded", "memory_pool", "paired", "writes_recorded", "writes_pool",
            "restored", "restored_inferred")}
        coverage.update({
            "duration_missing": self.runs - coverage["duration"],
            "cpu_missing": self.runs - coverage["cpu"],
            "memory_missing": self.runs - coverage["memory_recorded"] - coverage["memory_pool"],
            "writes_missing": self.runs - coverage["writes_recorded"] - coverage["writes_pool"],
        })
        return {
            "runs": self.runs, "wall_hours": self.wall_seconds / 3600,
            "cpu_hours": self.cpu_seconds / 3600,
            "peak_memory_gib_hours": self.peak_memory_byte_seconds / GIB / 3600,
            "gib_per_busy_cpu": (self.paired_memory_byte_seconds / GIB / self.paired_cpu_seconds
                                 if self.paired_cpu_seconds > 0 else None),
            "written_bytes": self.written_bytes,
            "written_bytes_per_day": self.written_bytes / days if days > 0 else None,
            "cpu_hours_per_day": self.cpu_seconds / 3600 / days if days > 0 else None,
            "coverage": coverage,
        }


def cost_distribution(values: list[float]) -> dict:
    """Median, mean and linearly interpolated p90, including true zero costs."""

    if not values:
        return {"samples": 0, "median": None, "mean": None, "p90": None, "peak": None}
    ordered = sorted(values)
    position = (len(ordered) - 1) * 0.9
    low, high = math.floor(position), math.ceil(position)
    return {"samples": len(values), "median": statistics.median(values), "mean": statistics.fmean(values),
            "p90": ordered[low] + (ordered[high] - ordered[low]) * (position - low), "peak": ordered[-1]}


def host_cost(gates: list[Gate], measurements: dict[str, dict] | None, *,
              since_ms: int | None, until_ms: int) -> dict:
    """Prices completed gates (work started in this attempt), attributing each gate's full cost to
    its end. Uses current pool CPU averages, peak * time for memory-hours (not RSS integral), and
    retains unknown costs.
    """

    start = since_ms if since_ms is not None else min((gate.ended_unix_ms for gate in gates), default=until_ms)
    days = max(0, until_ms - start) / 86_400_000
    total = HostCost()
    kinds: dict[str, HostCost] = defaultdict(HostCost)
    rows = []
    for gate in gates:
        cost = HostCost()
        for job, records in gate.jobs.items():
            for record in records:
                if record.get("outcome") not in STARTED_OUTCOMES:
                    continue
                for bucket in (total, kinds[str(record.get("kind", "unknown"))], cost):
                    bucket.add(record, job, measurements)
        started = gate.details.get("started_unix_ms")
        wall_minutes = ((gate.ended_unix_ms - started) / 60_000
                        if type(started) is int and 0 <= started <= gate.ended_unix_ms else None)
        summary = gate.details.get("jobs")
        accounted = (isinstance(summary, dict) and summary.get("dropped", 0) == 0
                     and summary.get("ran") == sum(len(records) for records in gate.jobs.values()))
        # An incomplete observation may have lost jobs, even when its job
        # summary accounts for every surviving record.
        complete = accounted and gate.details.get("observation") == "complete"
        document = cost.document(days)
        rows.append({"run": gate.run, "source": gate.source, "ended_unix_ms": gate.ended_unix_ms,
                     "wall_minutes": wall_minutes, "jobs_complete": complete,
                     "cpu_complete": complete and document["coverage"]["cpu_missing"] == 0, **document})

    def distributions(selected: list[dict]) -> dict:
        return {"gates": len(selected),
                "cpu_hours": cost_distribution([row["cpu_hours"] for row in selected if row["cpu_complete"]]),
                "wall_minutes": cost_distribution([row["wall_minutes"] for row in selected
                                                   if row["wall_minutes"] is not None])}

    sources = {}
    for source in sorted({gate.source for gate in gates}):
        selected = [row for row in rows if row["source"] == source]
        sources[source] = {**distributions(selected),
                           "ran_a_job": distributions([row for row in selected if row["runs"]])}
    # Full UTC hours, including idle hours. Partial edges are excluded so a
    # minute's burst cannot be extrapolated into a fictitious hourly peak.
    first_hour = math.ceil(start / HOUR_MS)
    last_hour = until_ms // HOUR_MS
    completions = Counter(gate.ended_unix_ms // HOUR_MS for gate in gates)
    hourly = [completions[hour] for hour in range(first_hour, last_hour)]
    return {"measurements": None if measurements is None else len(measurements),
            "window": {"since_ms": start, "until_ms": until_ms, "days": days,
                       "since_from_first_gate": since_ms is None},
            "gates": len(gates), "gates_that_ran_a_job": sum(bool(row["runs"]) for row in rows),
            "gates_with_incomplete_jobs": sum(not row["jobs_complete"] for row in rows),
            "total": total.document(days), "by_kind": {kind: cost.document(days) for kind, cost in sorted(kinds.items())},
            "by_source": sources, "per_gate": rows,
            "gates_per_hour": {**cost_distribution(hourly), "basis": "complete UTC hours, including idle hours",
                               "partial_hour_gates": sum(count for hour, count in completions.items()
                                                         if not first_hour <= hour < last_hour)}}


def host_cost_report(result: dict, *, history: Path, pool: Path) -> str:
    def number(value: float | None) -> str:
        return "-" if value is None else f"{value:.2f}"

    window = result["window"]
    lines = [f"Gate host cost from {_time(window['since_ms'])} to {_time(window['until_ms'])} "
             f"({window['days']:.2f} days); history in {history}, pool in {pool}.",
             f"{result['gates']} completed gates, {result['gates_that_ran_a_job']} ran jobs; "
             f"{result['gates_with_incomplete_jobs']} have incomplete job accounting.",
             "Each gate's whole cost is attributed to its end. Failed and interrupted work counts; "
             "not-run, skipped and proven jobs add no work.",
             "CPU-hours are priced by the pool's current measured average CPUs (including counted CPU waits). "
             "Restorations use their own :restore record.",
             "Memory-hours are peak GiB × duration, a sizing estimate; GiB/busy CPU uses only runs with both "
             "memory and CPU coverage.",
             "Memory and host writes prefer each run's record, falling back to its pool record. "
             "Guest writes are not added to host writes. Unknown costs are excluded from sums, counted below.",
             "", f"  {'kind':<12} {'runs':>7} {'wall-h':>10} {'CPU-h':>10} {'peak-GiB-h':>12} "
             f"{'GiB/CPU':>9} {'written-TB':>11} {'TB/day':>10}"]
    if result["measurements"] is None:
        lines.insert(2, "Pool measurements could not be read: CPU prices and pool fallbacks are unavailable.")
    for kind, cost in [*result["by_kind"].items(), ("total", result["total"])]:
        lines.append(f"  {kind:<12} {cost['runs']:>7} {cost['wall_hours']:>10.2f} {cost['cpu_hours']:>10.2f} "
                     f"{cost['peak_memory_gib_hours']:>12.2f} {number(cost['gib_per_busy_cpu']):>9} "
                     f"{cost['written_bytes'] / 1e12:>11.3f} "
                     f"{number(None if cost['written_bytes_per_day'] is None else cost['written_bytes_per_day'] / 1e12):>10}")
        c = cost["coverage"]
        lines.append(f"    coverage: duration {c['duration']}/{cost['runs']}, CPU {c['cpu']}/{cost['runs']}; "
                     f"memory {c['memory_recorded']} recorded + {c['memory_pool']} pool, "
                     f"{c['memory_missing']} unknown; writes {c['writes_recorded']} recorded + "
                     f"{c['writes_pool']} pool, {c['writes_missing']} unknown; "
                     f"{c['restored']} restored ({c['restored_inferred']} inferred).")
    lines += ["", "Per gate by source (all gates, then those that ran jobs):",
              f"  {'source':<28} {'gates':>6} {'CPU n':>6} {'median-h':>9} {'mean-h':>9} {'p90-h':>9} "
              f"{'wall n':>6} {'median-min':>10} {'mean-min':>9} {'p90-min':>9}"]
    for source, summary in result["by_source"].items():
        for label, stats in ((source, summary), (source + " (ran jobs)", summary["ran_a_job"])):
            cpu, wall = stats["cpu_hours"], stats["wall_minutes"]
            values = [cpu[name] for name in ("median", "mean", "p90")]
            walls = [wall[name] for name in ("median", "mean", "p90")]
            lines.append(f"  {label:<28} {stats['gates']:>6} {cpu['samples']:>6} "
                         + " ".join(f"{number(value):>9}" for value in values)
                         + f" {wall['samples']:>6} " + " ".join(f"{number(value):>10}" for value in walls))
    lines.append("  CPU distributions exclude gates with incomplete job accounting or unpriced runs; "
                 "CPU n and wall n give their separate sample counts.")
    hourly = result["gates_per_hour"]
    lines.append(f"Gates/hour across {hourly['samples']} {hourly['basis']}: median {number(hourly['median'])}, "
                 f"p90 {number(hourly['p90'])}, peak {number(hourly['peak'])}; "
                 f"{hourly['partial_hour_gates']} completions in partial edge hours excluded.")
    return "\n".join(lines) + "\n"


def _minutes(cpu_seconds: float) -> str:
    return f"{cpu_seconds / 60:.1f}"


def _per(cpu_seconds: float, count: int) -> str:
    return "-" if not count else f"{cpu_seconds / 60 / count:.2f}"


def _share(part: int, whole: int) -> str:
    return "-" if not whole else f"{part / whole:.0%}"


#: How `--merge-reruns` divides a Merge Manager validation's job time: jobs
#: the merged proposal's own chat gates had run as well, jobs none of them
#: ran, and runs that took their outputs from another checkout's build.
RERUN_CLASSES = ("repeat", "first", "restored")


def proposal_lines(root: Path) -> Callable[[dict], list[list[str]] | None]:
    """Finds each proposal merged into a Merge Manager candidate (via second parents along the
    first-parent base..candidate line) and its commits since leaving canonical, or None if Git
    cannot resolve them.
    """

    def git_lines(*arguments: str) -> list[str]:
        completed = subprocess.run(["git", "-C", os.fspath(root), *arguments], capture_output=True, text=True,
                                   check=False)
        if completed.returncode != 0:
            raise ValueError(completed.stderr.strip())
        return completed.stdout.split("\n")

    def lines(run: dict) -> list[list[str]] | None:
        candidate, base = run.get("commit"), run.get("base")
        if not (isinstance(candidate, str) and isinstance(base, str)):
            return None
        try:
            proposals = [proposal for line in git_lines("rev-list", "--first-parent", "--parents",
                                                        f"{base}..{candidate}")
                         for proposal in line.split()[2:]]
            found = []
            for proposal in proposals:
                fork = git_lines("merge-base", proposal, base)[0].strip()
                found.append([commit for commit in git_lines("rev-list", f"{fork}..{proposal}") if commit])
            return found
        except (OSError, ValueError, IndexError):
            return None

    return lines


def merge_reruns(records: list[dict], lines_of: Callable[[dict], list[list[str]] | None], *,
                 since_ms: int | None = None, until_ms: int | None = None, limit: int = 10) -> dict:
    """Measures Merge Manager job time repeating a chat's own gates. Only single-proposal
    validations are compared (so attribution is unambiguous), counting any matching job run at the
    proposal's own commits regardless of inputs.
    """

    chat_commits = {record["run"]: record.get("commit") for record in records
                    if record.get("record") == "run" and record.get("source") == "chat"
                    and isinstance(record.get("run"), str)}
    chat_ran: dict[str, set[str]] = defaultdict(set)
    for record in records:
        if (record.get("record") == "job" and record.get("source") == "chat"
                and record.get("outcome") in STARTED_OUTCOMES and record.get("restored") is not True
                and isinstance(record.get("job"), str)):
            commit = record.get("commit") or chat_commits.get(record.get("run"))
            if isinstance(commit, str):
                chat_ran[commit].add(record["job"])
    runs = {record["run"]: record for record in records
            if record.get("record") == "run" and record.get("source") == "merge-manager"
            and isinstance(record.get("run"), str)}
    seconds = {name: defaultdict(float) for name in RERUN_CLASSES}
    repeated: Counter = Counter()
    validations = compared = without_repeats = 0
    for gate in gates_in(records, sources={"merge-manager"}, since_ms=since_ms, until_ms=until_ms):
        validations += 1
        lines = lines_of(runs.get(gate.run, {}))
        if lines is None or len(lines) != 1:
            continue
        compared += 1
        ran = set().union(*(chat_ran.get(commit, set()) for commit in lines[0]))
        repeats = False
        for job, job_records in gate.jobs.items():
            for record in job_records:
                if record.get("outcome") not in STARTED_OUTCOMES:
                    continue
                spent = _seconds_of(record) or 0.0
                kind = str(record.get("kind"))
                if record.get("restored") is True:
                    seconds["restored"][kind] += spent
                elif job in ran:
                    seconds["repeat"][kind] += spent
                    repeated[job] += spent
                    repeats = True
                else:
                    seconds["first"][kind] += spent
        without_repeats += not repeats
    return {
        "validations": validations,
        "compared": compared,
        "without_repeats": without_repeats,
        "seconds": {name: dict(sorted(by_kind.items(), key=lambda item: -item[1]))
                    for name, by_kind in seconds.items()},
        "most_repeated": [{"job": job, "seconds": round(spent, 3)} for job, spent in repeated.most_common(limit)],
    }


def _hours(spent: float) -> str:
    return f"{spent / 3600:.1f} h"


def merge_reruns_report(result: dict, *, since_ms: int | None, until_ms: int | None) -> str:
    window = (f"from {_time(since_ms)}" if since_ms is not None else "since the history began") + (
        f" until {_time(until_ms)}" if until_ms is not None else "")
    lines = [f"Merge Manager validations {window}: {result['validations']}, of which {result['compared']} merged "
             "exactly one proposal and are compared with that chat's own gates."]
    totals = {name: sum(by_kind.values()) for name, by_kind in result["seconds"].items()}
    whole = sum(totals.values())
    if not result["compared"]:
        return "\n".join(lines) + "\n"
    lines.append(f"Their job time: {_hours(whole)}.")
    labels = {"repeat": "re-ran jobs the proposal's own chat gates had run",
              "first": "ran jobs no gate of that chat ran",
              "restored": "took outputs from another checkout's build"}
    for name in RERUN_CLASSES:
        kinds = ", ".join(f"{kind} {_hours(spent)}" for kind, spent in result["seconds"][name].items() if spent)
        share = f" ({totals[name] / whole:.0%})" if whole else ""
        lines.append(f"  {_hours(totals[name])}{share} {labels[name]}" + (f": {kinds}" if kinds else ""))
    lines.append(f"{result['without_repeats']} of {result['compared']} re-ran nothing those gates had run.")
    if result["most_repeated"]:
        lines.append("Re-run most: " + ", ".join(f"{item['job']} {_hours(item['seconds'])}"
                                                 for item in result["most_repeated"]) + ".")
    return "\n".join(lines) + "\n"


def job_cost_report(result: dict, *, origin: dict, depth: int, limit: int, reasons: bool) -> str:
    gates, working = result["gates"], result["gates_that_ran_a_job"]
    lines = [f"What named jobs cost the gates of the check history {origin['history']}, priced by the Test Worker "
             f"Pool's measurements in {origin['pool']}."]
    if origin.get("measurements") is None:
        lines.append("  Those measurements could not be read, so no CPU is given and no restoration is told "
                     "apart from a compilation by its duration.")
    since, until = origin["since_ms"], origin["until_ms"]
    window = ("every gate recorded" if since is None and until is None else
              "gates that ended " + " and ".join(part for part in (
                  None if since is None else f"from {_time(since)}",
                  None if until is None else f"before {_time(until)}") if part))
    lines.append(f"Window: {window}; " + (", ".join(f"{name} {count}" for name, count in
                                                     sorted(result["sources"].items())) or "no gate")
                 + f" — {gates} gates, {working} of them ran at least one job.")
    lines.append("CPU is each run's seconds times the CPUs its job kept busy on average over its recent passing "
                 "runs (the pool's mean_average_cpus), a restoration's by its own <job>:restore record. A run "
                 "that was interrupted kept no duration and adds none.")
    for pattern in result["unmatched"]:
        lines.append(f"  No gate of the window had a job matching {pattern} pending.")
    for job in result["jobs"]:
        lines += [""] + job_lines(job, gates=gates, working=working, depth=depth, limit=limit, reasons=reasons)
    if len(result["jobs"]) > 1:
        lines += ["", "Together, per gate:",
                  f"  {'job':<44} {'ran in':>7} {'share':>6} {'mean s':>7} {'CPUs':>6} {'CPU-min':>9} "
                  f"{'per gate':>9} {'per run':>8}"]
        total = 0.0
        for job in result["jobs"]:
            total += job["cpu_seconds"]
            cpus = job["pricing"]["own"]["cpus"]
            lines.append(f"  {job['job'][:44]:<44} {job['ran_in']:>7} {_share(job['ran_in'], working):>6} "
                         f"{'-' if job['seconds']['mean'] is None else format(job['seconds']['mean'], '.1f'):>7} "
                         f"{'-' if cpus is None else format(cpus, '.2f'):>6} {_minutes(job['cpu_seconds']):>9} "
                         f"{_per(job['cpu_seconds'], gates):>9} {_per(job['cpu_seconds'], job['runs']):>8}")
        lines.append(f"  {'all of them':<44} {'':>7} {'':>6} {'':>7} {'':>6} {_minutes(total):>9} "
                     f"{_per(total, gates):>9}")
        selected = [job["ran_with_any"] for job in result["jobs"] if "ran_with_any" in job]
        if selected:
            lines.append("Together where any selected consumer ran (each job run counted once):")
            for name in ("with", "without"):
                runs = sum(row[name]["runs"] for row in selected)
                cpu = sum(row[name]["cpu_seconds"] for row in selected)
                lines.append(f"  {name}: {runs} runs, {_minutes(cpu)} CPU-min, {_per(cpu, gates)} per gate")
    return "\n".join(lines) + "\n"


def job_lines(job: dict, *, gates: int, working: int, depth: int, limit: int, reasons: bool) -> list[str]:
    outcomes = job["outcomes"]
    lines = [f"{job['job']}" + (f" ({job['kind']})" if job["kind"] else "")]
    if not job["pending_in"]:
        return lines + ["  pending in no gate of the window"]
    lines.append(f"  pending in {job['pending_in']} gates: " + ", ".join(
        f"{outcomes[name]} {name}" for name in JOB_OUTCOMES if outcomes[name]))
    restoration = job["pricing"]["restoration"]
    # A job the pool never measured restoring, and no record says restored,
    # always produced its own outputs.
    restores = bool(job["restored_runs"]) or restoration["longest_seconds"] is not None
    split = f": {job['own_runs']} its own, {job['restored_runs']} restored from the store" if restores else ""
    if job["inferred_runs"]:
        split += (f"; {job['inferred_runs']} records from before gates said which were told apart by "
                  f"duration, {job['inferred_restored_runs']} as restorations (at most "
                  f"{restoration['longest_seconds']:.1f} s, the longest restoration measured)")
    lines.append(f"  ran in {job['ran_in']} gates, {_share(job['ran_in'], working)} of those that ran a job, "
                 f"{job['runs']} runs{split}")
    seconds = job["seconds"]
    if seconds["mean"] is not None:
        line = f"  seconds: {seconds['mean']:.1f} mean, {seconds['total']:.0f} total"
        if job["restored_runs"] and seconds["own_mean"] is not None and seconds["restored_mean"] is not None:
            line += f" ({seconds['own_mean']:.1f} mean of its own, {seconds['restored_mean']:.1f} restoring)"
        if seconds["untimed_runs"]:
            line += f"; {seconds['untimed_runs']} interrupted runs kept no duration"
        lines.append(line)

    def priced(document: dict) -> str:
        if document["cpus"] is None:
            return f"{document['identity']} has no measurement"
        runs = "" if document["runs"] is None else f" over {document['runs']} runs"
        return f"{document['cpus']:.3f} CPUs ({document['from']}{runs})"

    own = job["pricing"]["own"]
    cpu = f"  CPU: {priced(own)}"
    if job["restored_runs"]:
        cpu += f", restoring {priced(restoration)}"
    lines.append(cpu)
    total = job["cpu_seconds"]
    split = (f" ({_minutes(job['own_cpu_seconds'])} its own, {_minutes(job['restored_cpu_seconds'])} restoring)"
             if job["restored_runs"] else "")
    line = (f"  CPU-min: {_minutes(total)} total{split}; {_per(total, gates)} per gate, "
            f"{_per(total, working)} per gate that ran a job, {_per(total, job['ran_in'])} per gate it ran in")
    if job["unpriced_runs"]:
        line += f"; {job['unpriced_runs']} runs had no measurement to price them and add nothing"
    lines.append(line)
    for other, counts in job["with"].items():
        lines.append(f"  with {other}: it ran in {counts['also_ran']} of the {job['ran_in']} gates, and in "
                     f"{counts['ran_without']} gates without {job['job']}")
    if "with_any" in job:
        lines.append("  consumer union (pending, including not-run; proven jobs excluded):")
        for name, label in (("needed", "at least one needed"), ("not_needed", "none needed")):
            cohort = job["with_any"][name]
            lines.append(f"    {label}: {cohort['runs']} runs ({cohort['own_runs']} its own, "
                         f"{cohort['restored_runs']} restored), {_minutes(cohort['cpu_seconds'])} CPU-min; "
                         f"{_per(cohort['cpu_seconds'], gates)} per gate; "
                         f"{cohort['untimed_runs']} untimed, {cohort['unpriced_runs']} unpriced")
    if "ran_with_any" in job:
        selection = job["ran_with_any"]
        lines.append("  with any of the selected jobs (each run counted once):")
        for name in ("with", "without"):
            entry = selection[name]
            lines.append(f"    {name}: {entry['runs']} runs, {_minutes(entry['cpu_seconds'])} CPU-min")
    if "paths" in job:
        selection = job["paths"]
        named = ", ".join(selection["paths"])
        lines.append(f"  made pending by changes below {named}:")
        for name, words in (("only", "only by them"), ("some", "by them and by other causes"),
                            ("none", "by other causes alone")):
            entry = selection[name]
            lines.append(f"    {words}: {entry['runs']} runs, {_minutes(entry['cpu_seconds'])} CPU-min")
    if reasons:
        lines += _table("  why each run ran (its own reasons; a run with several counts under each):",
                        job["reasons"], limit)
        lines += _table(f"  what made it pending, followed back through the jobs that pulled it in, by path "
                        f"(first {depth} directories):", job["causes"], limit)
    return lines


def _table(title: str, rows: list[dict], limit: int) -> list[str]:
    lines = [title, f"    {'runs':>6} {'CPU-min':>8} {'alone':>6} {'CPU-min':>8}  reason"]
    for row in rows[:limit]:
        lines.append(f"    {row['runs']:>6} {_minutes(row['cpu_seconds']):>8} {row['sole_runs']:>6} "
                     f"{_minutes(row['sole_cpu_seconds']):>8}  {row['label']}")
    if len(rows) > limit:
        lines.append(f"    … and {len(rows) - limit} more (--limit)")
    return lines


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--root", type=Path, default=ROOT, help="the checkout whose HEAD names the checks")
    parser.add_argument("--history", type=Path, help="the check-history directory (default: this repository's)")
    parser.add_argument("--since", help="only runs that ended on or after this local date (YYYY-MM-DD), moment "
                                        "(YYYY-MM-DD HH:MM) or span before now (2d, 12h, 90m)")
    parser.add_argument("--until", help="only runs that ended before this local moment, as --since names one; "
                                        "a date means the end of that day")
    parser.add_argument("--limit", type=int, default=25, help="rows per table")
    parser.add_argument("--cascade", type=int, default=DEFAULT_CASCADE,
                        help="failures in one lane of one run that make each of them a cascade")
    parser.add_argument("--json", action="store_true", help="machine-readable: every check at HEAD, or what "
                                                              "--estimates, --job-cost or --host-cost found")
    parser.add_argument("--job-coverage", action="store_true",
                        help="instead of the report, list every check the newest clean run of every check "
                             "HEAD contains executed that no Test Job of the working tree covers")
    parser.add_argument("--build", action="store_true",
                        help="with --job-coverage: first run every Rust test build job, so every "
                             "test executable can be listed")
    parser.add_argument("--builds", action="store_true",
                        help="instead of the report, the newest builds of asset repositories' apps (--limit of "
                             "them): why each started, what runs or waits now, and how it ended")
    parser.add_argument("--estimates", action="store_true",
                        help="instead of the report, how far each passing job gate's own estimate of its "
                             "remaining time put its end from where it ended")
    parser.add_argument("--trace", type=Path, nargs="+", action="extend", default=[], metavar="PATH",
                        help="with --estimates: read these retained gate-progress attempt directories or "
                             "their events.jsonl instead of the history")
    parser.add_argument("--job-cost", nargs="+", action="extend", default=[], metavar="JOB",
                        help="instead of the report, what these Test Jobs (names or shell patterns such as "
                             "'build-rust-*') cost the window's gates: how often each was pending and ran, how "
                             "many runs restored, their seconds and their CPU, in total and per gate")
    parser.add_argument("--host-cost", action="store_true",
                        help="instead of the report, gate host cost over the window: CPU-hours, peak-memory-hours "
                             "and writes by job kind, per-gate distributions by source and gates/hour")
    parser.add_argument("--with", dest="with_jobs", nargs="+", action="extend", default=[], metavar="JOB",
                        help="with --job-cost: in how many gates these ran too, and the cost where any was "
                             "pending (not-run included, proven excluded) or none was")
    parser.add_argument("--reasons", action="store_true",
                        help="with --job-cost: split each job's runs and their CPU by why they ran, and by "
                             "the changed paths that made them pending, followed through the jobs that pulled "
                             "them in")
    parser.add_argument("--paths", nargs="+", action="extend", default=[], metavar="PATH",
                        help="with --job-cost: how many runs, and how much CPU, changes below these "
                             "repository paths made pending alone, together with other causes, or not at all")
    parser.add_argument("--depth", type=int, default=DEFAULT_DEPTH,
                        help="with --reasons: how many directories of a changed path to group it by")
    parser.add_argument("--source", help="with --job-cost or --host-cost: the comma-separated sources whose gates count "
                                         "(chat, merge-manager, app-repository-build; default every gate's "
                                         "but asset repositories' builds)")
    parser.add_argument("--pool", type=Path, help="with --job-cost or --host-cost: the Test Worker Pool's shared file "
                                                  "(default: the one this repository's gates share)")
    parser.add_argument("--merge-reruns", action="store_true",
                        help="how much of the Merge Manager's job time in the window re-ran jobs the merged "
                             "proposal's own chat gates had run; needs the repository's Git history")
    arguments = parser.parse_args(argv)
    root = arguments.root.resolve()
    history = arguments.history or default_history(root)
    now_ms = int(time.time() * 1000)
    try:
        since_ms = None if not arguments.since else moment(arguments.since, now_ms=now_ms)
        until_ms = None if not arguments.until else moment(arguments.until, now_ms=now_ms, end_of_day=True)
    except ValueError as error:
        parser.error(str(error))
    if arguments.depth < 1:
        parser.error("--depth names at least one directory")
    if arguments.host_cost:
        if arguments.job_cost or arguments.merge_reruns or arguments.estimates or arguments.trace \
                or arguments.builds or arguments.job_coverage:
            parser.error("--host-cost selects its own report; choose one report mode")
        end = until_ms if until_ms is not None else now_ms
        if since_ms is not None and since_ms >= end:
            parser.error("--since must be before --until (or now)")
        sources = None if not arguments.source else {name.strip() for name in arguments.source.split(",")
                                                       if name.strip()}
        pool = pool_file(root, arguments.pool)
        gates = read_gate_window(history, sources=sources, since_ms=since_ms, until_ms=end)
        result = host_cost(gates, read_pool_measurements(pool), since_ms=since_ms, until_ms=end)
        if arguments.json:
            json.dump({"history": os.fspath(history), "pool": os.fspath(pool), **result},
                      sys.stdout, indent=1, sort_keys=True)
            sys.stdout.write("\n")
        else:
            sys.stdout.write(host_cost_report(result, history=history, pool=pool))
        return 0
    if arguments.job_cost:
        sources = None if not arguments.source else {name.strip() for name in arguments.source.split(",")
                                                       if name.strip()}
        pool = pool_file(root, arguments.pool)
        measurements = read_pool_measurements(pool)
        gates = gates_in(read_records(history), sources=sources, since_ms=since_ms, until_ms=until_ms)
        paths = [path.strip("/") for path in arguments.paths if path.strip("/")]
        result = job_costs(gates, arguments.job_cost, measurements, with_patterns=arguments.with_jobs,
                           depth=arguments.depth, paths=paths)
        origin = {"history": os.fspath(history), "pool": os.fspath(pool), "since_ms": since_ms,
                  "until_ms": until_ms, "measurements": None if measurements is None else len(measurements)}
        if arguments.json:
            json.dump({**origin, **result}, sys.stdout, indent=1, sort_keys=True)
            sys.stdout.write("\n")
        else:
            sys.stdout.write(job_cost_report(result, origin=origin, depth=arguments.depth,
                                             limit=max(1, arguments.limit), reasons=arguments.reasons))
        return 0
    if arguments.merge_reruns:
        result = merge_reruns(read_records(history), proposal_lines(root), since_ms=since_ms, until_ms=until_ms,
                              limit=max(1, arguments.limit))
        if arguments.json:
            json.dump(result, sys.stdout, indent=1, sort_keys=True)
            sys.stdout.write("\n")
        else:
            sys.stdout.write(merge_reruns_report(result, since_ms=since_ms, until_ms=until_ms))
        return 0
    if arguments.job_coverage:
        return job_coverage(root, history, build=arguments.build)
    if arguments.builds:
        sys.stdout.write(builds_report(builds(read_records(history)), limit=max(1, arguments.limit),
                                       now_ms=now_ms))
        return 0
    if arguments.estimates or arguments.trace:
        if arguments.trace:
            origin = f"{len(arguments.trace)} retained traces"
            forecasts = forecasts_from_traces(arguments.trace, since_ms=since_ms, until_ms=until_ms)
        else:
            origin = os.fspath(history)
            forecasts = forecasts_from_history(read_records(history), since_ms=since_ms, until_ms=until_ms)
        if arguments.json:
            json.dump(estimates_json(forecasts, origin=origin), sys.stdout, indent=1, sort_keys=True)
            sys.stdout.write("\n")
        else:
            sys.stdout.write(estimates_report(forecasts, origin=origin, limit=max(1, arguments.limit)))
        return 0
    scanned = checks_at_head(root)
    executed, reference = executed_at_head(
        root, history, [record for record in read_records(history) if record.get("record") == "run"], scanned)
    result = analyse(history, scanned | executed, since_ms=since_ms, until_ms=until_ms, cascade=arguments.cascade)
    result["inventory"] = {"scanned": len(scanned), "added_from_run": len(executed - scanned),
                           "run": reference}
    if arguments.json:
        json.dump(as_json(result), sys.stdout, indent=1, sort_keys=True)
        sys.stdout.write("\n")
    else:
        sys.stdout.write(report(result, limit=max(1, arguments.limit)))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
