#!/usr/bin/env python3
"""What a change to each file costs the gate, longest first.

    test_job_costs.py [--root ROOT] [--under PATH ...] [--limit N]
                      [--sort tests|wall|jobs] [--format human|json]
    test_job_costs.py [--root ROOT] --file PATH [--format human|json]

A file's `tjm.json` entry names the Test Jobs a change to it makes pending,
and every pending job makes the jobs it depends on pending too. The Test
Worker Pool keeps each job's last measured duration. Joined, they say how
much test time each file costs a gate that changes it — the files worth
splitting, so that a change to one part runs only the jobs that part needs.

The default listing sorts by `tests`: the measured seconds of every non-build
job the file makes pending, summed — the test execution a change to it buys.
`wall` sorts by the time a gate running only those jobs and their builds would
take with the pool to itself (`test_job_gate.estimate_remaining`: the longest
chain of dependencies or the CPU work over the worker CPUs, whichever is
longer). Builds are reported beside the tests, not in them: a build runs in
every gated worktree whatever named it. A job the pool has never measured is
counted as unknown and listed, never guessed. `--file PATH` lists one file's
jobs, longest first, which is what a split would divide.

Reads the committed HEAD's mappings and definitions, and the pool's
measurements; runs nothing and writes nothing.
"""

from __future__ import annotations

import argparse
from dataclasses import dataclass, field
import json
from pathlib import Path
import sys

sys.path.insert(0, str(Path(__file__).resolve().parent))

from test_job_model import (  # noqa: E402
    CommitTree, Definitions, Snapshot, files_by_job, git, read_snapshot, with_repositories,
)

BUILD = "build"


@dataclass
class FileCost:

    path: str
    jobs: tuple[str, ...]
    test_seconds: float = 0.0
    build_seconds: float = 0.0
    longest_job: str | None = None
    longest_seconds: float = 0.0
    wall_seconds: float | None = None
    unmeasured: list[str] = field(default_factory=list)

    def document(self, definitions: Definitions, measured: dict[str, dict]) -> dict[str, object]:
        return {
            "path": self.path,
            "test_seconds": round(self.test_seconds, 1),
            "build_seconds": round(self.build_seconds, 1),
            "wall_seconds": None if self.wall_seconds is None else round(self.wall_seconds, 1),
            "longest_job": self.longest_job,
            "longest_seconds": round(self.longest_seconds, 1),
            "jobs": [
                {"id": job, "kind": definitions.by_id[job].kind, "seconds": seconds_of(measured, job)}
                for job in sorted(self.jobs, key=lambda job: -(seconds_of(measured, job) or 0.0))
            ],
            "unmeasured": self.unmeasured,
        }


def seconds_of(measured: dict[str, dict], job: str) -> float | None:
    record = measured.get(job)
    seconds = record.get("seconds") if isinstance(record, dict) else None
    return float(seconds) if isinstance(seconds, (int, float)) and seconds >= 0 else None


def jobs_by_file(snapshot: Snapshot) -> dict[str, tuple[str, ...]]:
    """Every mapped file's pending jobs: the ones its entry names, through the
    groups only a hub file may name, and the jobs those depend on."""

    definitions = snapshot.definitions
    named: dict[str, set[str]] = {}
    for job, files in files_by_job(snapshot).items():
        for path in files:
            named.setdefault(path, set()).add(job)
    order = {job.id: job.index for job in definitions.jobs}
    result = {}
    for path, jobs in named.items():
        closure = set(jobs)
        for job in jobs:
            closure.update(definitions.dependency_closure(job))
        result[path] = tuple(sorted(closure, key=lambda job: order.get(job, 0)))
    return result


def wall_estimate(jobs: tuple[str, ...], definitions: Definitions, measured: dict[str, dict],
                  cpus: int, target: float) -> float | None:
    import test_job_gate

    gate_jobs = [test_job_gate.GateJob(definitions.by_id[job], None) for job in jobs]
    return test_job_gate.estimate_remaining(
        gate_jobs, measured, definitions, cpus=cpus, target=target, now=0.0)


def costs(snapshot: Snapshot, measured: dict[str, dict], *, cpus: int | None = None,
          target: float | None = None) -> list[FileCost]:

    definitions = snapshot.definitions
    result = []
    for path, jobs in jobs_by_file(snapshot).items():
        cost = FileCost(path=path, jobs=jobs)
        for job in jobs:
            seconds = seconds_of(measured, job)
            if seconds is None:
                cost.unmeasured.append(job)
                continue
            if definitions.by_id[job].kind == BUILD:
                cost.build_seconds += seconds
                continue
            cost.test_seconds += seconds
            if seconds > cost.longest_seconds:
                cost.longest_job, cost.longest_seconds = job, seconds
        if cpus is not None and target is not None and not cost.unmeasured:
            cost.wall_seconds = wall_estimate(jobs, definitions, measured, cpus, target)
        result.append(cost)
    return result


