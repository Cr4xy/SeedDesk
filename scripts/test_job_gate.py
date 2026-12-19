#!/usr/bin/env python3
"""The job gate: what `make check` and `make test-all` run.

    test_job_gate.py run --root ROOT [--hand-over runtime [--defer-runtime --hand-over-result FILE]
                                      | --hand-over "apps ID ..."] [--full-repository] [--keep-going]
    test_job_gate.py build --root ROOT --hand-over runtime | --hand-over "apps ID ..." [--preview]

`scripts/test-all.sh` runs the validator first (`make tree-check`), then this:

1. The base. A chat's gate compares its commit with `git merge-base HEAD
   refs/heads/<base branch>`, the merge manager's with the canonical commit it
   integrates onto, and a canonical checkout has none
   (`scripts/gate_plan.py`). Before it plans, a chat's gate pins every
   configured asset repository clone it reads but does not own at the commit
   the clone stands on, and reads a snapshot of that commit from then on
   (`pin_asset_repository_clones`, `scripts/asset_repository_pins.py`).
2. The pending jobs of those two trees, as SDScheduler, which alone selects,
   keys and proves jobs, plans them (`plan`): why each is pending, its key and
   the run order. SDScheduler keeps the proofs in its `proofs.txt`; a gate
   given no proof store (`SEEDDESK_PROOF_STORE`) counts no job as proven and
   records none. A
   checkout with uncommitted changes has no trustworthy key: every job runs and
   no proof is read or written.
3. SDScheduler (`scripts/sdscheduler_client.py`) schedules and runs the
   selected jobs across this machine and any configured remote runners,
   recording each pass's proof itself and runtime component outputs as jobs pass.
4. On canonical collision (`SEEDDESK_GATE_CANONICAL_COLLISION`), asset
   repository collision (`SEEDDESK_GATE_REPOSITORY_COLLISION`), or a clean
   canonical refresh (`SEEDDESK_GATE_CANONICAL_REFRESH`) that changes any of
   this gate's jobs, the gate cancels its running SDScheduler request and
   either exits 3 (collision) or asks the broker to merge and exits 4
   (restart on the merged checkout).
5. When every pending job passed, the gate builds and exports what its caller
   takes from it (`--hand-over`): SeedDesk's own release runtime (or fault
   runtime for a VM lab), or the changed applications' payloads and catalogs.
   That build is a separate `local_only` request on this machine: the request
   in step 4 exports nothing, so gate runner servers may run any of its jobs,
   and nothing built on a server is installed or run here.
"""

from __future__ import annotations

import argparse
from collections.abc import Collection, Mapping
from contextlib import contextmanager
import ctypes
from dataclasses import dataclass, field, replace
import errno
from functools import wraps
import json
import os
from pathlib import Path
import re
import select
import shutil
import subprocess
import sys
import tempfile
import time
from typing import Callable

SCRIPTS = Path(__file__).resolve().parent
if os.fspath(SCRIPTS) not in sys.path:
    sys.path.insert(0, os.fspath(SCRIPTS))

import app_location  # noqa: E402
from app_location import build_identity_root  # noqa: E402
import asset_repository_pins  # noqa: E402
import atomic_file  # noqa: E402
import component_store  # noqa: E402
import gate_history  # noqa: E402
import repository_compatibility  # noqa: E402
import runtime_components  # noqa: E402
import sdscheduler_client as sds  # noqa: E402
from process_scope import CommandCancelled, command_main  # noqa: E402
from gate_plan import (  # noqa: E402
    BASE_BRANCH_ENVIRONMENT,
    PendingError,
    committed_snapshot,
    head_commit,
    named_keys,
    pending_plan,
    plan_document,
    proof_store_directory,
    resolve_base,
    run_order,
    scheduler_plan,
)
from test_job_model import (  # noqa: E402
    DEFINITIONS_FILE,
    KINDS,
    CommitTree,
    Definitions,
    Job,
    ModelError,
    WorkingTree,
    files_by_job,
    git,
    keep,
    read_snapshot,
    repository_head,
    repository_is_clean,
    with_repositories,
)
from test_job_runner import EVENTS_NAME, LOG_NAME, PROGRESS_NAME, RESULT_NAME, read_result  # noqa: E402

# fixture-dependency: scripts/source-fingerprint.sh


def source_fingerprint(root: Path) -> str:
    """Use the transaction's source rules, including its generated-file
    exclusions, without taking Git's optional index locks."""

    completed = subprocess.run(
        ["sh", "-c", 'git() { command git --no-optional-locks "$@"; }; '
         '. "$1"; seeddesk_source_fingerprint', "gate-source-fingerprint",
         os.fspath(SCRIPTS / "source-fingerprint.sh")],
        cwd=root, capture_output=True, text=True, check=False)
    value = completed.stdout.strip()
    if completed.returncode != 0 or len(value) != 64 or any(c not in "0123456789abcdef" for c in value):
        raise GateError(f"the source fingerprint cannot be read: {completed.stderr.strip()[-2000:]}")
    return value


def capture_source_fingerprints(root: Path) -> dict[Path, str]:
    """Capture sources before planning; independent clone failures stay scoped."""
    fingerprints = {}
    workspace = os.environ.get(WORKSPACE_ENVIRONMENT, "")
    strict = {os.path.realpath(root), *(os.path.realpath(path)
                                     for _name, path in opened_repository_worktrees(root))}
    for checkout in [root, *(repository.checkout for repository in app_location.host_repositories())]:
        try:
            fingerprints[checkout] = source_fingerprint(checkout)
        except (OSError, ModelError, GateError) as error:
            if not os.path.isabs(workspace) or os.path.realpath(checkout) in strict:
                raise GateError(f"checkout {checkout}: {error}") from None
    return fingerprints


def short(commit: str | None) -> str:
    return "no commit" if commit is None else commit[:12]


def describe_change(planned: str, found: str | None, same_files: bool) -> str | None:

    if found != planned:
        return f"moved from {planned[:12]} to {short(found)}"
    if not same_files:
        return f"changed beside its commit {planned[:12]}"
    return None


def describe_clone(root: Path, name: str, item: "GatedRepository") -> str:
    """How a refusal names a repository the chat does not own."""

    if asset_repository_pins.is_snapshot(root, item.checkout):
        return f"the snapshot of asset repository {name} this gate pinned ({item.checkout})"
    return f"the clone of asset repository {name} ({item.checkout})"


HOST_UNAVAILABLE_PREFIX = "SeedDesk host unusable: "
HOST_UNAVAILABLE_STATUS = 78
FAILURE_STATUS = 1
ERROR_STATUS = 2
CANONICAL_MOVED_STATUS = 3
CANONICAL_MERGE_STATUS = 4

CANONICAL_COLLISION_ENVIRONMENT = "SEEDDESK_GATE_CANONICAL_COLLISION"
CANONICAL_COLLISION_SCHEMA = 1
REPOSITORY_COLLISION_ENVIRONMENT = "SEEDDESK_GATE_REPOSITORY_COLLISION"
CANONICAL_REFRESH_ENVIRONMENT = "SEEDDESK_GATE_CANONICAL_REFRESH"
CANONICAL_REFRESH_SCHEMA = 1
REFRESH_OFFER = "offer.json"
REFRESH_ANSWER = "answer.json"
REFRESH_OUTCOME = "outcome.json"
REFRESH_JOBS_NAMED = 6

RUNTIME_JOB = runtime_components.RUNTIME_JOB
GUEST_INPUT_PREPARATION_JOB = "prepare-guest-planning-inputs"
FAULT_RUNTIME_JOB = runtime_components.FAULT_RUNTIME_JOB
MUTATOR_FAULT_RUNTIME_JOB = runtime_components.MUTATOR_FAULT_RUNTIME_JOB
APP_BUILD_PREFIX = "build-app-"
NOT_JUDGED = "not-judged"

REPOSITORY_APPS_ENVIRONMENT = "SEEDDESK_GATE_HAND_OVER_REPOSITORY_APPS"
REPOSITORY_PREVIEW_TARGET = "seeddesk-app-preview-repositories"
LAB_REPOSITORY_APPS_ENVIRONMENT = "SEEDDESK_VM_BUILD_REPOSITORY_APPS"
REPOSITORY_LAB_TARGET = "seeddesk-app-lab-repositories"

STATUS_SECONDS = 60.0
QUEUE_REPORT_SECONDS = 30.0
QUEUE_REPORT_DELAY_SECONDS = 5.0
ESTIMATE_SECONDS = 5.0
ENVIRONMENT_PROBE_SECONDS = 10.0
PROOF_RECHECK_SECONDS = 30.0
FAILURE_TAIL_LINES = 200
FAILURE_TAIL_BYTES = 64 * 1024
MAX_LISTED = 60
REFRESH_OUTCOME_WAIT_SECONDS = 60.0

QUEUED_LINE = "Gate queued for the Test Worker Pool; it starts automatically."
STARTING_LINE = "Gate slot free; this gate is starting."
STATUS_LABELS = (
    "Test jobs",
    "Full Repository jobs",
    "VM bundle builds",
    "Preview builds",
    "Pending app builds and Clippy",
)


def names_machine(text: str, machine: str) -> bool:
    return re.search(rf"(?<![\w/:.-]){re.escape(machine)}(?![\w/:-])", text) is not None


class HostUnusable(RuntimeError):
    """This host cannot gate at all (no space for the guest's planning inputs): a host condition, never a verdict."""


class GateError(RuntimeError):
    """The gate could not decide what to run."""


@dataclass(frozen=True)
class CanonicalCollision:
    """What the broker found when canonical or a chat asset repository branch
    moved under this gate and stopped merging cleanly."""

    incoming: str
    merged_tree: str
    conflict_count: int
    repository: str | None = None
    source_label: str | None = None

    def describe(self, *, capitalized: bool = True) -> str:
        if self.repository is not None:
            return f"{self.repository}'s branch"
        if self.source_label is not None:
            return f"{'Your' if capitalized else 'your'} parent chat's branch `{self.source_label}`"
        return "Canonical" if capitalized else "canonical"


class CollisionRequestError(ValueError):

    def __init__(self, message: str, source_label: str | None):
        super().__init__(message)
        self.source_label = source_label


class UnkeyableMerge(Exception):
    """A merged tree this gate cannot key with the scripts it started with."""


def canonical_collision_path() -> Path | None:
    value = os.environ.get(CANONICAL_COLLISION_ENVIRONMENT)
    return Path(value) if value else None


def repository_collision_path() -> Path | None:
    value = os.environ.get(REPOSITORY_COLLISION_ENVIRONMENT)
    return Path(value) if value else None


def read_canonical_collision(path: Path, head: str, *, repository: bool = False) -> CanonicalCollision | None:
    try:
        text = path.read_text(encoding="utf-8")
    except FileNotFoundError:
        return None
    except OSError as error:
        raise ValueError(f"it cannot be read ({error})") from None
    try:
        document = json.loads(text)
    except ValueError:
        raise ValueError("it is not JSON") from None
    label = document.get("source_label") if isinstance(document, dict) else None
    source_label = label if isinstance(label, str) else None
    if not isinstance(document, dict) or document.get("schema") != CANONICAL_COLLISION_SCHEMA:
        raise CollisionRequestError("it is not a request this gate knows", source_label)
    if document.get("head") != head:
        raise CollisionRequestError(f"it is about commit {str(document.get('head'))[:12]}, not {head[:12]}", source_label)
    incoming = document.get("incoming")
    tree = document.get("merged_tree")
    conflicts = document.get("conflict_count")
    if not (isinstance(incoming, str) and isinstance(tree, str) and isinstance(conflicts, int)
            and not isinstance(conflicts, bool)):
        raise CollisionRequestError("it does not name the merge it describes", source_label)
    name = document.get("repository")
    if repository != isinstance(name, str):
        raise CollisionRequestError("it does not name the repository it describes" if repository
                                    else "it describes an asset repository rather than canonical", source_label)
    if label is not None and source_label is None:
        raise CollisionRequestError("it does not name the source it describes", None)
    return CanonicalCollision(incoming, tree, conflicts, name if repository else None, source_label)


def moved_while_gating(collisions: list[CanonicalCollision]) -> str:
    if all(collision.repository is None and collision.source_label is None for collision in collisions):
        return "canonical moved while it ran, and this commit no longer merges into it"
    moved = [collision.describe(capitalized=False) for collision in collisions]
    return (f"{' and '.join(moved)} moved while it ran, and this chat's work no longer merges into "
            + ("it" if len(moved) == 1 else "them"))


def canonical_refresh_path() -> Path | None:
    value = os.environ.get(CANONICAL_REFRESH_ENVIRONMENT)
    return Path(value) if value else None


@dataclass(frozen=True)
class CanonicalOffer:
    sequence: int
    head: str
    incoming: str
    merged_tree: str
    source_label: str | None = None

    def describe(self, *, capitalized: bool = True) -> str:
        if self.source_label is not None:
            return f"{'Your' if capitalized else 'your'} parent chat's branch `{self.source_label}`"
        return "Canonical" if capitalized else "canonical"


@dataclass(frozen=True)
class CanonicalMergeOutcome:
    merged: bool
    head: str
    reason: str = ""


def _read_refresh_document(path: Path) -> dict | None:
    try:
        text = path.read_text(encoding="utf-8")
    except FileNotFoundError:
        return None
    except OSError as error:
        raise ValueError(f"it cannot be read ({error})") from None
    try:
        document = json.loads(text)
    except ValueError:
        raise ValueError("it is not JSON") from None
    if not isinstance(document, dict) or document.get("schema") != CANONICAL_REFRESH_SCHEMA:
        raise ValueError("it is not an offer this gate knows")
    return document


def _is_commit_id(value: object) -> bool:
    return (isinstance(value, str) and len(value) in (40, 64)
            and all(character in "0123456789abcdef" for character in value))


def read_canonical_offer(directory: Path, head: str) -> CanonicalOffer | None:
    document = _read_refresh_document(directory / REFRESH_OFFER)
    if document is None or document.get("head") != head:
        return None
    sequence = document.get("sequence")
    incoming = document.get("incoming")
    tree = document.get("merged_tree")
    label = document.get("source_label")
    if not (isinstance(sequence, int) and not isinstance(sequence, bool) and sequence > 0
            and _is_commit_id(incoming) and _is_commit_id(tree)):
        raise ValueError("it does not name the merge it offers")
    if label is not None and not isinstance(label, str):
        raise ValueError("it does not name the source it describes")
    return CanonicalOffer(sequence, head, incoming, tree, label)


def write_refresh_answer(directory: Path, offer: CanonicalOffer, answer: str, jobs: list[str]) -> None:
    atomic_file.write_text(directory / REFRESH_ANSWER, json.dumps({
        "schema": CANONICAL_REFRESH_SCHEMA, "sequence": offer.sequence, "head": offer.head,
        "incoming": offer.incoming, "answer": answer, "jobs": jobs,
    }) + "\n")


def read_refresh_outcome(directory: Path, offer: CanonicalOffer) -> CanonicalMergeOutcome | None:
    document = _read_refresh_document(directory / REFRESH_OUTCOME)
    if document is None or document.get("sequence") != offer.sequence:
        return None
    outcome = document.get("outcome")
    head = document.get("head")
    reason = document.get("reason", "")
    if outcome not in ("merged", "declined") or not _is_commit_id(head) or not isinstance(reason, str):
        raise ValueError("it does not say how the merge ended")
    if outcome == "declined" and head != offer.head:
        raise ValueError("it declined the merge but names another commit")
    return CanonicalMergeOutcome(outcome == "merged", head, reason)


def why_not_the_merge_gone_on_with(root: Path, directory: Path | None, started: str, head: str) -> str | None:
    if directory is None:
        return "no merge was offered to this gate"
    try:
        document = _read_refresh_document(directory / REFRESH_OUTCOME)
    except ValueError as error:
        return f"Mutator's account of the merge it made cannot be used: {error}"
    if document is None:
        return "Mutator made no merge for this gate"
    named = document.get("head")
    if document.get("outcome") not in ("merged", "declined") or not _is_commit_id(named):
        return "Mutator's account of the merge it made does not say how it ended"
    if named != head:
        return f"the last commit Mutator named for this gate to go on with is {named[:12]}"
    contains = subprocess.run(["git", "-C", os.fspath(root), "merge-base", "--is-ancestor", started, head],
                              stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL, check=False)
    if contains.returncode != 0:
        return f"it does not contain {started[:12]}"
    return None


def _affected_keys(root: Path, plan: "Plan", wanted: Collection[str], *, head_tree: str | None = None,
                   asset_trees: Mapping[str, str] | None = None) -> list[str]:

    merged = named_keys(root, wanted, head_tree=head_tree, asset_trees=asset_trees)
    return [identifier for identifier in wanted
            if plan.keys.get(identifier) is None or merged.get(identifier) != plan.keys.get(identifier)]


def _affected_by_merged_tree(root: Path, offer: CanonicalOffer, plan: "Plan") -> tuple[list[str], str | None]:
    every = [job.job.id for job in plan.jobs]
    if not plan.keyed or not plan.keys:
        return every, None
    try:
        return _affected_keys(root, plan, every, head_tree=offer.merged_tree), None
    except (PendingError, ModelError, OSError, ValueError) as error:
        return every, str(error)


def _affected_by_collision(root: Path, collision: CanonicalCollision, plan: "Plan",
                           candidates: Collection[str]) -> list[str]:
    wanted = list(dict.fromkeys(candidates))
    if not wanted or not plan.keyed or not plan.keys:
        return list(candidates)
    try:
        if collision.repository is None:
            return _affected_keys(root, plan, wanted, head_tree=collision.merged_tree)
        if collision.repository not in plan.repositories:
            return list(candidates)
        return _affected_keys(root, plan, wanted, head_tree=plan.head,
                              asset_trees={collision.repository: collision.merged_tree})
    except (PendingError, ModelError, OSError, ValueError):
        return list(candidates)




@dataclass
class GateJob:
    job: Job
    key: str | None = None
    reasons: tuple[str, ...] = ()
    name: str = ""
    occurrence: str = ""
    focus: tuple[str, ...] = ()
    handed_over: bool = False
    with_gate: bool = False
    documents: tuple[dict, ...] = ()
    state: str = "waiting"
    message: str = ""
    not_run_by: dict | None = None
    failure_status: int | None = None
    started: float = 0.0
    seconds: float = -1.0
    output: Path | None = None
    log_path: Path | None = None
    venue: str = "local"
    environment: dict[str, str] = field(default_factory=dict)
    failed_before: bool = False
    # SDScheduler passed it, and this gate judged it failed after all (its sources moved, or its skipped tests did
    # not match the environment it planned): the gate's attempt reports how many.
    judged_failed: bool = False

    @property
    def id(self) -> str:
        return self.name or self.job.id

    @property
    def execution_id(self) -> str:
        return self.occurrence or self.job.id


def mark_not_run(job: GateJob, *, by: str, source: str, reason: str, message: str | None = None,
                 observed: str = "not-run") -> None:
    """Record at its decision that `job` will not run: who decided (`by`, the gate or the scheduler),
    which decision (`source`) and why (`reason`). The only place a job becomes "not-run"
    (`scripts/not_run_check.py`); a job that already has a result keeps it."""

    if any(not isinstance(value, str) or not value.strip() for value in (by, source, reason)):
        raise GateError(f"{job.id} would be not run without naming who decided it, which decision and why")
    if job.state not in ("waiting", "running"):
        return
    job.state, job.not_run_by = "not-run", {"by": by, "source": source, "reason": reason}
    job.message = message or f"{job.id} will not run: the {by} withdrew it because {reason}"
    observe_finished(job, observed)


def count(number: int, noun: str) -> str:
    return f"{number} {noun}{'' if number == 1 else 's'}"


def gate_clock() -> float:
    return time.monotonic()


def gate_wall() -> float:
    return time.time()


def process_started() -> float | None:
    try:
        ticks = int(Path("/proc/self/stat").read_text().rsplit(")", 1)[1].split()[19])
        boot = next(int(line.split()[1]) for line in Path("/proc/stat").read_text().splitlines()
                    if line.startswith("btime "))
        return boot + ticks / os.sysconf("SC_CLK_TCK")
    except (OSError, ValueError, IndexError, StopIteration):
        return None


def clock_time(wall: float) -> str:
    return time.strftime("%H:%M:%S", time.localtime(wall)) + ".%d" % (int(wall * 10) % 10)


class GateTimes:

    STEPS = (("process", "process began"), ("planning", "planning"), ("chosen", "jobs chosen"),
             ("submitted", "submitted"), ("first_start", "first start read"))

    def __init__(self):
        self.tree_check: float | None = None
        self.steps: dict[str, float] = {}
        self.said = False

    def mark(self, step: str) -> None:
        self.steps.setdefault(step, gate_wall())

    def lines(self) -> list[str]:
        steps = [(words, self.steps[step]) for step, words in self.STEPS if step in self.steps]
        if len(steps) <= 1:
            return []
        (words, began), later = steps[0], steps[1:]
        checked = "" if self.tree_check is None else f"tree check {self.tree_check:.1f} s, "
        return [f"Gate steps: {checked}{words} {clock_time(began)}, then "
                + ", ".join(f"{words} +{wall - began:.1f}" for words, wall in later) + " s."]

    def say(self, say: Callable[[str], None]) -> None:
        if self.said:
            return
        self.said = True
        try:
            for line in self.lines():
                say(line)
        except Exception:  # noqa: BLE001 - timing report only
            pass


def describe_seconds(seconds: float) -> str:
    seconds = max(0, int(round(seconds)))
    if seconds < 90:
        return f"{seconds} s"
    minutes = (seconds + 30) // 60
    if minutes < 90:
        return f"{minutes} min"
    return f"{minutes // 60} h {minutes % 60:02d} min"


def log_tail(path: Path) -> tuple[list[str], list[str]]:
    """The last lines of a job's log, and every host-unusable line in it."""

    try:
        with path.open("rb") as stream:
            size = stream.seek(0, os.SEEK_END)
            stream.seek(max(0, size - FAILURE_TAIL_BYTES))
            tail = stream.read().decode("utf-8", "replace").splitlines()
            if size > FAILURE_TAIL_BYTES and tail:
                tail = tail[1:]
            stream.seek(0)
            host = []
            for raw in stream:
                if raw.startswith(HOST_UNAVAILABLE_PREFIX.encode()):
                    host.append(raw.decode("utf-8", "replace").rstrip("\n"))
                    if len(host) >= 8:
                        break
    except OSError:
        return [], []
    return tail[-FAILURE_TAIL_LINES:], host



PROGRESS_DIRECTORY_ENVIRONMENT = "SEEDDESK_GATE_PROGRESS_DIRECTORY"
MAX_OBSERVED_REASONS = 32
_CHECK_COLLECTOR: object | None = None


def _attempt_identity() -> str:
    return (
        os.environ.get("SEEDDESK_GATE_PROGRESS_ATTEMPT")
        or os.environ.get("SEEDDESK_GATE_ATTEMPT_ID")
        or ""
    )


def _collect_check_event(event: str, **fields: object) -> None:
    global _CHECK_COLLECTOR
    if _CHECK_COLLECTOR is None:
        return
    try:
        _CHECK_COLLECTOR.observe({"event": event, "at": time.monotonic(), **fields})
    except Exception:  # noqa: BLE001 - observation only
        _CHECK_COLLECTOR = None


def observe(event: str, **fields: object) -> None:
    _collect_check_event(event, **fields)
    if not os.environ.get(PROGRESS_DIRECTORY_ENVIRONMENT):
        return
    import job_trace

    job_trace.emit(event, **fields)


def observe_planned(job: GateJob) -> None:
    has_trace = bool(os.environ.get(PROGRESS_DIRECTORY_ENVIRONMENT))
    if not has_trace and _CHECK_COLLECTOR is None:
        return
    import job_trace

    reasons = list(job.documents[:MAX_OBSERVED_REASONS])
    dropped = len(job.documents) - len(reasons)
    while True:
        fields = {"job": job.id, "kind": job.job.kind, "reasons": reasons, "reasons_dropped": dropped}
        size = len(json.dumps({"event": "job_planned", "at": time.monotonic(), **fields},
                              separators=(",", ":"))) + 1
        if size <= job_trace.MAX_EVENT or not reasons:
            break
        reasons.pop()
        dropped += 1
    _collect_check_event("job_planned", **fields)
    if has_trace:
        job_trace.emit("job_planned", **fields)


def observed_state(state: str) -> str:
    return "host-unavailable" if state == NOT_JUDGED else state


def observe_finished(job: GateJob, outcome: str) -> None:
    fields: dict[str, object] = {"job": job.id, "outcome": outcome}
    if outcome in ("passed", "failed") and job.seconds >= 0:
        fields["seconds"] = round(job.seconds, 3)
    observe("job_finished", **fields)


def read_vm_cases(output: Path) -> list[dict]:
    try:
        document = json.loads((output / "vm-case-chain.json").read_text())
        return (document["outcomes"] if isinstance(document, dict) and document.get("schema") == 1
                and isinstance(document.get("outcomes"), list) else [])
    except (OSError, ValueError, TypeError):
        return []


def write_unstarted_summary(plan: "Plan", directory: Path, status: int, reason: str, *,
                            operation: str = "full-repository-keep-going", planning_proofs_read: bool = False) -> Path:
    now = round(time.time() * 1000)
    document = {
        "schema": 1, "operation": operation, "commit": plan.head,
        "accepted": False, "proofs_read": planning_proofs_read, "proofs_written": False,
        "state": "cancelled" if status >= 128 else "failed", "exit_status": status, "host_condition": None,
        "started_unix_ms": now, "finished_unix_ms": now, "seconds": 0,
        "jobs": [{"job": job.id, "kind": job.job.kind, "depends_on": list(job.job.depends_on),
                  "state": "not-run", "reason": reason,
                  "not_run_by": {"by": "gate", "source": "not-started", "reason": reason},
                  "blocked_by": None, "failed_dependency": None,
                  "record_directory": None, "run_record": None, "exit_status": None,
                  "runner_exit_status": None, "seconds": None, "cpu_seconds": None,
                  "executed_checks": None, "checks": {}, "vm_cases": [], "attempts": []}
                 for job in plan.jobs],
    }
    destination = directory / "summary.json"
    atomic_file.write_text(destination, json.dumps(document, indent=2) + "\n", encoding="utf-8")
    return destination


def _read_recorded_checks(output: Path) -> dict[str, str]:
    events_path = output / PROGRESS_NAME / EVENTS_NAME
    if not events_path.is_file():
        return {}
    started: dict[str, str] = {}
    checks: dict[str, str] = {}
    try:
        for line in events_path.read_text(encoding="utf-8", errors="replace").splitlines():
            if not line.strip():
                continue
            event = json.loads(line)
            if not isinstance(event, dict):
                continue
            action = event.get("event")
            key = event.get("key")
            if action == "start" and isinstance(key, str) and isinstance(event.get("check"), str):
                started[key] = event["check"]
            elif action == "finish" and isinstance(key, str) and key in started:
                outcome = event.get("outcome") or ("passed" if event.get("success") else "failed")
                checks[started[key]] = str(outcome)
    except (OSError, ValueError):
        pass
    return checks


def _write_diagnostic_summary(
    plan: "Plan",
    directory: Path,
    status: int,
    *,
    operation: str,
    planning_proofs_read: bool,
    started_unix_ms: int,
    started_monotonic: float,
    host_condition: str | None,
    stopped_by: list[dict],
    vm_keep_going: bool = False,
) -> Path:
    by_id = {job.job.id: job for job in plan.jobs}
    failed_dep_cache: dict[str, tuple[str | None, str | None]] = {}
    tolerates_app_failure = {RUNTIME_JOB, FAULT_RUNTIME_JOB, MUTATOR_FAULT_RUNTIME_JOB}

    def resolve_blocker(job_id: str, visiting: set[str] | None = None) -> tuple[str | None, str | None]:
        if job_id in failed_dep_cache:
            return failed_dep_cache[job_id]
        visiting = set() if visiting is None else set(visiting)
        if job_id in visiting:
            return None, None
        visiting.add(job_id)
        item = by_id.get(job_id)
        if item is None:
            return None, None
        for dep in item.job.depends_on:
            dep_job = by_id.get(dep)
            if dep_job is None:
                continue
            if (vm_keep_going and dep.startswith(APP_BUILD_PREFIX)
                    and (job_id in tolerates_app_failure or item.job.kind == "vm")):
                continue
            if dep_job.state in ("failed", "host-unavailable"):
                failed_dep_cache[job_id] = (dep, dep)
                return dep, dep
            if dep_job.state == "skipped":
                _b, root_dep = resolve_blocker(dep, visiting)
                if root_dep is not None:
                    failed_dep_cache[job_id] = (dep, root_dep)
                    return dep, root_dep
        failed_dep_cache[job_id] = (None, None)
        return None, None

    jobs_out = []
    for job in plan.jobs:
        record_dir = None if job.output is None else os.fspath(job.output)
        vm_cases = [] if job.output is None else read_vm_cases(job.output)
        run_record_path = None
        result_doc = None
        cpu_seconds = None
        executed_checks = None
        checks: dict[str, str] = {}
        exit_status = 0 if job.state == "passed" else job.failure_status
        seconds = None if job.seconds < 0 else round(job.seconds, 3)
        reason = job.message
        if job.output is not None:
            candidate = job.output / RESULT_NAME
            if candidate.is_file():
                run_record_path = os.fspath(candidate)
                try:
                    raw = json.loads(candidate.read_text(encoding="utf-8"))
                    if isinstance(raw, dict):
                        result_doc = raw
                        if isinstance(raw.get("cpu_seconds"), (int, float)):
                            cpu_seconds = round(float(raw["cpu_seconds"]), 3)
                        if isinstance(raw.get("executed_checks"), int):
                            executed_checks = raw["executed_checks"]
                        if isinstance(raw.get("seconds"), (int, float)):
                            seconds = round(float(raw["seconds"]), 3)
                        if isinstance(raw.get("exit_status"), int):
                            exit_status = raw["exit_status"]
                        if isinstance(raw.get("message"), str) and raw["message"]:
                            reason = raw["message"]
                except (OSError, ValueError):
                    pass
            checks = _read_recorded_checks(job.output)

        blocked_by = None
        failed_dependency = None
        if job.state == "skipped":
            blocked_by, failed_dependency = resolve_blocker(job.job.id)
            if failed_dependency is not None:
                reason = f"skipped because {failed_dependency} failed"
            exit_status = None
            run_record_path = None
            seconds = None
            cpu_seconds = None
            executed_checks = None
            checks = {}
            vm_cases = []

        attempt = None
        if job.state in ("passed", "failed", "host-unavailable"):
            attempt = {
                "record_directory": record_dir,
                "run_record": run_record_path,
                "runner_exit_status": exit_status,
                "exit_status": exit_status,
                "seconds": seconds,
                "cpu_seconds": cpu_seconds,
                "executed_checks": executed_checks,
                "checks": checks,
                "vm_cases": vm_cases,
                "result": result_doc,
                "retry": False,
            }
        jobs_out.append({
            "job": job.id,
            "kind": job.job.kind,
            "depends_on": list(job.job.depends_on),
            "state": job.state,
            "reason": reason,
            "not_run_by": job.not_run_by,
            "blocked_by": blocked_by,
            "failed_dependency": failed_dependency,
            "record_directory": record_dir,
            "run_record": run_record_path,
            "exit_status": exit_status,
            "runner_exit_status": exit_status,
            "seconds": seconds,
            "cpu_seconds": cpu_seconds,
            "executed_checks": executed_checks,
            "checks": checks,
            "vm_cases": vm_cases,
            "attempts": [attempt] if attempt is not None else [],
        })
    verdict = ("cancelled" if status >= 128 else "host-unavailable" if status == HOST_UNAVAILABLE_STATUS
               else "passed" if status == 0 else "failed")
    document = {
        "schema": 1,
        "operation": operation,
        "commit": plan.head,
        "accepted": False,
        "proofs_read": planning_proofs_read,
        "proofs_written": False,
        "state": verdict,
        "exit_status": status,
        "stopped_by": stopped_by,
        "host_condition": host_condition,
        "started_unix_ms": started_unix_ms,
        "finished_unix_ms": round(time.time() * 1000),
        "seconds": round(time.monotonic() - started_monotonic, 3),
        "jobs": jobs_out,
    }
    destination = directory / "summary.json"
    atomic_file.write_text(destination, json.dumps(document, indent=2) + "\n", encoding="utf-8")
    return destination


def prepare_full_repository_records(root: Path, directory: Path | None) -> Path:
    import secrets
    if directory is None:
        directory = root / ".artifacts/test-jobs/full-repository" / f"{time.time_ns()}-{secrets.token_hex(3)}"
    elif not directory.is_absolute():
        directory = root / directory
    directory = directory.resolve()
    directory.mkdir(parents=True, exist_ok=False)
    return directory


def report_failed_jobs(jobs: list[GateJob], say: Callable[[str], None]) -> None:
    pattern = re.compile(r"^(?:error(?:\[[^\]]+\])?:|fatal error:|FAIL(?:ED)?\b|ERROR:|"
                         r"test .+ \.\.\. FAILED|thread .+ panicked|Traceback|"
                         r"SeedDesk host unusable:)", re.IGNORECASE)
    for job in jobs:
        if job.state != "failed":
            continue
        log = job.log_path or (None if job.output is None else job.output / LOG_NAME)
        first = job.message
        if log is not None and log.is_file():
            try:
                with log.open(encoding="utf-8", errors="replace") as stream:
                    for line in iter(lambda: stream.readline(8192), ""):
                        line = re.sub(r"\x1b\[[0-?]*[ -/]*[@-~]", "", line).strip()
                        if pattern.match(line):
                            first = line[:1000]
                            break
            except OSError:
                pass
        say(f"{job.id}: FAILED: {first}; log: {log or 'no log available'}")


def report_app_builds(summary: Path, plan: "Plan", say: Callable[[str], None]) -> None:
    document = json.loads(summary.read_text())
    document.update(base=plan.base, planning_note=plan.note)
    for item in document["jobs"]:
        log = None if item["record_directory"] is None else Path(item["record_directory"]) / LOG_NAME
        error = None
        if log is not None and item["state"] != "passed" and log.is_file():
            try:
                with log.open(encoding="utf-8", errors="replace") as stream:
                    for line in stream:
                        line = re.sub(r"\x1b\[[0-9;]*m", "", line).strip()
                        if re.match(r"(?:error(?:\[[^\]]+\])?:|fatal error:)", line):
                            error = line[:1000]
                            break
            except OSError:
                pass
        item.update(log=None if log is None else os.fspath(log), first_compiler_error=error)
        detail = "" if item["state"] == "passed" else ": " + (error or item["reason"] or "no verdict")
        say(f"{item['job']}: {item['state'].upper()}{detail}; log: {log or 'no job started'}")
    atomic_file.write_text(summary, json.dumps(document, indent=2) + "\n", encoding="utf-8")




def _remaining_work(entry: Mapping[str, object] | None, elapsed: float | None) -> tuple[float, float] | None:
    if not isinstance(entry, Mapping):
        return None
    seconds = entry.get("seconds")
    if not isinstance(seconds, (int, float)) or seconds < 0:
        return None
    cpu_seconds = entry.get("cpu_seconds")
    if not isinstance(cpu_seconds, (int, float)) or cpu_seconds < 0:
        cpu_seconds = float(seconds)
    if elapsed is None:
        return float(seconds), float(cpu_seconds)
    left = max(0.0, float(seconds) - max(0.0, elapsed))
    ratio = (left / float(seconds)) if seconds > 0 else 0.0
    return left, float(cpu_seconds) * ratio


def estimate_remaining(
    jobs: list[GateJob],
    measured: dict[str, dict],
    definitions: Definitions,
    *,
    cpus: int,
    target: float,
    now: float,
    elsewhere: object = None,
) -> float | None:
    """Longest remaining dependency chain or total CPU work divided by capacity."""

    unfinished = [job for job in jobs if job.state in ("waiting", "running")]
    if not unfinished:
        return 0.0
    remaining: dict[str, float] = {}
    cpu_work = 0.0
    for job in unfinished:
        work = _remaining_work(measured.get(job.job.id),
                               max(0.0, now - job.started) if job.state == "running" else None)
        if work is None:
            return None
        remaining[job.id] = work[0]
        cpu_work += work[1]
    capacity = max(1.0, cpus * target)
    chain: dict[str, float] = {}
    for job in sorted(unfinished, key=lambda item: item.job.index):
        before = max((chain[dependency] for dependency in job.job.depends_on if dependency in chain), default=0.0)
        chain[job.id] = before + remaining[job.id]
    return max(max(chain.values()), cpu_work / capacity)




def checkout_is_clean(root: Path) -> bool:
    try:
        status = git(root, "status", "--porcelain", "--untracked-files=normal")
    except ModelError:
        return False
    return not status.strip()


@dataclass
class Plan:
    head: str
    base: str | None
    definitions: Definitions
    jobs: list[GateJob]
    proven: tuple[str, ...]
    #: Whether SDScheduler keyed these jobs for committed inputs: their keys stand for proofs.
    keyed: bool
    note: str
    keys: Mapping[str, str] = field(default_factory=dict)
    repositories: Mapping[str, "GatedRepository"] = field(default_factory=dict)
    fingerprints: Mapping[Path, str] = field(default_factory=dict)
    committed_inputs: bool = True
    #: Why this host cannot judge a job (a broken capability, an unavailable guest), by job.
    host_conditions: Mapping[str, str] = field(default_factory=dict)
    #: The environment document each planned job's key covers, as SDScheduler keyed it.
    environments: Mapping[str, Mapping[str, object]] = field(default_factory=dict)


def _short_check_job(job_id: str, kind: str) -> bool:
    return kind == "check" and job_id.startswith(("clippy-", "check-production-"))


def app_build_job(job: Job) -> bool:
    return ((job.kind == "build" and job.id.startswith(("build-rust-app-", "build-rust-shared-")))
            or (job.kind == "check" and job.id.startswith(("clippy-app-", "clippy-shared-"))))


def _gate_jobs(pending, failed: Collection[str], *, keyed: bool) -> list[GateJob]:
    return [GateJob(item.job, item.key if keyed else None, tuple(reason.describe() for reason in item.reasons),
                    documents=tuple(reason.document() for reason in item.reasons),
                    failed_before=item.job.id in failed) for item in pending.pending]