SORT_KEYS = {
    "tests": lambda cost: (cost.test_seconds, cost.path),
    "wall": lambda cost: (cost.wall_seconds or 0.0, cost.path),
    "jobs": lambda cost: (len(cost.jobs), cost.path),
}


def ranked(file_costs: list[FileCost], *, sort: str, under: list[str]) -> list[FileCost]:
    def selected(path: str) -> bool:
        return not under or any(path == prefix or path.startswith(prefix.rstrip("/") + "/")
                                for prefix in under)

    chosen = [cost for cost in file_costs if selected(cost.path)]
    return sorted(chosen, key=SORT_KEYS[sort], reverse=True)


def describe(seconds: float | None) -> str:
    if seconds is None:
        return "?"
    if seconds < 60:
        return f"{seconds:.0f}s"
    if seconds < 3600:
        return f"{seconds / 60:.1f}m"
    return f"{seconds / 3600:.1f}h"


def pool_measurements(root: Path | None = None) -> tuple[dict[str, dict], int | None, float | None]:
    """SDScheduler's per-job duration measurements and local worker capacity;
    empty when this host has no recorded history yet."""

    import sdscheduler_client as sds

    measured = sds.read_measurements(root)
    try:
        cpus, target = sds.local_worker_capacity(root)
    except Exception:  # noqa: BLE001 - the wall estimate is advice; the sums stand without it
        cpus, target = None, None
    return measured, cpus, target


def print_listing(rows: list[FileCost], total: int) -> None:
    print(f"{'tests':>7} {'builds':>7} {'wall':>7} {'jobs':>4}  file  (longest job)")
    for cost in rows:
        longest = f"{cost.longest_job} {describe(cost.longest_seconds)}" if cost.longest_job else "-"
        unknown = f"; {len(cost.unmeasured)} never measured" if cost.unmeasured else ""
        print(f"{describe(cost.test_seconds):>7} {describe(cost.build_seconds):>7} "
              f"{describe(cost.wall_seconds):>7} {len(cost.jobs):>4}  {cost.path}  ({longest}{unknown})")
    if len(rows) < total:
        print(f"... {total - len(rows)} more files; make test-job-costs ARGS=\"--limit 0\" lists them all")


def print_file(cost: FileCost, definitions: Definitions, measured: dict[str, dict]) -> None:
    print(f"{cost.path}: {describe(cost.test_seconds)} of tests, {describe(cost.build_seconds)} of builds, "
          f"about {describe(cost.wall_seconds)} for a gate with the pool to itself")
    for job in sorted(cost.jobs, key=lambda job: -(seconds_of(measured, job) or 0.0)):
        print(f"  {describe(seconds_of(measured, job)):>7}  {definitions.by_id[job].kind:<6} {job}")


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    parser.add_argument("--root", type=Path, default=Path(__file__).resolve().parents[1])
    parser.add_argument("--under", action="append", default=[], metavar="PATH",
                        help="only files at or below PATH (repeatable)")
    parser.add_argument("--limit", type=int, default=40, help="rows to list; 0 lists every file")
    parser.add_argument("--sort", choices=sorted(SORT_KEYS), default="tests")
    parser.add_argument("--file", metavar="PATH", help="list one file's pending jobs instead")
    parser.add_argument("--format", choices=("human", "json"), default="human")
    arguments = parser.parse_args(argv)

    root = arguments.root.resolve()
    head = git(root, "rev-parse", "--verify", "HEAD").decode().strip()
    snapshot = read_snapshot(with_repositories(root, CommitTree(root, head)))
    measured, cpus, target = pool_measurements(root)
    file_costs = costs(snapshot, measured, cpus=cpus, target=target)
    definitions = snapshot.definitions

    if arguments.file is not None:
        match = [cost for cost in file_costs if cost.path == arguments.file]
        if not match:
            print(f"{arguments.file} names no Test Job at {head[:12]}", file=sys.stderr)
            return 1
        if arguments.format == "json":
            print(json.dumps(match[0].document(definitions, measured), indent=2))
        else:
            print_file(match[0], definitions, measured)
        return 0

    rows = ranked(file_costs, sort=arguments.sort, under=arguments.under)
    total = len(rows)
    if arguments.limit > 0:
        rows = rows[:arguments.limit]
    if arguments.format == "json":
        print(json.dumps({"commit": head, "sort": arguments.sort, "files": total,
                          "rows": [cost.document(definitions, measured) for cost in rows]}, indent=2))
    else:
        print_listing(rows, total)
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