def plan_app_builds(root: Path, store: Path | None, failed: tuple[str, ...], *,
                    compile_checks: bool = False) -> Plan:
    selects = (lambda job: _short_check_job(job.id, job.kind)) if compile_checks else app_build_job
    clean = checkout_is_clean(root)
    if clean:
        plan = plan_gate(root, full_repository=False, store=store, failed=failed)
    else:
        head, base = head_commit(root), resolve_base(root)
        snapshot = read_snapshot(with_repositories(root, WorkingTree(root, hash_inputs=True)))
        if snapshot.problems:
            raise GateError("; ".join(str(problem) for problem in snapshot.problems))
        # Uncommitted edits describe no commit: SDScheduler compares the working tree with the base, reads no proof.
        pending = pending_plan(plan_document(root, base=base, failed=failed, dirty=True, ignore_proofs=True,
                                             environments=True), snapshot)
        plan = Plan(head, base, pending.definitions, _gate_jobs(pending, failed, keyed=False), (), False, "",
                    repositories=gated_repositories(snapshot), host_conditions=pending.host_conditions,
                    environments=pending.environments)
    selected = {item.id for item in plan.jobs if selects(item.job)}
    for identifier in tuple(selected):
        selected.update(plan.definitions.dependency_closure(identifier))
    jobs = [item for item in plan.jobs if item.id in selected]
    unsupported = [item.id for item in jobs if not (selects(item.job)
                   or (item.job.kind == "build" and item.id.startswith("build-rust-")))]
    if unsupported:
        raise GateError("App build dependencies include jobs outside Rust builds and app Clippy: "
                        + ", ".join(unsupported))
    comparison = f"base {plan.base[:12]}" if plan.base is not None else "no base (canonical checkout)"
    work = "Rust compile checks" if compile_checks else "app builds and Clippy"
    failure = "Compile feedback stops at the first failure." if compile_checks else "Independent jobs continue after failures."
    note = (f"Pending {work} against {comparison}, including uncommitted edits and configured "
            f"asset repositories. {failure} This diagnostic writes no proof, "
            "hands nothing over and accepts nothing.")
    return replace(plan, jobs=jobs, proven=tuple(identifier for identifier in plan.proven
                    if selects(plan.definitions.by_id[identifier])), note=note, committed_inputs=False)


def changed_since_make_check_started(accepts: str, head: str) -> str:
    now = f"stands at {head[:12]}" if head != accepts else "has uncommitted changes"
    return (f"the checkout changed after make check started: make check gates the clean commit {accepts[:12]}, "
            f"and the checkout {now} now. A gate refuses rather than run its diagnostic; commit, then run "
            "make check again")


def plan_gate(root: Path, *, full_repository: bool, store: Path | None, failed: tuple[str, ...],
              keep_going: bool = False, job_kind: str | None = None, record_proofs: bool = False,
              app_builds: bool = False, accepts: str | None = None) -> Plan:
    """What this gate runs, as SDScheduler plans it. `store` is the proof store the gate was given, None for none:
    without one, no proof stands for a job."""

    if app_builds:
        return plan_app_builds(root, store, failed)
    if job_kind is not None and (not full_repository or not keep_going or job_kind not in KINDS):
        raise GateError("Job-kind selection requires the proof-free keep-going Full Repository diagnostic.")
    head = head_commit(root)
    clean = checkout_is_clean(root)
    if accepts is not None and (full_repository or head != accepts or not clean):
        raise GateError(changed_since_make_check_started(accepts, head))
    if full_repository or not clean:
        fingerprints = (capture_source_fingerprints(root)
                        if keep_going and record_proofs and clean else {})
        snapshot = read_snapshot(with_repositories(root, WorkingTree(root), side="working"))
        definitions = snapshot.definitions
        if not definitions.jobs:
            raise GateError(f"the working tree's {DEFINITIONS_FILE} declares no job")
        # Every job runs, or every job of one kind, with what it depends on: no comparison decides which.
        selected = {job.id for job in definitions.jobs if job_kind is None or job.kind == job_kind}
        if not selected:
            raise GateError(f"the diagnostic selected no {job_kind} jobs")
        for identifier in tuple(selected):
            selected.update(definitions.dependency_closure(identifier))
        order = run_order(definitions, selected, failed)
        jobs = [GateJob(definitions.by_id[identifier], None, ("every job runs",),
                        documents=({"kind": "every-job"},), failed_before=identifier in failed)
                for identifier in order]
        note = ("This is the Full Repository diagnostic: every job runs once, no proof is read or written, "
                "and it cannot accept the revision." if full_repository else
                "This checkout has uncommitted changes, which no commit's job keys describe: every job runs, "
                "and no proof is read or written.")
        if job_kind is not None:
            note = (f"This diagnostic runs every {job_kind} job and its dependencies once, "
                    "reads and writes no proof, and cannot accept the revision.")
        # SDScheduler keys every job as it stands, says which this host cannot judge, and, for a sweep of a
        # clean commit, gives the keys its passes are recorded under.
        sweep = keep_going and clean
        planned = pending_plan(plan_document(root, base=None, select_all=True, dirty=not clean, ignore_proofs=True,
                                             environments=True, key_jobs=sorted(selected) if sweep else ()),
                               snapshot)
        keys = dict(planned.named_keys) if sweep else {}
        environments = {**{str(job): document for job, document in planned.named_environments.items()},
                        **planned.environments}
        return Plan(head, None, definitions, jobs, (), bool(keys), note, keys=keys,
                    fingerprints=fingerprints if keys else {}, committed_inputs=False,
                    host_conditions=planned.host_conditions, environments=environments)
    fingerprints = capture_source_fingerprints(root)
    base = resolve_base(root)
    snapshot = committed_snapshot(root, head)
    if not snapshot.definitions.jobs:
        raise GateError(f"HEAD defines no Test Jobs: {DEFINITIONS_FILE} is not committed or declares no job")
    pending = scheduler_plan(root, head, base, failed=failed, snapshot=snapshot, ignore_proofs=store is None,
                             environments=True)
    jobs = [
        GateJob(item.job,
                None if store is None or item.job.id in pending.unkeyed else item.key,
                tuple(reason.describe() for reason in item.reasons),
                documents=tuple(reason.document() for reason in item.reasons), failed_before=item.job.id in failed)
        for item in pending.pending
    ]
    comparison = (f"{head[:12]} against its base {base[:12]}" if base is not None
                  else f"{head[:12]}, a canonical checkout with no base")
    note = f"Test jobs for {comparison}."
    repositories = repositories_note(snapshot.tree)
    if repositories:
        note += " " + repositories
    keys = {job: key for job, key in pending.keys.items() if job not in pending.unkeyed}
    return Plan(head, base, pending.definitions, jobs, pending.proven, True, note, keys,
                repositories=gated_repositories(pending.snapshot), fingerprints=fingerprints,
                host_conditions=pending.host_conditions, environments=pending.environments)


@dataclass(frozen=True)
class GatedRepository:
    checkout: Path
    commit: str
    apps: tuple[str, ...]
    strict: bool = True
    jobs: frozenset[str] = frozenset()


def gated_repositories(snapshot) -> dict[str, GatedRepository]:
    from app_location import APP_MANIFEST
    from test_job_model import CompositeTree

    tree = snapshot.tree
    if not isinstance(tree, CompositeTree):
        return {}
    gated = {}
    files = tree.files()
    named = files_by_job(snapshot)
    definitions = snapshot.definitions
    definition_sources: dict[str, set[str]] = {}
    for job in definitions.jobs:
        sources = {definitions.source(job.id)}
        for dependency in job.depends_on:
            sources.update(definition_sources.get(dependency, ()))
        definition_sources[job.id] = sources
    workspace = os.environ.get(WORKSPACE_ENVIRONMENT, "")
    opened = {os.path.realpath(path) for _name, path in opened_repository_worktrees(tree.seeddesk.root)}
    for name, (repository, part) in tree.parts.items():
        if name in tree.dirty or not isinstance(part, CommitTree):
            continue
        top = f"{repository.path}/"
        apps = sorted(path[len(top):].split("/", 1)[0] for path in files
                      if path.startswith(top) and path[len(top):].count("/") == 1
                      and path.endswith(f"/{APP_MANIFEST}"))
        jobs = frozenset(job.id for job in definitions.jobs
                         if any(path.startswith(top) for path in (*named[job.id], *definition_sources[job.id])))
        strict = not os.path.isabs(workspace) or os.path.realpath(repository.checkout) in opened
        gated[name] = GatedRepository(repository.checkout, part.commit, tuple(apps), strict, jobs)
    return gated


def clone_compatibility(root: Path, head: str, repositories: Mapping[str, GatedRepository],
                        pending: Collection[str], store: Path | None) -> dict[str, repository_compatibility.Finding]:
    """Advice about unopened clones the pending jobs reach; a gate given no proof store reads no build record."""

    if store is None:
        return {}
    pending = set(pending)
    reached = {name: item.commit for name, item in repositories.items()
               if not item.strict and item.jobs & pending}
    return repository_compatibility.assess_repositories(root, head, reached)


#: The file, beside the attempt's `checks.json`, naming the asset repository commits a passing gate accepted. Its
#: form is pinned by `crates/seeddesk-merge-manager/src/tests/accepted_repositories_example.json`.
ACCEPTED_REPOSITORIES_FILE = "accepted-repositories.json"
ACCEPTED_REPOSITORIES_VERSION = 1


def record_accepted_repositories(head: str, repositories: Mapping[str, GatedRepository],
                                 say: Callable[[str], None], *, changed: Collection[str] = (),
                                 root: Path | None = None) -> None:
    """Declare accepted clean asset-repo commits to
    .artifacts/gate-progress/<attempt>/accepted-repositories.json; host runs also record via
    SDScheduler's admin socket, whereas Merge Manager's sandbox hides the socket and records after
    re-verifying cleanliness on the host.
    """

    accepted: list[tuple[str, GatedRepository]] = []
    for name, gated in sorted(repositories.items()):
        commit = gated.commit
        try:
            unmoved = repository_head(gated.checkout) == commit and repository_is_clean(gated.checkout)
        except ModelError:
            unmoved = False
        if name in changed or not unmoved:
            say(f"The asset repository {name} moved while this gate ran, so no acceptance of it is recorded.")
            continue
        accepted.append((name, gated))
    attempt = _attempt_identity()
    if root is not None and attempt:
        import job_trace
        if job_trace.valid_attempt(attempt):
            directory = root / ".artifacts/gate-progress" / attempt
            try:
                directory.mkdir(parents=True, exist_ok=True)
                atomic_file.write_text(directory / ACCEPTED_REPOSITORIES_FILE, json.dumps({
                    "version": ACCEPTED_REPOSITORIES_VERSION,
                    "seeddesk": head,
                    "repositories": [{"name": name, "commit": gated.commit, "apps": list(gated.apps)}
                                     for name, gated in accepted],
                }, indent=2) + "\n", encoding="utf-8")
            except OSError as error:
                say(f"The asset repositories this gate accepted could not be declared for the host ({error}).")
    admin_sock = sds.existing_admin_socket(root=root)
    if admin_sock is None:
        return
    recorded = []
    for name, gated in accepted:
        commit = gated.commit
        try:
            sds.accept_repository(head, name, commit, gated.apps, root=root, admin_sock_path=admin_sock)
        except sds.SchedulerError as error:
            say(f"That this gate accepted {name} at {commit[:12]} could not be recorded ({error}).")
            continue
        recorded.append(f"{name} at {commit[:12]}")
    if recorded:
        one = len(recorded) == 1
        say(f"Recorded that this gate accepted {', '.join(recorded)} with this commit: the Mutator installs "
            f"{'its' if one else 'their'} apps at {'that commit' if one else 'those commits'} "
            "without building or checking them again.")


def repositories_note(tree) -> str:
    from test_job_model import CompositeTree

    if not isinstance(tree, CompositeTree):
        return ""
    parts = []
    for name in sorted(tree.parts):
        repository, part = tree.parts[name]
        if name in tree.dirty:
            parts.append(f"{name} with its uncommitted changes, whose jobs run without proofs")
        elif repository.base is None:
            parts.append(f"{name} at {part.label}, with no base")
        else:
            parts.append(f"{name} at {part.label} against its base {repository.base[:12]}")
    shadowed = (f" Its apps take the place of SeedDesk's own {', '.join(sorted(tree.shadowed))}."
                if tree.shadowed else "")
    return "With the asset repositories the host named: " + "; ".join(parts) + "." + shadowed


WORKSPACE_ENVIRONMENT = "SEEDDESK_MUTATOR_WORKSPACE"


def coordinator_clone_lines(root: Path, repositories: Collection[app_location.HostRepository],
                            *, commits: Mapping[str, str] | None = None) -> list[str]:
    branch = os.environ.get(BASE_BRANCH_ENVIRONMENT, "")
    if not os.path.isabs(os.environ.get(WORKSPACE_ENVIRONMENT, "")) \
            or not re.fullmatch(r"mutator/[0-9a-f]{32}/chat-[0-9]+", branch):
        return []
    opened = opened_repository_worktrees(root)
    owned_names = {name for name, _path in opened}
    owned_paths = {os.path.realpath(path) for _name, path in opened}
    lines = []
    for repository in repositories:
        if repository.name in owned_names or os.path.realpath(repository.checkout) in owned_paths:
            continue
        try:
            selected = (commits or {}).get(repository.name) or repository_head(repository.checkout)
            parent = git(repository.checkout, "rev-parse", "--verify", "--quiet",
                         f"refs/heads/{branch}^{{commit}}").decode("ascii").strip()
        except (ModelError, OSError, UnicodeError):
            continue
        if selected and app_location.COMMIT.fullmatch(parent) and selected != parent:
            lines.append(f"Warning: asset repository {repository.name} uses the clone at {selected}; this chat's "
                         f"coordinator branch {branch} is at {parent}. Call "
                         f'open_worktree(repository="{repository.name}") to inherit the coordinator\'s app branch.')
    return lines


def composition_lines(root: Path, tree) -> list[str]:
    lines = [repositories_note(tree)]
    if not lines[0]:
        variable = app_location.HOST_REPOSITORIES_ENVIRONMENT
        lines[0] = (f"No list of asset repositories was handed to this command ({variable} is not set), so it "
                    "composed SeedDesk alone." if app_location.host_input_file() is None else
                    f"The host's list of asset repositories ({variable}) names none, so this composed SeedDesk alone.")
    try:
        repositories = app_location.host_repositories()
        named = {repository.name: repository.checkout for repository in repositories}
    except app_location.HostInputError:
        repositories = ()
        named = {}
    from test_job_model import CompositeTree

    commits = ({name: part.commit for name, (_repository, part) in tree.parts.items()
                if isinstance(part, CommitTree)} if isinstance(tree, CompositeTree) else {})
    lines.extend(coordinator_clone_lines(root, repositories, commits=commits))
    for name, worktree in opened_repository_worktrees(root):
        checkout = named.get(name)
        if checkout is not None and os.path.realpath(checkout) == os.path.realpath(worktree):
            continue
        try:
            head = git(worktree, "rev-parse", "--verify", "--quiet", "HEAD^{commit}").decode().strip()
        except ModelError:
            head = ""
        where = f"This chat's workspace holds a worktree in the asset repository {name} ({worktree})"
        if checkout is not None:
            lines.append(f"{where}, but the host's list gives {name} at {checkout} instead: what this says about "
                         f"{name} is about that checkout, not the chat's worktree.")
        elif not head:
            lines.append(f"{where} whose branch has no commit yet, which the host's list leaves out until its "
                         "first commit: nothing of it is in this answer.")
        else:
            lines.append(f"{where} at {head[:12]}, which the host's list does not name: nothing of it is in this "
                         "answer. The Mutator writes the list again moments after a worktree's commit moves, so "
                         "ask again; make check names the worktree to its own gate either way.")
    return lines


def opened_repository_worktrees(root: Path) -> list[tuple[str, Path]]:
    workspace = os.environ.get(WORKSPACE_ENVIRONMENT, "")
    if not os.path.isabs(workspace):
        return []
    try:
        entries = sorted(Path(workspace).iterdir())
        seeddesk = git(root, "rev-parse", "--path-format=absolute", "--git-common-dir").decode().strip()
    except (OSError, ModelError):
        return []
    found = []
    for entry in entries:
        if not app_location.valid_repository_name(entry.name) or not (entry / ".git").is_file() \
                or os.path.realpath(entry) == os.path.realpath(root):
            continue
        try:
            common = git(entry, "rev-parse", "--path-format=absolute", "--git-common-dir").decode().strip()
        except ModelError:
            continue
        if os.path.realpath(common) != os.path.realpath(seeddesk):
            found.append((entry.name, entry))
    return found


def pin_asset_repository_clones(root: Path, say: Callable[[str], None]) -> None:
    if not os.path.isabs(os.environ.get(WORKSPACE_ENVIRONMENT, "")):
        return
    try:
        repositories = app_location.host_repositories()
    except app_location.HostInputError:
        return
    if not repositories:
        return
    owned = {os.path.realpath(path) for _name, path in opened_repository_worktrees(root)}
    pinning = asset_repository_pins.pin(root, repositories, owned=owned)
    for line in coordinator_clone_lines(root, repositories,
                                       commits={pin.name: pin.commit for pin in pinning.pins}):
        say(line)
    if pinning.host_input is not None:
        os.environ[app_location.HOST_REPOSITORIES_ENVIRONMENT] = os.fspath(pinning.host_input)
        asset_repository_pins.remember_clones(pinning.pins, root=root)
    for line in pinning.lines():
        say(line)


def runtime_composition(definitions: Definitions, *, vm_lab: bool = False) -> str | None:
    for identifier in ((MUTATOR_FAULT_RUNTIME_JOB, FAULT_RUNTIME_JOB, RUNTIME_JOB) if vm_lab else (RUNTIME_JOB,)):
        if identifier in definitions.by_id:
            return identifier
    return None


def hand_over_jobs(definitions: Definitions, hand_over: str, root: Path, *, vm_lab: bool = False) -> list[str]:
    if hand_over == "none":
        return []
    if hand_over == "runtime":
        composition = runtime_composition(definitions, vm_lab=vm_lab)
        if composition is None:
            return []
        return [*definitions.dependency_closure(composition), composition]
    kind, _, identifiers = hand_over.partition(" ")
    if kind != "apps":
        raise GateError(f"unknown hand-over {hand_over!r}")
    import app_catalog

    existing = {app.identifier for app in app_catalog.load_changed_apps(root, set(identifiers.split()))}
    return [f"{APP_BUILD_PREFIX}{identifier}" for identifier in sorted(existing)
            if f"{APP_BUILD_PREFIX}{identifier}" in definitions.by_id]


def stage_apps(root: Path, identifiers: list[str], head: str, *, vm_lab: bool = False) -> None:
    import app_catalog

    target = root / "target"
    selected = set(identifiers)
    apps = app_catalog.load_changed_apps(root, selected)
    builds: dict[str, list] = {}
    for app in apps:
        expected = head if build_identity_root(root, app.directory) == root else app_catalog.app_build_id(root, app)
        builds.setdefault(expected, []).append(app)
    catalogs = (apps,) if vm_lab else tuple(tuple(members) for members in builds.values())
    for members in catalogs:
        app_catalog.validate_artifacts(target, members)
    for expected, members in builds.items():
        for app in members:
            app_catalog.validate_artifact_build_identity(root, target, app, expected)
    app_catalog.stage_artifacts(target, apps, replace_all=False)
    present = {app.identifier for app in apps}
    for removed in selected - present:
        stale = target / "release" / f"{app_catalog.RELEASE_APP_PREFIX}{removed}"
        if stale.is_file() and not stale.is_symlink():
            stale.unlink()
    for members in catalogs:
        app_catalog.validate_staged_artifacts(target, members)
    if vm_lab:
        app_catalog.generate_lab_catalog(target, apps, head, root=root)
        return
    if len(builds) <= 1:
        app_catalog.generate_catalog_outputs(target, apps, next(iter(builds), head), app_only=True, root=root)
    else:
        (target / app_catalog.PREVIEW_CATALOG_TARGET / app_catalog.CATALOG_BINARY / "catalog.json").unlink(
            missing_ok=True)
    app_catalog.generate_build_catalogs(target, {build: tuple(members) for build, members in builds.items()}, root=root)


def stage_repository_apps(root: Path, identifiers: list[str], *,
                          staged_target: str = REPOSITORY_PREVIEW_TARGET) -> list[str]:
    import app_catalog

    target = root / "target"
    staged = target / staged_target
    apps = tuple(app for app in app_catalog.load_changed_apps(root, set(identifiers))
                 if build_identity_root(root, app.directory) != root)
    builds: dict[str, list] = {}
    for app in apps:
        expected = app_catalog.app_build_id(root, app)
        builds.setdefault(expected, []).append(app)
    catalogs = {build: tuple(members) for build, members in builds.items()}
    for expected, members in catalogs.items():
        app_catalog.validate_artifacts(target, members)
        for app in members:
            app_catalog.validate_artifact_build_identity(root, target, app, expected)
    release = staged / "release"
    release.mkdir(parents=True, exist_ok=True)
    for app in apps:
        destination = app_catalog.staged_app_artifact(staged, app)
        temporary = destination.with_name(f".{destination.name}.tmp-{os.getpid()}")
        shutil.copyfile(app_catalog.app_artifact(target, app), temporary)
        os.chmod(temporary, 0o755)
        os.replace(temporary, destination)
    for members in catalogs.values():
        app_catalog.validate_staged_artifacts(staged, members)
    app_catalog.generate_build_catalogs(staged, catalogs, root=root)
    return sorted(app.identifier for app in apps)




def record_environment(failed: list[str], head: str) -> None:
    environment = gate_history.environment_key()
    path = gate_history.history_path()
    if environment is not None and path is not None:
        gate_history.append_failed_jobs(path, environment, failed, commit=head)


def previous_failures() -> tuple[str, ...]:
    environment = gate_history.environment_key()
    path = gate_history.history_path()
    if environment is None or path is None:
        return ()
    return gate_history.read_failed_jobs(path, environment)


GUEST_INPUT_PREPARATION = r'''
import errno, sys
from pathlib import Path
sys.path[:0] = [str(Path(sys.argv[1]) / 'scripts'), str(Path(sys.argv[1]) / 'tests/vm')]
from vm_acceptance.guest_recipes import selected_guest_recipe
from vm_acceptance.provisioning import provisioned_cache_lock
from vm_acceptance.core import HostUnavailable
try:
    recipe = selected_guest_recipe()
except HostUnavailable:
    raise SystemExit(0)
prepare = getattr(recipe, 'prepare_planning_inputs', None)
if prepare is None:
    raise SystemExit(0)
try:
    with provisioned_cache_lock(exclusive=True):
        prepare()
except Exception as error:
    if isinstance(error, OSError) and error.errno in (errno.ENOSPC, errno.EDQUOT):
        print('SeedDesk host unusable: no space for guest planning inputs: ' + str(error), file=sys.stderr)
        raise SystemExit(78)
    print('Guest planning input preparation failed: ' + str(error), file=sys.stderr)
    raise SystemExit(1)
print('SEEDDESK_PLANNING_INPUTS_PREPARED')
'''


def prepare_guest_planning_inputs(root: Path, say: Callable[[str], None]) -> bool:
    """Prepare authenticated guest metadata, routing via SDScheduler when outside a job."""
    if sds.inside_scheduler_job() or os.environ.get(sds.PLACED_ENV) == "1":
        command = [sys.executable, "-I", "-B", "-c", GUEST_INPUT_PREPARATION, os.fspath(root)]
        result = subprocess.run(command, cwd=root, capture_output=True, text=True, check=False)
        receipt = "SEEDDESK_PLANNING_INPUTS_PREPARED"
        for line in (result.stdout + result.stderr).splitlines():
            if line != receipt:
                say(line)
        if result.returncode == HOST_UNAVAILABLE_STATUS:
            raise HostUnusable("no space for guest planning inputs; see the preparation output above")
        if result.returncode:
            raise GateError(f"Guest planning input preparation did not succeed (status {result.returncode}).")
        return receipt in result.stdout.splitlines()

    try:
        reply = sds.run_adhoc(
            root,
            f"{sys.executable} -I -B scripts/test_job_gate.py prepare-guest-inputs --root .",
            kind="build",
            label="guest-planning-inputs",
            history_key="guest-planning-inputs",
            dirty=False,
            local_only=True,
            extra_env={sds.PLACED_ENV: "1"},
            root=root,
        )
        req_id = int(reply["id"])
        outcome = sds.follow_wait(req_id, on_line=say, root=root)
    except sds.SchedulerError as error:
        raise GateError(f"Guest planning input preparation could not run through SDScheduler: {error}") from error
    if outcome.state == "passed":
        return True
    try:
        final_status = sds.status(req_id, root=root, auto_start=False)
    except sds.SchedulerError:
        final_status = {}
    for entry in final_status.get("jobs") or ():
        if entry.get("state") == "failed":
            jid = str(entry.get("id") or "guest-planning-inputs")
            _path, text = sds.read_failed_log_text(root, jid, req_id=req_id, entry=entry)
            for line in text.splitlines()[-60:]:
                say(f"    {line}")
    if HOST_UNAVAILABLE_STATUS in outcome.failed_exits.values():
        raise HostUnusable("no space for guest planning inputs; see the preparation output above")
    raise GateError("Guest planning input preparation did not succeed.")


def run_guest_input_preparation(root: Path, say: Callable[[str], None] = print) -> int:
    try:
        command = [sys.executable, "-I", "-B", "-c", GUEST_INPUT_PREPARATION, os.fspath(root)]
        result = subprocess.run(command, cwd=root, capture_output=True, text=True, check=False)
        for line in (result.stdout + result.stderr).splitlines():
            if line != "SEEDDESK_PLANNING_INPUTS_PREPARED":
                say(line)
        if result.returncode == HOST_UNAVAILABLE_STATUS:
            return HOST_UNAVAILABLE_STATUS
        return 0 if result.returncode == 0 else ERROR_STATUS
    except OSError as error:
        say(f"Guest planning inputs could not be prepared: {error}")
        return ERROR_STATUS


def say_pending(plan: Plan, say: Callable[[str], None]) -> None:
    total = len(plan.definitions.jobs)
    say(f"{len(plan.jobs)} of {total} jobs {'is' if len(plan.jobs) == 1 else 'are'} pending"
        + (f"; {count(len(plan.proven), 'changed job')} {'was' if len(plan.proven) == 1 else 'were'} "
           "proven by earlier gates" if plan.proven else "") + ".")
    for job in plan.jobs[:MAX_LISTED]:
        reason = f": {job.reasons[0]}" if job.reasons else ""
        say(f"  {job.id} [{job.job.kind}]{reason}")
    if len(plan.jobs) > MAX_LISTED:
        say(f"  ... and {len(plan.jobs) - MAX_LISTED} more; make gate-info lists every one and why.")


def say_merge_outcome(offer: CanonicalOffer, outcome: CanonicalMergeOutcome, head: str,
                      say: Callable[[str], None]) -> None:
    source = offer.describe(capitalized=False)
    if outcome.merged:
        say(f"Mutator merged {source} at {offer.incoming[:12]} into this chat as {outcome.head[:12]}. The gate "
            f"goes on with {outcome.head[:12]}, and that merge is the commit it accepts once every pending job "
            "passed; jobs that passed and that the merge leaves unchanged keep their proofs.")
    else:
        say(f"Mutator did not merge {source} at {offer.incoming[:12]} into this chat ({outcome.reason}). The gate "
            f"goes on with {head[:12]}; jobs that passed keep their proofs.")




class TreeCheckFailed(Exception):
    """The tree check this gate ran failed."""


TREE_CHECK_ENVIRONMENT = "SEEDDESK_GATE_TREE_CHECK"


def tree_check_seconds(environment=None) -> float | None:
    values = os.environ if environment is None else environment
    words = values.pop(TREE_CHECK_ENVIRONMENT, "").split()
    try:
        began, ended = (float(word) for word in words)
    except ValueError:
        return None
    return ended - began if ended >= began else None


TREE_CHECK_REFUSALS = {
    3: "The tree check above failed in asset repositories this chat did not open, so this gate stops before building "
       "anything; what it says after the problems is the repair. make tree-check repeats the check.",
}
TREE_CHECK_REFUSAL = ("The tree check above failed, so this gate stops before building anything. Repair what it lists: "
                      "a mapping as \"Keep every file's tjm.json entry current\" in docs/agents/validation.md describes, a Clippy "
                      "finding or a private term as its rule says; make tree-check repeats the check.")


class TreeCheck:
    """Run the checkout tree check before Full Repository planning alongside
    scripts/private_terms_check.py (unproven, as private terms belong to this host rather than the
    tree); a caller-supplied command runs alone.
    """

    def __init__(self, root: Path, command: list[str] | None = None, *, store: Path | None = None):
        self.output = tempfile.TemporaryFile()
        self.private_output = tempfile.TemporaryFile()
        self.status: int | None = None
        private = None
        if command is None:
            command = [sys.executable, "-I", "-B", str(root / "scripts/test_jobs.py"), "--root", str(root), "check"]
            if store is not None:
                command += ["--kept", str(store), "--kept-by", "the Full Repository diagnostic"]
            private = [sys.executable, "-I", "-B", str(root / "scripts/private_terms_check.py"), "--root", str(root)]
        self.began = gate_wall()
        self.process = subprocess.Popen(command, cwd=root, stdin=subprocess.DEVNULL, stdout=self.output,
                                        stderr=subprocess.STDOUT, start_new_session=True)
        self.private = None if private is None else subprocess.Popen(
            private, cwd=root, stdin=subprocess.DEVNULL, stdout=self.private_output, stderr=subprocess.STDOUT,
            start_new_session=True)

    def passed(self) -> None:
        if self.status is None:
            running = self.process.poll() is None
            self.status = self.process.wait()
            if running:
                os.environ[TREE_CHECK_ENVIRONMENT] = f"{self.began} {gate_wall()}"
            self.output.seek(0)
            sys.stdout.write(self.output.read().decode(errors="replace"))
            if self.private is not None:
                if self.private.wait():
                    self.status = 1
                self.private_output.seek(0)
                sys.stdout.write(self.private_output.read().decode(errors="replace"))
            sys.stdout.flush()
        if self.status:
            print(TREE_CHECK_REFUSALS.get(self.status, TREE_CHECK_REFUSAL), file=sys.stderr, flush=True)
            raise TreeCheckFailed(self.status)

    def end(self) -> None:
        import signal
        for process in (self.process, self.private):
            if process is not None and process.poll() is None:
                try:
                    os.killpg(process.pid, signal.SIGTERM)
                except ProcessLookupError:
                    pass
                process.wait()
        self.output.close()
        self.private_output.close()




DEFERRED_HAND_OVER = "deferred"


def proofs_held(root: Path, keys: Collection[str]) -> set[str]:
    """Which of `keys` SDScheduler holds as job proofs; none when it cannot say."""

    wanted = sorted({key for key in keys if key})
    if not wanted:
        return set()
    try:
        return {key for key, proven in sds.proof_status(wanted, root=root).items() if proven}
    except sds.SchedulerError:
        return set()


def _verify_sources(
    root: Path,
    head: str,
    fingerprints: Mapping[Path, str],
    repositories: Mapping[str, GatedRepository] = (),
) -> str | None:
    try:
        found = head_commit(root)
    except PendingError:
        found = None
    same_files = True
    if root in fingerprints:
        try:
            same_files = source_fingerprint(root) == fingerprints[root]
        except GateError:
            same_files = False
    detail = describe_change(head, found, same_files)
    if detail is not None:
        return (f"checkout {root} changed while the gate ran: it {detail}; "
                "restore the clean committed revision, then run make check again.")
    for name, repo in sorted(dict(repositories).items()):
        if not repo.strict:
            continue
        try:
            found = repository_head(repo.checkout)
        except ModelError:
            found = None
        same_files = True
        if repo.checkout in fingerprints:
            try:
                same_files = source_fingerprint(repo.checkout) == fingerprints[repo.checkout]
            except GateError:
                same_files = False
        detail = describe_change(repo.commit, found, same_files)
        if detail is not None:
            return (f"checkout {repo.checkout} changed while the gate ran: asset repository {name} {detail}; "
                    "restore the clean committed revision, then run make check again.")
    return None


def _deposit_component(
    root: Path,
    job_id: str,
    key: str | None,
    head: str,
    outputs: Path | None,
    output_dir: Path | None,
    *,
    sandboxed: bool = False,
) -> str:
    if outputs is None or key is None or not runtime_components.is_component(job_id):
        return ""
    if sandboxed:
        # Component jobs running inside SDScheduler's isolated sandbox deposit directly into
        # SEEDDESK_COMPONENT_STORE (and SDScheduler syncs remote deposits back). Avoid reading
        # caller's empty/stale root/target; report kept when the entry is already present locally.
        import production_build_inputs
        store_key = (
            production_build_inputs.cache_key(key)
            if job_id in runtime_components.ROOT_WORKSPACE_COMPONENTS
            else key
        )
        try:
            with component_store.leased(outputs, store_key):
                return "; its outputs are kept for other checkouts"
        except (component_store.Miss, component_store.StoreError, OSError):
            return ""
    was_reused = runtime_components.reused(output_dir)
    try:
        return runtime_components.deposit(root, job_id, key, head, outputs, built=not was_reused)
    except (runtime_components.ComponentError, component_store.StoreError, OSError) as error:
        return f"; its outputs could not be kept: {error}"


def _job_log_path_from_status(
    req_id: int,
    job_id: str,
    root: Path,
    cache: dict[str, Path],
) -> Path | None:
    if job_id in cache:
        return cache[job_id]
    try:
        st = sds.status(req_id, root=root, auto_start=False)
    except sds.SchedulerError:
        return None
    for entry in st.get("jobs") or ():
        eid = str(entry.get("id", ""))
        log_raw = entry.get("local_log") or (
            entry.get("log") if entry.get("runner", "local") == "local" else None
        )
        if eid and log_raw:
            cache[eid] = Path(str(log_raw))
    return cache.get(job_id)


def _copy_job_log(
    entry: Mapping[str, object],
    records_directory: Path,
    job_id: str,
    *,
    req_id: int | None = None,
    root: Path | None = None,
) -> Path | None:
    local_raw = entry.get("local_log")
    local_truncated = bool(entry.get("local_log_truncated"))
    log_raw = (
        (local_raw if not local_truncated else None)
        or (entry.get("log") if entry.get("runner", "local") == "local" else None)
    )
    dest_dir = records_directory / job_id
    dest = dest_dir / LOG_NAME
    source = Path(str(log_raw)) if log_raw else None
    source_exists = False
    readable_source = False
    if source is not None:
        try:
            source_exists = source.is_file()
            readable_source = source_exists and source.stat().st_size > 0
        except OSError:
            source_exists = False
            readable_source = False

    def _copy_siblings(src: Path) -> None:
        source_dir = src.parent
        for sibling in (RESULT_NAME, "vm-case-chain.json"):
            src_sib = source_dir / sibling
            if src_sib.is_file():
                try:
                    dest_dir.mkdir(parents=True, exist_ok=True)
                    shutil.copyfile(src_sib, dest_dir / sibling)
                except OSError:
                    pass
        src_events = source_dir / PROGRESS_NAME / EVENTS_NAME
        if src_events.is_file():
            try:
                (dest_dir / PROGRESS_NAME).mkdir(parents=True, exist_ok=True)
                shutil.copyfile(src_events, dest_dir / PROGRESS_NAME / EVENTS_NAME)
            except OSError:
                pass

    if source is not None and readable_source:
        dest_dir.mkdir(parents=True, exist_ok=True)
        try:
            shutil.copyfile(source, dest)
        except OSError:
            return source
        _copy_siblings(source)
        return dest
    if source is not None and source_exists:
        _copy_siblings(source)
    materialized = sds.materialize_failed_log(
        root if root is not None else records_directory,
        job_id,
        req_id=req_id,
        entry=entry,
        dest_dir=records_directory,
    )
    if materialized is not None:
        return materialized
    if source is not None and source_exists:
        dest_dir.mkdir(parents=True, exist_ok=True)
        try:
            shutil.copyfile(source, dest)
            return dest
        except OSError:
            return source
    return None


def _emit_gate_failure_diagnostics(
    root: Path,
    job_label: str,
    job_id: str,
    *,
    req_id: int,
    entry: Mapping[str, object] | None,
    log_tail_text: str | None,
    dest_dir: Path | None,
    say: Callable[[str], None],
) -> tuple[Path | None, list[str]]:
    from test_failure_diagnostics import FailureLog

    result = sds.read_failed_log_text(
        root,
        job_id,
        req_id=req_id,
        entry=entry,
        log_tail_text=log_tail_text,
        dest_dir=dest_dir,
    )
    log_path, text = result
    kept = getattr(result, "kept", None)
    tail: list[str] = []
    host_lines: list[str] = []
    if log_path is not None and log_path.is_file():
        tail, host_lines = log_tail(log_path)
    elif text:
        lines = text.splitlines()
        tail = lines[-FAILURE_TAIL_LINES:]
        host_lines = [line for line in lines if line.startswith(HOST_UNAVAILABLE_PREFIX)]
    if host_lines:
        return log_path, host_lines
    if log_path is not None:
        say(sds.format_kept_log_line(job_label, log_path, kept))
    tail_slice = tail[-60:]
    if tail_slice:
        say(f"The last {len(tail_slice)} lines of {job_label}:")
        for line in tail_slice:
            say(f"    {line}")
    if log_path is not None and log_path.is_file():
        diagnostics = FailureLog(log_path)
        diagnostics.read(final=True)
        for block in diagnostics.blocks(job_label):
            say(block)
    elif text:
        diagnostics = FailureLog.from_text(text, Path(f"{job_id}.log"))
        for block in diagnostics.blocks(job_label):
            say(block)
    if entry and entry.get("vm_artifacts"):
        safe = "".join(ch if (ch.isalnum() or ch in "._-") else "_" for ch in job_id) or "job"
        base = dest_dir if dest_dir is not None else (root / ".artifacts" / "test-jobs" / "runs")
        kept_source = entry.get("vm_artifacts")
        artifact_name = (
            "failure-evidence"
            if isinstance(kept_source, str) and os.path.basename(kept_source).startswith("evidence-")
            else "vm-artifacts"
        )
        art_dest = base / safe / artifact_name
        if not art_dest.exists():
            try:
                fetched = sds.fetch_artifacts(
                    req_id, job_id, dest=art_dest, max_bytes=sds.EVIDENCE_FETCH_MAX_BYTES, root=root
                )
                say(f"Fetched failure artifacts of {job_label} to {fetched.get('path', art_dest)}.")
                left = sds.omitted_artifacts_line(fetched, entry.get("runner"))
                if left is not None:
                    say(left)
            except sds.SchedulerError as error:
                say(f"Could not fetch the kept failure artifacts of {job_label}: {error}")
    return log_path, []


def _job_counts(plan: Plan) -> dict[str, int]:
    return {
        "pending": sum(1 for j in plan.jobs if j.state in ("waiting", "not-run", "skipped")),
        "running": sum(1 for j in plan.jobs if j.state == "running"),
        "passed": sum(1 for j in plan.jobs if j.state == "passed"),
        "proven": len(plan.proven) + sum(1 for j in plan.jobs if j.state == "proven"),
        "failed": sum(1 for j in plan.jobs if j.state == "failed"),
    }


_MEASUREMENTS_CACHE_SECONDS = 30.0
_MEASUREMENTS_CACHE: tuple[float, dict[str, dict[str, float]], tuple[int, float]] | None = None


def _cached_gate_measurements() -> tuple[dict[str, dict[str, float]], tuple[int, float]]:
    global _MEASUREMENTS_CACHE
    now = time.monotonic()
    if _MEASUREMENTS_CACHE is not None and (now - _MEASUREMENTS_CACHE[0]) < _MEASUREMENTS_CACHE_SECONDS:
        return _MEASUREMENTS_CACHE[1], _MEASUREMENTS_CACHE[2]
    measured = sds.read_measurements()
    capacity = sds.local_worker_capacity()
    _MEASUREMENTS_CACHE = (now, measured, capacity)
    return measured, capacity


ATTEMPT_STARTED_ENVIRONMENT = "SEEDDESK_GATE_ATTEMPT_STARTED_UNIX_MS"
_ATTEMPT_REPORTER: "sds.AttemptReporter | None" = None
#: The request running this gate's jobs, once submitted: what a report naming no request of its own follows, so the
#: attempt's last word counts the gate's jobs rather than those of a hand-over build submitted after them.
_GATE_REQUEST: int | None = None


def _attempt_reporter(root: Path | None) -> "sds.AttemptReporter | None":

    global _ATTEMPT_REPORTER
    attempt = sds.default_attempt_id()
    if not attempt:
        return None
    if _ATTEMPT_REPORTER is None or _ATTEMPT_REPORTER.attempt_id != attempt:
        if _ATTEMPT_REPORTER is not None:
            # Another attempt's connection would keep that attempt held for as long as this process lives.
            _ATTEMPT_REPORTER.close()
        try:
            started = int(os.environ.get(ATTEMPT_STARTED_ENVIRONMENT, ""))
        except ValueError:
            started = None
        _ATTEMPT_REPORTER = sds.AttemptReporter(
            attempt,
            root=root,
            request_kind=sds.default_request_kind(),
            chat_id=sds.default_chat_id(),
            worktree=None if root is None else os.fspath(root),
            started_unix_ms=started,
        )
    return _ATTEMPT_REPORTER


def _report_attempt(
    root: Path | None,
    *,
    phase: str,
    request_id: int | None = None,
    proven_earlier: int = 0,
    judged_failed: int = 0,
    not_submitted: int = 0,
    forecast: Mapping[str, int] | None = None,
    outcome: str | None = None,
) -> None:
    """Tell SDScheduler what only this gate knows about its attempt; SDScheduler counts the jobs itself."""

    reporter = _attempt_reporter(root)
    if reporter is None:
        return
    reporter.report(
        phase=phase,
        request_id=request_id if request_id is not None else _GATE_REQUEST,
        proven_earlier=proven_earlier,
        judged_failed=judged_failed,
        not_submitted=not_submitted,
        forecast=forecast,
        outcome=outcome,
    )


def _judged_failed(plan: Plan | None) -> int:
    return 0 if plan is None else sum(1 for job in plan.jobs if job.judged_failed)


def _attempt_outcome(exit_code: int) -> str:
    if exit_code == 0:
        return "passed"
    if exit_code == 130:
        return "cancelled"
    return "failed"


def _emit_gate_progress(plan: Plan, *, root: Path | None = None, projection: bool = False,
                        updating: bool = False, reset: bool = False, counts: dict[str, int] | None = None,
                        phase: str | None = None, request_id: int | None = None,
                        queued: bool = False, running: bool = True) -> None:
    use_counts = _job_counts(plan) if counts is None else counts
    remaining: float | None = None
    if not updating and running:
        try:
            measured, (cpus, target) = _cached_gate_measurements()
            remaining = estimate_remaining(
                plan.jobs, measured, plan.definitions, cpus=cpus, target=target, now=time.monotonic()
            )
        except Exception:  # noqa: BLE001 - observation only
            remaining = None
    if running:
        _collect_check_event(
            "estimate",
            key="gate",
            remaining=None if remaining is None else round(max(0.0, float(remaining)), 1),
        )
    if os.environ.get(PROGRESS_DIRECTORY_ENVIRONMENT):
        import job_trace
        if projection:
            job_trace.projection(use_counts, remaining, updating=updating, reset=reset)
        else:
            job_trace.jobs(use_counts)
            job_trace.estimate(remaining)
    resolved_phase = phase or (
        "updating_canonical" if updating else "queued" if queued else "running" if running else "finished"
    )
    _report_attempt(
        root,
        phase=resolved_phase,
        request_id=request_id,
        proven_earlier=len(plan.proven),
        judged_failed=_judged_failed(plan),
        forecast=use_counts if updating else None,
    )


def _check_collision_requests(
    collision_path: Path | None,
    repo_collision_path: Path | None,
    head: str,
    say: Callable[[str], None],
    warned: set[tuple[Path, str]],
    seen: set[tuple[str | None, str, str]],
) -> list[CanonicalCollision]:
    found_list: list[CanonicalCollision] = []
    for path, is_repo in ((collision_path, False), (repo_collision_path, True)):
        if path is None:
            continue
        try:
            item = read_canonical_collision(path, head, repository=is_repo)
        except CollisionRequestError as error:
            key = (path, str(error))
            if key not in warned:
                warned.add(key)
                if is_repo:
                    subject = "an asset repository's branch"
                elif error.source_label is not None:
                    subject = f"your parent chat's branch `{error.source_label}`"
                else:
                    subject = "canonical"
                say(f"The broker's request saying {subject} moved cannot be used: {error}. "
                    "The gate goes on, and the broker decides whether it accepts.")
            continue
        except ValueError as error:
            key = (path, str(error))
            if key not in warned:
                warned.add(key)
                subject = "an asset repository's branch" if is_repo else "canonical"
                say(f"The broker's request saying {subject} moved cannot be used: {error}. "
                    "The gate goes on, and the broker decides whether it accepts.")
            continue
        if item is None:
            continue
        identity = (item.repository, item.incoming, item.merged_tree)
        if identity not in seen:
            seen.add(identity)
            found_list.append(item)
    return found_list


def _open_directory_watch(directory: Path) -> int | None:
    libc = ctypes.CDLL(None, use_errno=True)
    libc.inotify_init1.argtypes = [ctypes.c_int]
    libc.inotify_init1.restype = ctypes.c_int
    libc.inotify_add_watch.argtypes = [ctypes.c_int, ctypes.c_char_p, ctypes.c_uint32]
    libc.inotify_add_watch.restype = ctypes.c_int
    fd = libc.inotify_init1(os.O_NONBLOCK | os.O_CLOEXEC)
    if fd < 0:
        return None
    target = directory.absolute()
    while not target.is_dir() and target != target.parent:
        target = target.parent
    # Closed writes, atomic replacements and directory lifecycle changes.
    if libc.inotify_add_watch(fd, os.fsencode(target), 0xFC8) < 0:
        os.close(fd)
        return None
    return fd


def _wait_refresh_outcome(directory: Path, offer: CanonicalOffer, say: Callable[[str], None]) -> CanonicalMergeOutcome:
    deadline = time.monotonic() + REFRESH_OUTCOME_WAIT_SECONDS
    watch_fd = _open_directory_watch(directory)
    try:
        while True:
            try:
                outcome = read_refresh_outcome(directory, offer)
            except ValueError as error:
                say(f"Mutator's merge outcome could not be read ({error}).")
                return CanonicalMergeOutcome(False, offer.head, str(error))
            if outcome is not None:
                return outcome
            remaining = deadline - time.monotonic()
            if remaining <= 0:
                return CanonicalMergeOutcome(False, offer.head, "timed out waiting for Mutator to finish the merge")
            if watch_fd is not None:
                poller = select.poll()
                poller.register(watch_fd, select.POLLIN)
                try:
                    events = poller.poll(max(1, int(min(1.0, remaining) * 1000)))
                except InterruptedError:
                    events = []
                if events:
                    try:
                        os.read(watch_fd, 65536)
                    except BlockingIOError:
                        pass
                # Re-arm if the target directory appeared after watching an ancestor.
                if directory.is_dir():
                    rearmed = _open_directory_watch(directory)
                    if rearmed is not None:
                        os.close(watch_fd)
                        watch_fd = rearmed
            else:
                # sleep: exempt fallback only when kernel inotify initialization fails
                select.select([], [], [], min(0.2, remaining))
    finally:
        if watch_fd is not None:
            os.close(watch_fd)


def _submit_hand_over(
    root: Path,
    jobs: list[str],
    *,
    clean: bool,
    assets: list[dict],
    export_paths: list[str],
    say: Callable[[str], None],
    announcement: str,
    expand_dependencies: bool = False,
    phase: str = "assembling_runtime",
) -> tuple[int, list[str], dict[str, Path]]:
    if not jobs:
        return 0, [], {}
    say(announcement + ", ".join(jobs) + ".")
    try:
        reply = sds.submit(
            root,
            jobs=jobs,
            dirty=not clean,
            ignore_proofs=True,
            record_proofs=False,
            assets=assets,
            replaceable=False,
            export_paths=export_paths,
            export_dir=root,
            local_only=True,
            keep_going=False,
            expand_dependencies=expand_dependencies,
            root=root,
        )
        req_id = int(reply["id"])
        _report_attempt(root, phase=phase, request_id=req_id)
        outcome = sds.follow_wait(req_id, on_line=say, root=root)
    except sds.SchedulerError as error:
        say(f"The hand-over build could not run through SDScheduler: {error}")
        return ERROR_STATUS, [], {}

    logs: dict[str, Path] = {}
    try:
        final_status = sds.status(req_id, root=root, auto_start=False)
    except sds.SchedulerError:
        final_status = {}
    for entry in final_status.get("jobs") or ():
        eid = str(entry.get("id", ""))
        log_raw = entry.get("local_log") or (entry.get("log") if entry.get("runner", "local") == "local" else None)
        if eid and log_raw:
            logs[eid] = Path(str(log_raw))

    if outcome.state == "passed":
        return 0, list(jobs), logs
    handover_host_unusable = False
    for entry in final_status.get("jobs") or ():
        if entry.get("state") == "failed":
            eid = str(entry.get("id", ""))
            log_path, host_lines = _emit_gate_failure_diagnostics(
                root,
                eid,
                eid,
                req_id=req_id,
                entry=entry,
                log_tail_text=str(entry.get("log_tail") or "") or None,
                dest_dir=None,
                say=say,
            )
            if log_path is not None:
                logs[eid] = log_path
            if host_lines:
                handover_host_unusable = True
                say(host_lines[0])
    if outcome.signal_number is not None:
        return 128 + outcome.signal_number, [], logs
    if outcome.state == "cancelled":
        return 130, [], logs
    if handover_host_unusable or HOST_UNAVAILABLE_STATUS in outcome.failed_exits.values():
        return HOST_UNAVAILABLE_STATUS, [], logs
    return FAILURE_STATUS, [], logs


def _deposit_hand_over_outputs(
    root: Path,
    head: str,
    ran: list[str],
    logs: Mapping[str, Path],
    definitions: Definitions,
    outputs: Path | None,
    fingerprints: Mapping[Path, str],
    check_sources: bool,
    say: Callable[[str], None],
    *,
    with_repositories_tree: bool = True,
) -> int:
    if check_sources:
        changed = _verify_sources(root, head, fingerprints)
        if changed is not None:
            say(f"Build outputs cannot be confirmed: {changed}")
            return FAILURE_STATUS
    if outputs is None:
        return 0
    component_jobs = [jid for jid in ran if runtime_components.is_component(jid)]
    if not component_jobs:
        return 0
    try:
        keys = named_keys(root, component_jobs, head_tree=head, assets=None if with_repositories_tree else [])
    except (PendingError, ModelError, KeyError, OSError) as error:
        say(f"Runtime component keys could not be computed for deposit: {error}")
        return 0
    for jid in component_jobs:
        log_path = logs.get(jid)
        output_dir = log_path.parent if log_path is not None else None
        words = _deposit_component(root, jid, keys.get(jid), head, outputs, output_dir)
        if words:
            say(f"{jid} passed{words}.")
    return 0


def _app_export_paths(root: Path, job_ids: Sequence[str]) -> list[str]:
    """Exact app binary paths to export from SDScheduler workspaces; exporting only final
    executables avoids Cargo's absolute release/deps/*.rlib symlinks (refused by export extraction)
    and prevents concurrent exports from clobbering sibling apps.
    """
    import app_catalog

    identifiers = {
        jid[len(APP_BUILD_PREFIX):]
        for jid in job_ids
        if jid.startswith(APP_BUILD_PREFIX)
    }
    if not identifiers:
        return []
    try:
        apps = app_catalog.load_changed_apps(root, identifiers)
    except (app_catalog.CatalogError, OSError):
        return ["target/seeddesk-app-targets"]
    paths = [app_catalog.app_artifact(Path("target"), app).as_posix() for app in apps]
    return paths if paths else ["target/seeddesk-app-targets"]


def _run_hand_over_sds(
    root: Path,
    plan: Plan,
    hand_over: str,
    say: Callable[[str], None],
    *,
    vm_lab: bool = False,
    repository_apps: tuple[str, ...] = (),
    defer_runtime: bool = False,
    result: Path | None = None,
    already_built: Collection[str] = (),
    outputs: Path | None = None,
    fingerprints: Mapping[Path, str] = (),
    check_sources: bool = False,
) -> tuple[int, list[str]]:
    """Build and export hand_over locally into root. already_built (jobs passed by the gate's
    request, wherever they ran) only decides whether a deferring gate skips building now; actual
    hand-over always runs as a separate local_only request.
    """
    clean = checkout_is_clean(root)
    built_already = set(already_built)
    built_jobs: list[str] = []

    if hand_over == "runtime" or vm_lab:
        staged_target = REPOSITORY_LAB_TARGET if vm_lab else REPOSITORY_PREVIEW_TARGET
        staged = root / "target" / staged_target
        if not (defer_runtime and not vm_lab):
            try:
                if staged.exists():
                    shutil.rmtree(staged)
            except OSError as error:
                say(f"The job gate cannot clear the asset repositories' apps an earlier gate staged: {error}")
                return ERROR_STATUS, built_jobs
            if repository_apps:
                try:
                    repo_jobs = hand_over_jobs(plan.definitions, "apps " + " ".join(repository_apps), root)
                except Exception as error:  # noqa: BLE001
                    say(f"The job gate cannot read the asset repositories' apps it hands over: {error}")
                    return ERROR_STATUS, built_jobs
                repo_assets = sds.asset_entries(root, include_base=False)
                status, ran, logs = _submit_hand_over(
                    root,
                    repo_jobs,
                    clean=clean and _all_inputs_clean(root, repo_assets),
                    assets=repo_assets,
                    export_paths=_app_export_paths(root, repo_jobs),
                    say=say,
                    announcement=("Building the apps of the asset repositories this chat opened, which its VM lab runs: "
                                  if vm_lab else
                                  "Every pending job passed. Building the asset repositories' apps this gate hands "
                                  "over beside its runtime: "),
                    phase="assembling_apps",
                )
                built_jobs.extend(ran)
                if status != 0:
                    return status, built_jobs
                dep_status = _deposit_hand_over_outputs(
                    root, plan.head, ran, logs, plan.definitions, outputs, fingerprints, check_sources, say,
                    with_repositories_tree=True,
                )
                if dep_status != 0:
                    return dep_status, built_jobs
                try:
                    staged_apps = stage_repository_apps(root, list(repository_apps), staged_target=staged_target)
                except Exception as error:  # noqa: BLE001
                    say(f"The asset repositories' {'' if vm_lab else 'changed '}apps could not be handed over: {error}")
                    return FAILURE_STATUS, built_jobs
                if staged_apps and vm_lab:
                    say("The asset repositories' apps " + ", ".join(staged_apps)
                        + " are staged for this diagnostic VM bundle at their worktrees' exact commits.")
                elif staged_apps:
                    say("The asset repositories' changed apps " + ", ".join(staged_apps)
                        + " are staged beside the runtime for this exact commit.")

    if hand_over == "none":
        return 0, built_jobs

    if hand_over == "runtime":
        try:
            own = read_snapshot(CommitTree(root, plan.head) if clean else WorkingTree(root))
            own_definitions = own.definitions
        except (ModelError, OSError) as error:
            say(f"The job gate cannot plan SeedDesk's own runtime: {error}")
            return ERROR_STATUS, built_jobs
        composition = runtime_composition(own_definitions, vm_lab=vm_lab)
        if composition is None:
            if defer_runtime and not vm_lab:
                say("No pending job built every payload this preview needs; deferring hand-over until "
                    "Build preview is pressed.")
                if result is not None:
                    atomic_file.write_text(result, DEFERRED_HAND_OVER + "\n", encoding="utf-8")
                return 0, built_jobs
        if composition is not None:
            needed = hand_over_jobs(own_definitions, "runtime", root, vm_lab=vm_lab)
            has_host_repos = bool(app_location.host_repositories())
            rebuild_for_own: set[str] = set()
            if has_host_repos and not vm_lab:
                for jid in needed:
                    if jid not in built_already:
                        continue
                    own_job = own_definitions.by_id[jid]
                    plan_job = plan.definitions.by_id.get(jid)
                    if (plan_job is None or plan_job.command != own_job.command
                            or plan.definitions.source(jid) != own_definitions.source(jid)
                            or jid == composition):
                        rebuild_for_own.add(jid)
                # A job depending on one whose gate build does not count did not build this runtime either.
                changed = True
                while changed:
                    changed = False
                    for jid in needed:
                        if jid in built_already and jid not in rebuild_for_own:
                            if any(dep in rebuild_for_own for dep in own_definitions.by_id[jid].depends_on):
                                rebuild_for_own.add(jid)
                                changed = True
            unbuilt = [jid for jid in needed if jid not in built_already or jid in rebuild_for_own]
            if defer_runtime and not vm_lab and unbuilt:
                say("No pending job built every payload this preview needs; deferring hand-over until "
                    "Build preview is pressed.")
                if result is not None:
                    atomic_file.write_text(result, DEFERRED_HAND_OVER + "\n", encoding="utf-8")
                return 0, built_jobs
            # What is handed over is installed or run here, so it is always built on this machine, even when the
            # gate's own build of it passed on a gate runner server.
            to_build = list(needed)
            if has_host_repos and to_build:
                say("The runtime this gate hands over is SeedDesk's own: it is built without the asset repositories "
                    "the host named.")
            if to_build:
                export_paths = ["target/release"]
                if vm_lab and composition in (FAULT_RUNTIME_JOB, MUTATOR_FAULT_RUNTIME_JOB):
                    export_paths.append(".artifacts/fault-target/release")
                status, ran, logs = _submit_hand_over(
                    root,
                    to_build,
                    clean=clean,
                    assets=[],
                    export_paths=export_paths,
                    say=say,
                    announcement=("Building what this diagnostic VM bundle needs: " if vm_lab else
                                  "Every pending job passed. Building what this gate hands over: "),
                )
                built_jobs.extend(ran)
                if status != 0:
                    return status, built_jobs
                dep_status = _deposit_hand_over_outputs(
                    root, plan.head, ran, logs, own_definitions, outputs, fingerprints, check_sources, say,
                    with_repositories_tree=False,
                )
                if dep_status != 0:
                    return dep_status, built_jobs
    elif hand_over == "apps" or hand_over.startswith("apps "):
        try:
            app_jobs = hand_over_jobs(plan.definitions, hand_over, root, vm_lab=vm_lab)
        except Exception as error:  # noqa: BLE001
            say(f"The job gate cannot read what it hands over: {error}")
            return ERROR_STATUS, built_jobs
        if defer_runtime and not vm_lab and any(jid not in built_already for jid in app_jobs):
            say("No pending job built every payload this preview needs; deferring hand-over until "
                "Build preview is pressed.")
            if result is not None:
                atomic_file.write_text(result, DEFERRED_HAND_OVER + "\n", encoding="utf-8")
            return 0, built_jobs
        to_build = list(app_jobs)
        if to_build:
            app_assets = sds.asset_entries(root, include_base=False)
            status, ran, logs = _submit_hand_over(
                root,
                to_build,
                clean=clean and _all_inputs_clean(root, app_assets),
                assets=app_assets,
                export_paths=_app_export_paths(root, to_build),
                say=say,
                announcement=("Building what this diagnostic VM bundle needs: " if vm_lab else
                              "Every pending job passed. Building what this gate hands over: "),
                phase="assembling_apps",
            )
            built_jobs.extend(ran)
            if status != 0:
                return status, built_jobs
            dep_status = _deposit_hand_over_outputs(
                root, plan.head, ran, logs, plan.definitions, outputs, fingerprints, check_sources, say,
                with_repositories_tree=True,
            )
            if dep_status != 0:
                return dep_status, built_jobs
        try:
            stage_apps(root, hand_over.split()[1:], plan.head, vm_lab=vm_lab)
        except Exception as error:  # noqa: BLE001
            say(f"The changed applications could not be handed over: {error}")
            return FAILURE_STATUS, built_jobs
        say("The changed applications' payloads and catalogs are staged for this exact commit.")
    else:
        say(f"The job gate cannot hand over unknown target {hand_over!r}.")
        return ERROR_STATUS, built_jobs

    if result is not None:
        atomic_file.write_text(result, hand_over.split()[0] + "\n", encoding="utf-8")
    return 0, built_jobs


def _all_inputs_clean(root: Path, assets: Sequence[Mapping[str, object]]) -> bool:
    if not checkout_is_clean(root):
        return False
    for entry in assets:
        # An entry naming a commit of its clone stands for that commit, never for the clone's working tree.
        if entry.get("commit"):
            continue
        checkout = entry.get("checkout")
        if checkout and not checkout_is_clean(Path(str(checkout))):
            return False
    return True


def _run_source(
    root: Path,
    *,
    hand_over: str | None,
    full_repository: bool,
    say: Callable[[str], None] | None = None,
    host: object = None,
    repository_apps: tuple[str, ...] = (),
    keep_going: bool = False,
    records_directory: Path | None = None,
    vm_keep_going: bool = False,
    job_kind: str | None = None,
    defer_runtime: bool = False,
    hand_over_result: Path | None = None,
    record_proofs: bool = False,
    app_builds: bool = False,
    restart_result: Path | None = None,
    accepts: str | None = None,
) -> int:
    del host
    say = say or (lambda text: print(text, flush=True))
    times = GateTimes()
    times.tree_check = tree_check_seconds()
    began = process_started()
    if began is not None:
        times.steps["process"] = began
    times.mark("planning")

    started_unix_ms = round(time.time() * 1000)
    started_monotonic = time.monotonic()

    diagnostic = full_repository or app_builds
    diagnostic_keep_going = keep_going and diagnostic
    if ((diagnostic_keep_going and hand_over) or (record_proofs and not diagnostic_keep_going)
            or (records_directory is not None and not diagnostic_keep_going)
            or (vm_keep_going and not diagnostic_keep_going)
            or (job_kind is not None and (not full_repository or not diagnostic_keep_going or job_kind not in KINDS))
            or (app_builds and (not diagnostic_keep_going or full_repository or record_proofs
                                or vm_keep_going or hand_over))):
        say("Retained records and diagnostic options require a keep-going diagnostic with no hand-over.")
        return ERROR_STATUS

    if full_repository and keep_going and not checkout_is_clean(root):
        say("The Full Repository keep-going diagnostic requires a clean committed checkout; commit or discard "
            "uncommitted changes first.")
        return ERROR_STATUS

    global _CHECK_COLLECTOR
    previous_collector = _CHECK_COLLECTOR
    collector_attempt = _attempt_identity()
    collector_module = None
    collector_oom_before = None
    restarting = False
    status = ERROR_STATUS
    plan: Plan | None = None
    if collector_attempt and not app_builds:
        try:
            import job_trace
            import check_observation as _check_obs
            if job_trace.valid_attempt(collector_attempt):
                collector_module = _check_obs
                _CHECK_COLLECTOR = _check_obs.Collector()
                collector_oom_before = _check_obs.oom_kills()
                _collect_check_event("start", key="gate", name="gate", kind="setup")
        except ImportError:
            pass
    # A gate begins following nothing: no request of an earlier gate in this process is its own.
    global _GATE_REQUEST
    _GATE_REQUEST = None
    _report_attempt(root, phase="planning")

    def _finish_gate_observation(exit_code: int) -> None:
        global _CHECK_COLLECTOR
        collector = _CHECK_COLLECTOR
        _CHECK_COLLECTOR = previous_collector
        if restarting:
            # The restarted gate opens this same attempt again and goes on reporting it.
            return
        _report_attempt(
            root,
            phase="finished",
            proven_earlier=len(plan.proven) if plan is not None else 0,
            judged_failed=_judged_failed(plan),
            # A gate that never handed its jobs to SDScheduler (it had none, or stopped first) counts them itself.
            not_submitted=(sum(1 for job in plan.jobs if job.state in ("waiting", "not-run", "skipped"))
                           if plan is not None and _GATE_REQUEST is None else 0),
            outcome=_attempt_outcome(exit_code),
        )
        if collector is not None and collector_module is not None and collector_attempt:
            try:
                collector.observe({
                    "event": "finish",
                    "key": "gate",
                    "at": time.monotonic(),
                    "success": exit_code == 0,
                })
                obs_dir = root / ".artifacts/gate-progress" / collector_attempt
                obs_dir.mkdir(parents=True, exist_ok=True)
                scope = "full" if full_repository else "jobs"
                sig = exit_code - 128 if exit_code > 128 else None
                collector_module.write(obs_dir, collector.document(
                    attempt=collector_attempt,
                    scope=scope,
                    exit_status=exit_code,
                    signal=sig,
                    truncated=False,
                    host=collector_module.host_facts(root, collector_oom_before),
                    durations=(exit_code == 0 and sig is None and scope == "full"),
                ))
            except Exception:  # noqa: BLE001 - observation only
                pass

    failed_before = previous_failures()
    pin_asset_repository_clones(root, say)

    try:
        store = None if full_repository else proof_store_directory()
        record_store = proof_store_directory() if (diagnostic_keep_going and record_proofs) else store
        if (app_builds and store is None and not os.environ.get("SEEDDESK_MUTATOR_WORKTREE")
                and not os.environ.get("SEEDDESK_GATE_BASE_OID")):
            common = git(root, "rev-parse", "--path-format=absolute", "--git-common-dir").decode().strip()
            store = Path(common) / "seeddesk/proofs"
        plan = plan_gate(root, full_repository=full_repository, store=store, failed=failed_before,
                         keep_going=diagnostic_keep_going, job_kind=job_kind, record_proofs=record_proofs,
                         app_builds=app_builds, accepts=accepts)
        if (any(job.job.kind == "vm" and "guest unavailable" in plan.host_conditions.get(job.id, "")
                for job in plan.jobs) and prepare_guest_planning_inputs(root, say)):
            plan = plan_gate(root, full_repository=full_repository, store=store, failed=failed_before,
                             keep_going=diagnostic_keep_going, job_kind=job_kind, record_proofs=record_proofs,
                             app_builds=app_builds, accepts=accepts)
    except HostUnusable as error:
        say(f"SeedDesk host unusable: {error}")
        _finish_gate_observation(HOST_UNAVAILABLE_STATUS)
        return HOST_UNAVAILABLE_STATUS
    except (GateError, PendingError, ModelError) as error:
        say(f"The job gate cannot decide which jobs to run: {error}")
        _finish_gate_observation(ERROR_STATUS)
        return ERROR_STATUS
    times.mark("chosen")

    planning_proofs_read = app_builds and checkout_is_clean(root) and store is not None
    operation = "pending-app-builds" if app_builds else "full-repository-keep-going"
    summary_options = dict(operation=operation, planning_proofs_read=planning_proofs_read)
    # SDScheduler records each pass's proof itself; the gate only asks it to and says what it recorded.
    write_proofs = not diagnostic and plan.committed_inputs and plan.keyed and store is not None
    write_sweep_proofs = (diagnostic_keep_going and record_proofs and checkout_is_clean(root)
                          and plan.keyed and record_store is not None)
    if (not plan.committed_inputs and not planning_proofs_read) or not plan.keyed:
        store = None

    try:
        outputs = None if diagnostic or not plan.committed_inputs else component_store.from_environment()
    except component_store.StoreError as error:
        say(f"The job gate cannot use the runtime component store: {error}")
        _finish_gate_observation(ERROR_STATUS)
        return ERROR_STATUS

    say(plan.note)
    import test_capabilities
    if store is not None:
        say("Proofs are read from SDScheduler's proofs.txt for pending selection only; none is written."
            if app_builds else "Proofs are read from and written to SDScheduler's proofs.txt by SDScheduler.")
    elif not full_repository and plan.committed_inputs and plan.keyed:
        say("No proof store was given to this gate: no job counts as proven, and no proof is written.")
    if outputs is not None and plan.keyed:
        say(f"Runtime component outputs are kept in {outputs} for every checkout whose jobs share their keys.")
    say_pending(plan, say)
    if failed_before and plan.jobs:
        first = [job for job in failed_before if job in {item.id for item in plan.jobs}]
        if first:
            say("These failed in this environment's previous gate and run first: " + ", ".join(first) + ".")
    compatibility = clone_compatibility(root, plan.head, plan.repositories, [job.id for job in plan.jobs], store)
    for finding in compatibility.values():
        if finding.before_gate:
            say(finding.line())
    if keep_going and not diagnostic:
        say("KEEP_GOING=1: independent pending jobs continue after failures; any failed job fails the gate. "
            "Passing jobs keep their proofs.")

    if diagnostic_keep_going:
        try:
            if app_builds and records_directory is None:
                import secrets
                records_directory = root / ".artifacts/test-jobs/gate-builds" / f"{time.time_ns()}-{secrets.token_hex(3)}"
            records_directory = prepare_full_repository_records(root, records_directory)
        except OSError as error:
            say(f"The Full Repository diagnostic cannot reserve its record directory: {error}")
            _finish_gate_observation(ERROR_STATUS)
            return ERROR_STATUS
        write_unstarted_summary(plan, records_directory, ERROR_STATUS, "diagnostic interrupted before submission",
                                **summary_options)
        say(f"Independent jobs continue after candidate failures. Every record is kept in {records_directory}.")

    refresh_dir = None if diagnostic else canonical_refresh_path()
    collision_path = None if diagnostic else canonical_collision_path()
    repo_collision_path = None if diagnostic else repository_collision_path()
    refresh_answered = 0
    bad_offer_warned: set[str] = set()
    bad_collision_warned: set[tuple[Path, str]] = set()
    seen_collisions: set[tuple[str | None, str, str]] = set()
    stopped_by: list[dict] = []
    host_conditions: list[str] = []
    collisions: list[CanonicalCollision] = []
    status = ERROR_STATUS

    def handle_refresh(offer: CanonicalOffer, affected: list[str], unkeyable: str | None,
                       stopped_running: list[str], kept_running: list[str] = ()) -> int | None:
        nonlocal refresh_answered, plan, restarting
        if unkeyable is not None:
            say(f"{offer.describe()} moved to {offer.incoming[:12]} and cannot be keyed by this gate "
                f"({unkeyable}); stopping so Mutator can merge it.")
        elif kept_running:
            named = ", ".join(affected[:REFRESH_JOBS_NAMED]) + (
                f" and {len(affected) - REFRESH_JOBS_NAMED} more" if len(affected) > REFRESH_JOBS_NAMED else "")
            say(f"{offer.describe()} moved to {offer.incoming[:12]} and changes {named}; "
                "merging it while unaffected running jobs finish in the background.")
        else:
            named = ", ".join(affected[:REFRESH_JOBS_NAMED]) + (
                f" and {len(affected) - REFRESH_JOBS_NAMED} more" if len(affected) > REFRESH_JOBS_NAMED else "")
            say(f"{offer.describe()} moved to {offer.incoming[:12]} and changes {named}; "
                "stopping running jobs so Mutator can merge it.")
        if stopped_running:
            say("Stopping: " + ", ".join(stopped_running) + ".")
        if kept_running:
            say("Letting the jobs that merge leaves unchanged finish, so their proofs count after it: "
                + ", ".join(kept_running) + ".")
        affected_set = set(affected)
        forecast_proven = len(plan.proven) + sum(
            1 for j in plan.jobs if j.state in ("passed", "proven") and j.job.id not in affected_set
        )
        forecast_pending = sum(
            1 for j in plan.jobs if j.state not in ("passed", "proven") or j.job.id in affected_set
        )
        _emit_gate_progress(
            plan,
            root=root,
            projection=True,
            updating=True,
            reset=True,
            phase="updating_canonical",
            counts={"pending": forecast_pending, "running": 0, "passed": 0,
                    "proven": forecast_proven, "failed": 0},
        )
        say(f"Waiting for Mutator to merge {offer.describe(capitalized=False)} at {offer.incoming[:12]} into this chat.")
        write_refresh_answer(refresh_dir, offer, "merge", affected)
        refresh_answered = offer.sequence
        merge_outcome = _wait_refresh_outcome(refresh_dir, offer, say)
        say_merge_outcome(offer, merge_outcome, plan.head, say)
        if merge_outcome.merged:
            say("Restarting the gate with the merged checkout's scripts in this same attempt. "
                "Every passing proof is kept; the merged tree's checks run before planning again.")
            if restart_result is not None:
                atomic_file.write_text(restart_result, json.dumps({
                    "schema": 1, "started": plan.head, "head": merge_outcome.head,
                    "app_repositories": os.environ.get(app_location.HOST_REPOSITORIES_ENVIRONMENT, ""),
                }) + "\n")
            restarting = True
            return CANONICAL_MERGE_STATUS
        return None

    try:
        while True:
            observe("job_plan", proven_earlier=len(plan.proven))
            for job in plan.jobs:
                observe_planned(job)
            _emit_gate_progress(plan, root=root, projection=True, updating=False, reset=True)

            if not plan.jobs:
                status = 0
                break

            initial_collisions = _check_collision_requests(
                collision_path, repo_collision_path, plan.head, say, bad_collision_warned, seen_collisions
            )
            if initial_collisions:
                for col in initial_collisions:
                    subject = f"this chat's work in {col.repository}" if col.repository else plan.head[:12]
                    say(f"{col.describe()} moved to {col.incoming[:12]} while this gate ran, and {subject} "
                        f"no longer merges into it ({count(col.conflict_count, 'file')} conflicted). No further job starts.")
                collisions.extend(initial_collisions)
                collision_reason = moved_while_gating(collisions)
                for job in plan.jobs:
                    if job.state in ("waiting", "running"):
                        mark_not_run(job, by="gate", source="canonical-collision", reason=collision_reason)
                status = CANONICAL_MOVED_STATUS
                break

            if refresh_dir is not None:
                try:
                    initial_offer = read_canonical_offer(refresh_dir, plan.head)
                except ValueError as error:
                    if str(error) not in bad_offer_warned:
                        bad_offer_warned.add(str(error))
                        say(f"The broker's offer of a canonical that merges cleanly cannot be used: {error}. "
                            "The gate goes on with this commit.")
                    initial_offer = None
                if initial_offer is not None and initial_offer.sequence > refresh_answered:
                    affected, unkeyable = _affected_by_merged_tree(root, initial_offer, plan)
                    if not affected and unkeyable is None:
                        say(f"{initial_offer.describe()} moved to {initial_offer.incoming[:12]} while this gate ran, "
                            f"and it merges cleanly into {plan.head[:12]}. The merge changes none of this gate's "
                            "jobs, so the gate goes on with this commit.")
                        write_refresh_answer(refresh_dir, initial_offer, "unaffected", [])
                        refresh_answered = initial_offer.sequence
                    else:
                        merged_rc = handle_refresh(initial_offer, affected, unkeyable, [])
                        if merged_rc is not None:
                            return merged_rc

            unusable_ids: set[str] = set()
            if plan.host_conditions:
                for job in plan.jobs:
                    if job.state != "waiting":
                        continue
                    cond = plan.host_conditions.get(job.job.id)
                    if cond:
                        job.state = "host-unavailable"
                        job.failure_status = HOST_UNAVAILABLE_STATUS
                        job.message = cond
                        unusable_ids.add(job.job.id)
                        if cond not in host_conditions:
                            host_conditions.append(cond)
                        say(f"NOT JUDGED: {job.id} ({cond})")
                        observe_finished(job, "host-unavailable")
                if unusable_ids:
                    changed_skip = True
                    while changed_skip:
                        changed_skip = False
                        for job in plan.jobs:
                            if job.state == "waiting" and any(dep in unusable_ids for dep in job.job.depends_on):
                                job.state = "skipped"
                                job.message = "skipped because prerequisite is unavailable on this host"
                                unusable_ids.add(job.job.id)
                                observe_finished(job, "skipped")
                                changed_skip = True

            runnable = [job for job in plan.jobs if job.state == "waiting"]
            if not runnable:
                if any(job.state == "failed" for job in plan.jobs):
                    status = FAILURE_STATUS
                elif host_conditions:
                    say(HOST_UNAVAILABLE_PREFIX + "; ".join(host_conditions))
                    status = HOST_UNAVAILABLE_STATUS
                else:
                    status = 0
                break

            clean = checkout_is_clean(root)
            extra_env: dict[str, str] = {}
            submit_jobs: list[str] = [job.job.id for job in runnable]
            submit_specs: list[dict[str, object]] = []
            if vm_keep_going:
                depended_on = {dep for job in runnable for dep in job.job.depends_on}
                vm_jobs = [job for job in runnable if job.job.kind == "vm"]
                if vm_jobs and not any(job.job.id in depended_on for job in vm_jobs):
                    vm_env = {
                        "SEEDDESK_VM_CASE_CHAIN_KEEP_GOING": "1",
                        "SEEDDESK_VM_RETAIN_FAILURES": "1",
                    }
                    for job in runnable:
                        if job.job.id in depended_on:
                            continue
                        spec: dict[str, object] = {"job": job.job.id, "occurrence": job.job.id}
                        if job.job.kind == "vm":
                            spec["env"] = dict(vm_env)
                        submit_specs.append(spec)
                    submit_jobs = []
                elif vm_jobs:
                    extra_env["VM_KEEP_GOING"] = "1"
                    extra_env["SEEDDESK_VM_CASE_CHAIN_KEEP_GOING"] = "1"
                    extra_env["SEEDDESK_VM_RETAIN_FAILURES"] = "1"
            assets = sds.asset_entries(root, include_base=not (diagnostic or not clean))
            any_dirty = not _all_inputs_clean(root, assets)
            # The verification request exports nothing: a gate runner server may run any of its jobs, and what
            # this gate hands over is built afterwards by a separate request on this machine.
            try:
                reply = sds.submit(
                    root,
                    base="" if (diagnostic or not clean or plan.base is None) else plan.base,
                    jobs=submit_jobs,
                    job_specs=submit_specs,
                    dirty=any_dirty,
                    ignore_proofs=bool(diagnostic or not clean or store is None),
                    record_proofs=bool(write_proofs or write_sweep_proofs),
                    extra_env=extra_env or None,
                    assets=assets,
                    replaceable=not diagnostic,
                    keep_going=bool(keep_going or diagnostic_keep_going),
                    expand_dependencies=False,
                    root=root,
                )
            except sds.SchedulerError as error:
                say(f"The job gate cannot submit its jobs to SDScheduler: {error}")
                status = ERROR_STATUS
                for job in plan.jobs:
                    if job.state in ("waiting", "running"):
                        mark_not_run(job, by="gate", source="scheduler-refusal", reason=str(error))
                if diagnostic_keep_going and records_directory is not None:
                    summary = write_unstarted_summary(plan, records_directory, status, str(error), **summary_options)
                    if app_builds:
                        report_app_builds(summary, plan, say)
                        say(f"The app build summary is {summary}. This diagnostic accepts nothing.")
                return status

            times.mark("submitted")
            req_id = int(reply["id"])
            _GATE_REQUEST = req_id
            jobs_by_id = {job.job.id: job for job in plan.jobs}
            log_cache: dict[str, Path] = {}
            starting_emitted = False
            req_queued = reply.get("state") == "waiting"
            if req_queued:
                say(QUEUED_LINE)
            else:
                say(STARTING_LINE)
                starting_emitted = True
            _emit_gate_progress(plan, root=root, request_id=req_id, queued=req_queued)

            # Jobs SDScheduler runs in its own sandboxes deposit their runtime component outputs there themselves.
            sds_sandboxed = sds.supports_feature("proof_store_owner", root=root)
            refresh_triggered: tuple[CanonicalOffer, list[str], str | None, list[str], list[str]] | None = None
            telemetry_observed: set[str] = set()

            def _observe_job_telemetry(job: GateJob, payload: Mapping[str, object] | None) -> None:
                if not payload or job.job.id in telemetry_observed:
                    return
                peak = payload.get("memory_peak_bytes")
                if peak is None:
                    peak = payload.get("ram_peak_bytes")
                io_doc = payload.get("io")
                restored = payload.get("restored")
                vm_runs = payload.get("vm_runs")
                vm_runs_dropped = payload.get("vm_runs_dropped")
                checks = payload.get("checks")
                has_any = (
                    peak is not None or io_doc is not None or restored is not None
                    or bool(vm_runs) or (isinstance(vm_runs_dropped, int) and vm_runs_dropped > 0)
                    or isinstance(checks, dict)
                )
                if not has_any:
                    return
                telemetry_observed.add(job.job.id)
                if isinstance(vm_runs, list):
                    for run_doc in vm_runs:
                        if isinstance(run_doc, dict):
                            observe("job_vm_run", job=job.id, run=run_doc)
                if (peak is not None or io_doc is not None or restored is not None
                        or (isinstance(vm_runs_dropped, int) and vm_runs_dropped > 0)):
                    measured_fields: dict[str, object] = {"job": job.id}
                    if isinstance(peak, int) and not isinstance(peak, bool) and peak > 0:
                        measured_fields["memory_peak_bytes"] = peak
                    if isinstance(io_doc, dict) and io_doc:
                        measured_fields["io"] = io_doc
                    if isinstance(restored, bool):
                        measured_fields["restored"] = restored
                    if isinstance(vm_runs_dropped, int) and not isinstance(vm_runs_dropped, bool) and vm_runs_dropped >= 0:
                        measured_fields["vm_runs_dropped"] = vm_runs_dropped
                    else:
                        measured_fields["vm_runs_dropped"] = 0
                    observe("job_measured", **measured_fields)
                if isinstance(checks, dict) and _CHECK_COLLECTOR is not None:
                    try:
                        _CHECK_COLLECTOR.observe_job_checks(job.id, checks, at=time.monotonic())
                    except Exception:  # noqa: BLE001 - observation only
                        pass

            def record_job_pass(job: GateJob) -> None:
                log_path = job.log_path or _job_log_path_from_status(req_id, job.job.id, root, log_cache)
                if log_path is not None:
                    job.log_path = log_path
                output_dir = log_path.parent if log_path is not None else job.output

                if plan.committed_inputs or (write_sweep_proofs and plan.fingerprints):
                    changed = _verify_sources(root, plan.head, plan.fingerprints, plan.repositories)
                    if changed is not None:
                        job.state = "failed"
                        job.judged_failed = True
                        job.failure_status = FAILURE_STATUS
                        job.message = changed
                        say(f"{job.id} passed, but its sources cannot be confirmed: {changed}")
                        observe_finished(job, "failed")
                        _emit_gate_progress(plan, root=root, request_id=req_id)
                        return

                skips: tuple[dict, ...] = ()
                if output_dir is not None:
                    res = read_result(output_dir)
                    if res is not None:
                        skips = res.capability_skips
                if skips:
                    test_capabilities.report_lines(skips, say)
                    if job.job.id in plan.environments:
                        mismatch = test_capabilities.inconsistent_skips(plan.environments[job.job.id], skips)
                        if mismatch is not None:
                            job.state = "failed"
                            job.judged_failed = True
                            job.failure_status = FAILURE_STATUS
                            job.message = mismatch
                            say(f"FAILED: {job.id}: {mismatch}")
                            observe_finished(job, "failed")
                            _emit_gate_progress(plan, root=root, request_id=req_id)
                            return

                job.state = "passed"
                observe_finished(job, "passed")
                _emit_gate_progress(plan, root=root, request_id=req_id)

                # 3. SDScheduler records the proof of a pass itself, under the key it planned; the gate says whether
                #    it holds one. A live-world check (`skip_hashing`, no build) proves nothing later.
                proof_suffix = ""
                component_key = job.key or plan.keys.get(job.job.id)
                outside_world = job.job.skip_hashing and job.job.kind != "build"
                recorded_key = (component_key if write_proofs else
                                plan.keys.get(job.job.id) if write_sweep_proofs and job.job.kind != "build" else None)
                if recorded_key and not outside_world and recorded_key in proofs_held(root, [recorded_key]):
                    proof_suffix = "; its proof is recorded"

                deposit_words = _deposit_component(
                    root, job.job.id, component_key, plan.head, outputs, output_dir, sandboxed=sds_sandboxed
                )
                say(f"{job.id} passed in {describe_seconds(job.seconds)}{proof_suffix}{deposit_words}.")

            def _handle_job_started(job_id: str, runner: str) -> None:
                times.mark("first_start")
                job = jobs_by_id.get(job_id)
                if job is None or job.state in ("passed", "failed", "host-unavailable", "proven", "skipped"):
                    return
                if job.state == "running" and job.venue == runner:
                    return
                job.state = "running"
                job.venue = runner
                job.started = time.monotonic()
                observe("job_started", job=job.id)
                _emit_gate_progress(plan, root=root, request_id=req_id, queued=False)

            def _handle_job_passed(
                job_id: str,
                seconds: float | None,
                log_path_str: str | None = None,
                telemetry: Mapping[str, object] | None = None,
            ) -> None:
                job = jobs_by_id.get(job_id)
                if job is None or job.state in ("passed", "failed", "host-unavailable"):
                    return
                if seconds is not None:
                    job.seconds = seconds
                elif job.started > 0:
                    job.seconds = max(0.0, time.monotonic() - job.started)
                if log_path_str:
                    job.log_path = Path(log_path_str)
                _observe_job_telemetry(job, telemetry)
                record_job_pass(job)

            emitted_failure_logs: set[str] = set()
            has_job_events = sds.supports_feature("job_events", root=root)

            def _handle_job_failed(
                job_id: str,
                code: int,
                seconds: float | None,
                log_path_str: str | None = None,
                telemetry: Mapping[str, object] | None = None,
            ) -> None:
                job = jobs_by_id.get(job_id)
                if job is None:
                    if job_id not in emitted_failure_logs:
                        emitted_failure_logs.add(job_id)
                        _emit_gate_failure_diagnostics(
                            root,
                            job_id,
                            job_id,
                            req_id=req_id,
                            entry=telemetry,
                            log_tail_text=str(telemetry.get("log_tail") or "") if telemetry else None,
                            dest_dir=records_directory,
                            say=say,
                        )
                    return
                if job.state in ("failed", "host-unavailable"):
                    return
                if seconds is not None:
                    job.seconds = seconds
                elif job.started > 0:
                    job.seconds = max(0.0, time.monotonic() - job.started)
                job.failure_status = code
                job.message = f"{job.id} failed with status {code}"
                if log_path_str:
                    job.log_path = Path(log_path_str)
                _observe_job_telemetry(job, telemetry)
                entry_for_log: dict[str, object] = dict(telemetry) if telemetry else {}
                if log_path_str and not entry_for_log.get("local_log") and not entry_for_log.get("log"):
                    entry_for_log["log"] = log_path_str
                if not entry_for_log.get("local_log") and not entry_for_log.get("log"):
                    cached_log = job.log_path or _job_log_path_from_status(req_id, job.job.id, root, log_cache)
                    if cached_log is not None:
                        entry_for_log["log"] = str(cached_log)
                emitted_failure_logs.add(job.job.id)
                mat_path, host_lines = _emit_gate_failure_diagnostics(
                    root,
                    job.id,
                    job.job.id,
                    req_id=req_id,
                    entry=entry_for_log,
                    log_tail_text=str(telemetry.get("log_tail") or "") if telemetry else None,
                    dest_dir=records_directory,
                    say=say,
                )
                if mat_path is not None:
                    job.log_path = mat_path
                    if records_directory is not None:
                        job.output = records_directory / job.job.id
                if code == HOST_UNAVAILABLE_STATUS or host_lines:
                    job.state = "host-unavailable"
                    job.failure_status = HOST_UNAVAILABLE_STATUS
                    cond = (host_lines[0].removeprefix(HOST_UNAVAILABLE_PREFIX)
                            if host_lines else f"{job.id} exited with status {code}")
                    if cond not in host_conditions:
                        host_conditions.append(cond)
                    say(f"NOT JUDGED: {job.id} ({cond})")
                    observe_finished(job, "host-unavailable")
                else:
                    job.state = "failed"
                    say(f"FAILED: {job.id} failed with status {code}.")
                    for repo_name, gated_repo in plan.repositories.items():
                        if job.job.id in gated_repo.jobs and repo_name in compatibility:
                            say(compatibility[repo_name].failure_line())
                    observe_finished(job, "failed")
                _emit_gate_progress(plan, root=root, request_id=req_id)

            def _handle_job_blocked(job_id: str, reason: str, *, settled: bool = False) -> None:
                job = jobs_by_id.get(job_id)
                if job is None or job.state in ("passed", "failed", "host-unavailable", "proven", "skipped"):
                    return
                if settled:
                    job.state = "proven"
                    observe_finished(job, "proven")
                else:
                    job.state = "skipped"
                    job.message = reason
                    observe_finished(job, "skipped")
                _emit_gate_progress(plan, root=root, request_id=req_id)

            def _handle_job_lost(job_id: str, *, requeued: bool) -> None:
                job = jobs_by_id.get(job_id)
                if job is None or job.state != "running":
                    return
                if requeued:
                    job.state = "waiting"
                    job.started = 0.0
                    _emit_gate_progress(plan, root=root, request_id=req_id)

            def on_event(msg: dict) -> None:
                if msg.get("extra"):
                    return
                kind = msg.get("event")
                job_id = str(msg.get("job") or "")
                if not job_id:
                    return
                if kind == "job_started":
                    _handle_job_started(job_id, str(msg.get("runner") or "local"))
                elif kind == "job_finished":
                    state_str = str(msg.get("state") or "")
                    runner = str(msg.get("runner") or "local")
                    log_raw = msg.get("local_log") or (msg.get("log") if runner == "local" else None)
                    secs = msg.get("seconds")
                    secs_val = float(secs) if isinstance(secs, (int, float)) else None
                    if state_str == "passed":
                        _handle_job_passed(job_id, secs_val, str(log_raw) if log_raw else None, telemetry=msg)
                    elif state_str == "failed":
                        if (
                            (refresh_triggered is not None or bool(collisions))
                            and str(msg.get("error") or "") == "Unit stopped on cancellation"
                        ):
                            return
                        raw_exit = msg.get("exit")
                        code = int(raw_exit) if isinstance(raw_exit, int) and not isinstance(raw_exit, bool) else 1
                        _handle_job_failed(job_id, code, secs_val, str(log_raw) if log_raw else None, telemetry=msg)
                elif kind == "job_blocked":
                    _handle_job_blocked(
                        job_id,
                        str(msg.get("reason") or "blocked"),
                        settled=bool(msg.get("settled", False)),
                    )
                elif kind == "job_lost":
                    _handle_job_lost(job_id, requeued=bool(msg.get("requeued", True)))

            def on_line(line: str) -> None:
                nonlocal starting_emitted
                say(line)
                if not starting_emitted and (line.startswith("Starting ") or "is active:" in line):
                    say(STARTING_LINE)
                    starting_emitted = True
                if has_job_events:
                    return
                m_start = sds._STARTING_RE.match(line)
                if m_start:
                    _handle_job_started(m_start.group(1), m_start.group(2))
                    return
                m_fin = sds._FINISHED_RE.match(line)
                if m_fin:
                    _handle_job_passed(m_fin.group(1), float(m_fin.group(2)))
                    return
                m_fail = sds._FAILED_EXIT_RE.match(line)
                if m_fail:
                    secs_val = float(m_fail.group(3)) if m_fail.group(3) is not None else None
                    _handle_job_failed(m_fail.group(1), int(m_fail.group(2)), secs_val)
                    return
                m_block = sds._BLOCKED_RE.match(line)
                if m_block:
                    _handle_job_blocked(m_block.group(1), m_block.group(2))
                    return
                if line.startswith("Lost ") and "; it will run again" in line:
                    parts = line.split()
                    if len(parts) >= 2:
                        _handle_job_lost(parts[1], requeued=True)

            def on_poll() -> bool:
                nonlocal refresh_answered, refresh_triggered
                new_collisions = _check_collision_requests(
                    collision_path, repo_collision_path, plan.head, say, bad_collision_warned, seen_collisions
                )
                if new_collisions:
                    collisions.extend(new_collisions)
                    cancel_whole = False
                    for col in new_collisions:
                        subject = f"this chat's work in {col.repository}" if col.repository else plan.head[:12]
                        say(f"{col.describe()} moved to {col.incoming[:12]} while this gate ran, and {subject} "
                            f"no longer merges into it ({count(col.conflict_count, 'file')} conflicted). "
                            "No further job starts.")
                        running_ids = [j.job.id for j in plan.jobs if j.state == "running"]
                        affected = set(_affected_by_collision(root, col, plan, running_ids))
                        stopping = [jid for jid in running_ids if jid in affected]
                        keeping = [jid for jid in running_ids if jid not in affected]
                        if stopping:
                            say("Stopping the jobs that merge changes: " + ", ".join(stopping) + ".")
                        if keeping:
                            say("Letting the jobs that merge leaves unchanged finish, so their proofs count after it: "
                                + ", ".join(keeping) + ".")
                        if hasattr(sds, "stop_jobs"):
                            try:
                                sds.stop_jobs(req_id, stopping, stop_admission=True, root=root)
                            except sds.SchedulerError:
                                cancel_whole = True
                        else:
                            cancel_whole = True
                    return cancel_whole
                if refresh_dir is not None:
                    try:
                        offer = read_canonical_offer(refresh_dir, plan.head)
                    except ValueError as error:
                        if str(error) not in bad_offer_warned:
                            bad_offer_warned.add(str(error))
                            say(f"The broker's offer of a canonical that merges cleanly cannot be used: {error}. "
                                "The gate goes on with this commit.")
                        offer = None
                    if offer is not None and offer.sequence > refresh_answered:
                        affected, unkeyable = _affected_by_merged_tree(root, offer, plan)
                        if not affected and unkeyable is None:
                            say(f"{offer.describe()} moved to {offer.incoming[:12]} while this gate ran, and it "
                                f"merges cleanly into {plan.head[:12]}. The merge changes none of this gate's jobs, "
                                "so the gate goes on with this commit.")
                            write_refresh_answer(refresh_dir, offer, "unaffected", [])
                            refresh_answered = offer.sequence
                        else:
                            running_ids = [j.job.id for j in plan.jobs if j.state == "running"]
                            affected_set = set(affected)
                            stopping = running_ids if unkeyable is not None else [
                                jid for jid in running_ids if jid in affected_set
                            ]
                            keeping = [] if unkeyable is not None else [
                                jid for jid in running_ids if jid not in affected_set
                            ]
                            if keeping and write_proofs:
                                try:
                                    sds.stop_jobs(req_id, stopping, stop_admission=True, root=root)
                                except sds.SchedulerError:
                                    refresh_triggered = (offer, affected, unkeyable, running_ids, [])
                                    return True
                                refresh_triggered = (offer, affected, unkeyable, stopping, keeping)
                                return "detach"
                            refresh_triggered = (offer, affected, unkeyable, running_ids, [])
                            return True
                return False

            try:
                outcome = sds.follow_wait(req_id, on_line=on_line, on_event=on_event, on_poll=on_poll, root=root)
            except sds.SchedulerError as error:
                say(f"Lost connection to SDScheduler while waiting for the gate: {error}")
                status = ERROR_STATUS
                break

            if outcome.state == "detached" and refresh_triggered is not None and refresh_dir is not None:
                offer, affected, unkeyable, stopped_running, kept_running = refresh_triggered
                merged_rc = handle_refresh(offer, affected, unkeyable, stopped_running, kept_running)
                if merged_rc is not None:
                    return merged_rc
                # The new plan follows no request until it submits its own.
                _GATE_REQUEST = None
                try:
                    plan = plan_gate(root, full_repository=False, store=store, failed=failed_before)
                except HostUnusable as error:
                    say(f"SeedDesk host unusable: {error}")
                    status = HOST_UNAVAILABLE_STATUS
                    break
                except (GateError, PendingError, ModelError) as error:
                    say(f"The job gate cannot decide which jobs to run after the merge: {error}")
                    status = ERROR_STATUS
                    break
                continue

            status_ok = True
            try:
                final_status = sds.status(req_id, root=root, auto_start=False)
            except sds.SchedulerError:
                final_status = {}
                status_ok = False

            gate_cancelled = (
                refresh_triggered is not None
                or bool(collisions)
                or outcome.signal_number is not None
                or outcome.cancelled_by_poll
            )
            status_entries = {str(entry.get("id")): entry for entry in (final_status.get("jobs") or ())}
            for job in plan.jobs:
                entry = status_entries.get(job.job.id)
                if entry is not None:
                    raw_state = str(entry.get("state", ""))
                    if (
                        gate_cancelled
                        and raw_state == "failed"
                        and str(entry.get("error") or "") == "Unit stopped on cancellation"
                    ):
                        continue
                    job.venue = str(entry.get("runner") or job.venue)
                    if records_directory is not None:
                        copied = _copy_job_log(
                            entry, records_directory, job.job.id, req_id=req_id, root=root
                        )
                        if copied is None and raw_state == "failed":
                            copied = sds.materialize_failed_log(
                                root, job.job.id, req_id=req_id, entry=entry, dest_dir=records_directory
                            )
                        if copied is not None:
                            job.output = records_directory / job.job.id
                            job.log_path = copied
                    else:
                        if raw_state == "failed":
                            if job.log_path is None or not job.log_path.is_file():
                                job.log_path = sds.materialize_failed_log(
                                    root, job.job.id, req_id=req_id, entry=entry
                                )
                        else:
                            log_raw = entry.get("local_log") or (
                                entry.get("log") if entry.get("runner", "local") == "local" else None)
                            if log_raw:
                                job.log_path = Path(str(log_raw))
                    _observe_job_telemetry(job, entry)
                    if raw_state == "passed" and job.state not in ("passed", "failed"):
                        record_job_pass(job)
                    elif raw_state == "failed" and job.state not in ("failed", "host-unavailable"):
                        raw_exit = entry.get("exit")
                        code = (raw_exit if (isinstance(raw_exit, int) and not isinstance(raw_exit, bool))
                                else outcome.failed_exits.get(job.job.id, 1))
                        job.failure_status = code
                        if code == HOST_UNAVAILABLE_STATUS:
                            job.state = "host-unavailable"
                            cond = f"{job.id} reported host unusable"
                            if cond not in host_conditions:
                                host_conditions.append(cond)
                        else:
                            job.state = "failed"
                        observe_finished(job, job.state)
                    elif raw_state == "blocked" and job.state == "waiting":
                        job.state = "skipped"
                        job.message = outcome.blocked_reasons.get(job.job.id, "blocked by failed dependency")
                        observe_finished(job, "skipped")
                elif status_ok and outcome.state == "passed" and job.state == "waiting":
                    # SDScheduler skipped this job because its own proof store already proved it.
                    if plan.committed_inputs or (write_sweep_proofs and plan.fingerprints):
                        changed = _verify_sources(root, plan.head, plan.fingerprints, plan.repositories)
                        if changed is not None:
                            job.state = "failed"
                            job.failure_status = FAILURE_STATUS
                            job.message = changed
                            say(f"{job.id} was proven, but its sources cannot be confirmed: {changed}")
                            observe_finished(job, "failed")
                            continue
                    job.state = "proven"
                    observe_finished(job, "proven")

            import host_storage

            # Emit diagnostics for any failed jobs not yet printed live (including
            # SDScheduler-expanded dependencies outside plan.jobs, and failures that
            # completed before a signal, canonical refresh, or collision).
            for job in plan.jobs:
                if job.state == "failed":
                    entry = status_entries.get(job.job.id)
                    if job.job.id not in emitted_failure_logs:
                        emitted_failure_logs.add(job.job.id)
                        mat_path, host_lines = _emit_gate_failure_diagnostics(
                            root,
                            job.id,
                            job.job.id,
                            req_id=req_id,
                            entry=entry,
                            log_tail_text=str(entry.get("log_tail") or "") if entry else None,
                            dest_dir=records_directory,
                            say=say,
                        )
                        if mat_path is not None:
                            job.log_path = mat_path
                        if host_lines:
                            job.state = "host-unavailable"
                            job.failure_status = HOST_UNAVAILABLE_STATUS
                            cond = host_lines[0].removeprefix(HOST_UNAVAILABLE_PREFIX)
                            if cond not in host_conditions:
                                host_conditions.append(cond)
                            continue
                        for repo_name, gated_repo in plan.repositories.items():
                            if job.job.id in gated_repo.jobs and repo_name in compatibility:
                                say(compatibility[repo_name].failure_line())
                    exhausted = host_storage.exhausted_filesystem([root, root / "target"])
                    if exhausted is not None:
                        job.state = "host-unavailable"
                        job.failure_status = HOST_UNAVAILABLE_STATUS
                        if exhausted not in host_conditions:
                            host_conditions.append(exhausted)
                        continue
            for eid, entry in status_entries.items():
                if (
                    gate_cancelled
                    and str(entry.get("error") or "") == "Unit stopped on cancellation"
                ):
                    continue
                if entry.get("state") == "failed" and eid not in emitted_failure_logs:
                    emitted_failure_logs.add(eid)
                    _emit_gate_failure_diagnostics(
                        root,
                        eid,
                        eid,
                        req_id=req_id,
                        entry=entry,
                        log_tail_text=str(entry.get("log_tail") or "") or None,
                        dest_dir=records_directory,
                        say=say,
                    )

            if outcome.signal_number is not None:
                status = 128 + outcome.signal_number
                stopped_by.append({"by": "gate", "source": "signal",
                                   "reason": f"interrupted by signal {outcome.signal_number}"})
                break

            if refresh_triggered is not None and refresh_dir is not None:
                offer, affected, unkeyable, stopped_running, kept_running = refresh_triggered
                merged_rc = handle_refresh(offer, affected, unkeyable, stopped_running, kept_running)
                if merged_rc is not None:
                    return merged_rc
                # The new plan follows no request until it submits its own.
                _GATE_REQUEST = None
                try:
                    plan = plan_gate(root, full_repository=False, store=store, failed=failed_before)
                except HostUnusable as error:
                    say(f"SeedDesk host unusable: {error}")
                    status = HOST_UNAVAILABLE_STATUS
                    break
                except (GateError, PendingError, ModelError) as error:
                    say(f"The job gate cannot decide which jobs to run after the merge: {error}")
                    status = ERROR_STATUS
                    break
                say(plan.note)
                say_pending(plan, say)
                continue

            if collisions:
                collision_reason = moved_while_gating(collisions)
                for job in plan.jobs:
                    if job.state in ("waiting", "running"):
                        mark_not_run(job, by="gate", source="canonical-collision", reason=collision_reason)
                status = CANONICAL_MOVED_STATUS
                break

            any_failed = any(job.state == "failed" for job in plan.jobs)
            for job in plan.jobs:
                if job.state == "waiting":
                    mark_not_run(
                        job,
                        by="gate",
                        source="earlier-failure" if any_failed else "stopped",
                        reason="an earlier job failed" if any_failed else "the gate stopped",
                    )
            _emit_gate_progress(plan, root=root, request_id=None, queued=False)

            if any_failed:
                status = FAILURE_STATUS
            elif outcome.state == "cancelled":
                status = 130
            elif host_conditions:
                say(HOST_UNAVAILABLE_PREFIX + "; ".join(host_conditions))
                status = HOST_UNAVAILABLE_STATUS
            elif outcome.state == "passed":
                status = 0
            else:
                status = FAILURE_STATUS
            break

        if status == 0 and hand_over:
            _emit_gate_progress(plan, root=root, phase="hand_over", request_id=None, queued=False)
            status, _built = _run_hand_over_sds(
                root,
                plan,
                hand_over,
                say,
                repository_apps=repository_apps,
                defer_runtime=defer_runtime,
                result=hand_over_result,
                already_built={j.job.id for j in plan.jobs if j.state == "passed"},
            )
    finally:
        _finish_gate_observation(status)
        times.say(say)
        if diagnostic_keep_going and records_directory is not None:
            for job in plan.jobs:
                if job.state in ("waiting", "running"):
                    mark_not_run(
                        job,
                        by="gate",
                        source="incomplete-diagnostic",
                        reason="the diagnostic ended before it decided this job",
                    )
            summary = _write_diagnostic_summary(
                plan,
                records_directory,
                status,
                operation=operation,
                planning_proofs_read=planning_proofs_read,
                started_unix_ms=started_unix_ms,
                started_monotonic=started_monotonic,
                host_condition=(HOST_UNAVAILABLE_PREFIX + "; ".join(host_conditions)) if host_conditions else None,
                stopped_by=stopped_by,
                vm_keep_going=vm_keep_going,
            )
            if app_builds:
                report_app_builds(summary, plan, say)
            label = "app build" if app_builds else "Full Repository"
            say(f"The {label} summary is {summary}. This diagnostic accepts nothing.")

    if diagnostic_keep_going:
        return status

    failed = [job.id for job in plan.jobs if job.state == "failed"]
    if not full_repository and status < 128 and status != CANONICAL_MOVED_STATUS:
        record_environment(failed, plan.head)

    if status == 0:
        passed = sum(1 for job in plan.jobs if job.state == "passed")
        proven = sum(1 for job in plan.jobs if job.state == "proven")
        if not plan.jobs:
            say("Nothing is pending: every job this change reaches was proven earlier, "
                "so this exact commit is accepted without running one.")
        else:
            say(f"All {len(plan.jobs)} pending jobs passed"
                + (f" ({proven} of them in other gates while this one waited)" if proven else "")
                + f"; {passed} ran here.")
        if write_proofs:
            record_accepted_repositories(plan.head, plan.repositories, say, root=root)
    elif status == CANONICAL_MOVED_STATUS:
        passed = sum(1 for job in plan.jobs if job.state == "passed")
        not_run = sum(1 for job in plan.jobs if job.state == "not-run")
        say(f"The job gate stopped early: {moved_while_gating(collisions)}. "
            + (f"{count(passed, 'job')} passed here and {'keeps its proof' if passed == 1 else 'keep their proofs'}; "
               if passed else "")
            + f"{count(not_run, 'job')} did not finish and {'stays' if not_run == 1 else 'stay'} pending.")
    elif status == FAILURE_STATUS:
        not_run = [job.id for job in plan.jobs if job.state == "not-run"]
        say(f"The job gate failed: {', '.join(failed) or 'a job'} failed"
            + (f"; {count(len(not_run), 'job')} did not start and {'stays' if len(not_run) == 1 else 'stay'} "
               "pending" if not_run else "") + ".")
    if keep_going or len(failed) > 1:
        report_failed_jobs(plan.jobs, say)
    return status


@wraps(_run_source)
def run(root: Path, *, hand_over: str | None, full_repository: bool, tree_check: bool = False,
        tree_check_store: Path | None = None, **options) -> int:
    if full_repository and tree_check:
        check = TreeCheck(root, store=tree_check_store)
        try:
            check.passed()
        except TreeCheckFailed:
            return 1
        finally:
            check.end()
    return _run_source(root, hand_over=hand_over, full_repository=full_repository, **options)


def build(root: Path, *, hand_over: str, say: Callable[[str], None] | None = None,
          host: object = None, preview: bool = False) -> int:
    del host
    say = say or (lambda text: print(text, flush=True))
    if not checkout_is_clean(root):
        say(("A preview" if preview else "A diagnostic VM bundle")
            + " describes an exact clean commit; commit the intended work first.")
        return ERROR_STATUS
    pin_asset_repository_clones(root, say)
    try:
        fingerprints = capture_source_fingerprints(root)
        head = head_commit(root)
        snapshot = read_snapshot(with_repositories(root, CommitTree(root, head)))
        definitions = snapshot.definitions
        outputs = component_store.from_environment()
    except (PendingError, ModelError, GateError, OSError, component_store.StoreError) as error:
        say(f"The {'preview' if preview else 'VM bundle'} build cannot decide what to build: {error}")
        return ERROR_STATUS
    if outputs is not None:
        say(f"Runtime components are taken from and kept in {outputs} by their job keys at {head[:12]}.")
    else:
        say("No runtime component store was given to this build: every component it needs builds here.")

    plan = Plan(head, None, definitions, [], (), None, "", fingerprints=fingerprints)
    repository_apps = tuple(os.environ.pop(
        REPOSITORY_APPS_ENVIRONMENT if preview else LAB_REPOSITORY_APPS_ENVIRONMENT, "").split())
    status, built = _run_hand_over_sds(
        root,
        plan,
        hand_over,
        say,
        vm_lab=not preview,
        repository_apps=repository_apps,
        outputs=outputs,
        fingerprints=fingerprints,
        check_sources=True,
    )
    if status == 0:
        say(f"Everything this {'preview' if preview else 'diagnostic VM bundle'} needs is in place "
            f"({count(len(built), 'build job')} ran); nothing was tested and nothing more is accepted.")
    return status


def read_restart_result(root: Path, path: Path) -> str:
    try:
        document = json.loads(path.read_bytes())
    except (OSError, ValueError) as error:
        raise GateError(f"the gate's restart receipt cannot be read: {error}") from error
    if not (isinstance(document, dict) and document.get("schema") == 1
            and _is_commit_id(document.get("started")) and _is_commit_id(document.get("head"))
            and isinstance(document.get("app_repositories"), str)):
        raise GateError("the gate's restart receipt does not name its source and pinned inputs")
    head = document["head"]
    reason = why_not_the_merge_gone_on_with(root, canonical_refresh_path(), document["started"], head)
    if reason is not None or head_commit(root) != head or not checkout_is_clean(root):
        raise GateError("the gate cannot restart on the broker's exact clean merge: "
                        + (reason or "the checkout changed after the merge"))
    repositories = document["app_repositories"]
    if repositories:
        app_location.host_repositories({app_location.HOST_REPOSITORIES_ENVIRONMENT: repositories})
    return repositories


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    preparer = commands.add_parser("prepare-guest-inputs", help="prepare authenticated guest metadata")
    preparer.add_argument("--root", type=Path, required=True)
    app_builder = commands.add_parser("app-builds", help="diagnose pending app/shared Rust builds and Clippy; "
                                                       "continue after failures, no acceptance or proofs")
    app_builder.add_argument("--root", type=Path, required=True)
    app_builder.add_argument("--records-directory", type=Path,
                             help="a new directory for per-job logs and summary.json")
    runner = commands.add_parser("run", help="run the job gate")
    runner.add_argument("--root", type=Path, required=True)
    runner.add_argument("--hand-over", default="",
                        help='"runtime", or "apps ID ...": what this gate builds for its caller once it passed')
    runner.add_argument("--full-repository", action="store_true")
    runner.add_argument("--tree-check", action="store_true",
                        help="run the tree check before planning the Full Repository diagnostic")
    runner.add_argument("--tree-check-store", type=Path,
                        help="with --tree-check: the proof store whose kept passes the tree check takes and keeps")
    runner.add_argument("--vm-keep-going", action="store_true",
                        help="Full Repository keep-going diagnostic only: continue independent VM cases in fresh guests")
    runner.add_argument("--keep-going", action="store_true",
                        help="continue independent pending jobs after failures; the gate still fails")
    runner.add_argument("--records-directory", type=Path,
                        help="Full Repository keep-going diagnostic only: a new directory retaining every run and summary.json")
    runner.add_argument("--record-proofs", action="store_true",
                        help="Full Repository keep-going diagnostic only: write the proof of every job that passed at a clean commit, "
                             "reading none")
    runner.add_argument("--job-kind", choices=KINDS,
                        help="keep-going diagnostic only: run this kind and its dependency closure")
    runner.add_argument("--defer-runtime", action="store_true",
                        help="with --hand-over runtime: hand the runtime over only where a pending job built it")
    runner.add_argument("--hand-over-result", type=Path,
                        help='where to write what was handed over: "runtime", "deferred" or "apps"')
    runner.add_argument("--restart-result", type=Path,
                        help="shell continuation receipt after an authorized mid-gate merge")
    runner.add_argument("--accepts-commit",
                        help="a linked worktree's make check: gate only this clean commit")
    restarter = commands.add_parser("restart", help="validate a merge continuation and name its pinned app inputs")
    restarter.add_argument("--root", type=Path, required=True)
    restarter.add_argument("--result", type=Path, required=True)
    builder = commands.add_parser("build", help="build what a diagnostic VM bundle or a preview needs; no test, no proof")
    builder.add_argument("--root", type=Path, required=True)
    builder.add_argument("--hand-over", required=True,
                         help='"runtime", "apps ID ...", or "none"')
    builder.add_argument("--preview", action="store_true",
                         help="the release runtime a gate deferred, for Try this version: no fault executables")
    merged = commands.add_parser("merged", help="whether HEAD is the merge a chat's gate went on with")
    merged.add_argument("--root", type=Path, required=True)
    merged.add_argument("--started", required=True, help="the commit the gate started with")
    merged.add_argument("--head", required=True, help="the commit the checkout stands on now")
    arguments = parser.parse_args(argv)
    if arguments.command == "prepare-guest-inputs":
        return run_guest_input_preparation(arguments.root.resolve())
    if arguments.command == "restart":
        try:
            print(read_restart_result(arguments.root.resolve(), arguments.result))
        except (GateError, PendingError, ModelError, app_location.HostInputError) as error:
            print(f"The gate cannot restart after its merge: {error}", file=sys.stderr)
            return ERROR_STATUS
        return 0
    if arguments.command == "app-builds":
        return run(arguments.root.resolve(), hand_over=None, full_repository=False, keep_going=True,
                   app_builds=True, records_directory=arguments.records_directory)
    if arguments.command == "merged":
        reason = why_not_the_merge_gone_on_with(arguments.root.resolve(), canonical_refresh_path(),
                                                arguments.started, arguments.head)
        if reason is not None:
            print(f"This chat moved from {arguments.started[:12]} to {arguments.head[:12]} while its gate ran, "
                  f"and that is not a merge the gate went on with: {reason}.", file=sys.stderr)
            return 1
        print(f"Mutator merged into this chat while its gate ran, and the gate went on with that merge: "
              f"{arguments.head[:12]} is the commit accepted.")
        return 0
    if arguments.command == "build":
        if arguments.preview and not (arguments.hand_over in ("runtime", "apps") or arguments.hand_over.startswith("apps ")):
            parser.error("a preview build builds the runtime or applications the gate deferred")
        return build(arguments.root.resolve(), hand_over=arguments.hand_over, preview=arguments.preview)
    if arguments.defer_runtime and not (arguments.hand_over in ("runtime", "apps") or arguments.hand_over.startswith("apps ")):
        parser.error("--defer-runtime defers the runtime or application hand-over")
    if arguments.full_repository and arguments.hand_over:
        parser.error("the Full Repository diagnostic hands nothing over")
    if arguments.tree_check and not arguments.full_repository:
        parser.error("--tree-check requires --full-repository")
    if arguments.tree_check_store is not None and not (arguments.tree_check and arguments.tree_check_store.is_absolute()):
        parser.error("--tree-check-store names the proof store by an absolute path, for --tree-check")
    if arguments.vm_keep_going and not (arguments.full_repository and arguments.keep_going):
        parser.error("--vm-keep-going requires --full-repository --keep-going")
    if arguments.records_directory is not None and not (arguments.full_repository and arguments.keep_going):
        parser.error("--records-directory requires --full-repository --keep-going")
    if arguments.job_kind is not None and not (arguments.full_repository and arguments.keep_going):
        parser.error("--job-kind requires --full-repository --keep-going")
    if arguments.record_proofs and not (arguments.full_repository and arguments.keep_going):
        parser.error("--record-proofs requires --full-repository --keep-going")
    if arguments.accepts_commit is not None and arguments.full_repository:
        parser.error("--accepts-commit names the commit an acceptance gate gates; a diagnostic gates none")
    repository_apps = tuple(os.environ.pop(REPOSITORY_APPS_ENVIRONMENT, "").split())
    return run(arguments.root.resolve(), hand_over=arguments.hand_over or None,
               full_repository=arguments.full_repository, repository_apps=repository_apps,
               keep_going=arguments.keep_going, records_directory=arguments.records_directory,
               vm_keep_going=arguments.vm_keep_going, job_kind=arguments.job_kind,
               defer_runtime=arguments.defer_runtime, hand_over_result=arguments.hand_over_result,
               record_proofs=arguments.record_proofs, restart_result=arguments.restart_result,
               tree_check=arguments.tree_check, tree_check_store=arguments.tree_check_store,
               **({"accepts": arguments.accepts_commit} if arguments.accepts_commit is not None else {}))


if __name__ == "__main__":
    raise SystemExit(command_main(main))
