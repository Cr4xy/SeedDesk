#!/usr/bin/env python3
"""Run one Test Job: its command, its own directories, and its verdict.

A job's command is bash, run from the top-level directory of the checkout
being gated. Each run gets a scratch directory of its own, named in
`SEEDDESK_JOB_SCRATCH_DIRECTORY` and removed afterwards, and an output
directory of its own below `.artifacts/test-jobs/runs/<job>/`, which keeps the
run's log, its result and the gate-progress trace its tests left. The job's
command keeps the `TMPDIR` it was given. The Python runner gives each test a
temporary directory of its own directly below the scratch directory, and
several tests size Unix socket paths against theirs, so the scratch
directory's name is kept as short as a unique name can be. Only build jobs
write the shared build tree; every other job reads what they built.

A `tests` or `vm` job that executed no test or case fails, so a mistyped
filter can never pass and have its proof shared. The count comes from the
gate-progress observers that already see every Rust test, Python test and VM
case finish: the runner hands each run a trace directory of its own and reads
the checks it recorded.

When a gate observes itself (`scripts/job_trace.py`), each run also
appears in that gate's trace as one node named for its job, with every check
the job ran below it, so the gate's live estimate, its failed-check count and
the check history see the job's tests exactly as they saw a lane's. The run
keeps its own trace for counting; the lines are copied into the gate's.

A VM job's harness appends one line per guest it booted to `vm-runs.jsonl`
in the run's output directory (`OUTPUT_ENVIRONMENT`): what the guest wrote to
each drive, from QEMU's own counters. The runner keeps those lines, bounded
and reduced to names and counters (`check_observation.normalize_vm_run`), in
the run's result, so the gate hands them on to the check history beside the
job's duration. Observation only: the lines never change a verdict.

The runner never reads or writes the proof store here, and no job it starts
inherits the store's location, so nothing a job runs can plant a proof.

    test_job_runner.py run-one --root ROOT --job-file FILE --output DIR [--forward-trace DIR]
                               [--cap-seconds SECONDS]

runs one job in a process of its own, which is how a gate and the flake hunt
run several at once (`scripts/sdscheduler_client.py`): its verdict is
`DIR/result.json` and its exit status. A cap stops the command once it has
run that long, and the verdict says so.
"""

from __future__ import annotations

import argparse
from contextlib import contextmanager, ExitStack, suppress
from collections.abc import Callable, Mapping, Sequence
from dataclasses import dataclass
from datetime import datetime, timezone
import json
import os
from pathlib import Path
import resource
import secrets
import shutil
import stat
import subprocess
import sys
import tempfile
import time

SCRIPTS = Path(__file__).resolve().parent
if os.fspath(SCRIPTS) not in sys.path:
    sys.path.insert(0, os.fspath(SCRIPTS))

import diagnostic_app_failures  # noqa: E402
import app_location  # noqa: E402
from process_scope import Execution, ExecutionDeadline, command_main, supervise  # noqa: E402
from test_job_model import EXECUTING_KINDS, KINDS, Definitions, Job  # noqa: E402
import test_job_model  # noqa: E402
from gate_plan import STORE_ENVIRONMENT  # noqa: E402
from component_store import STORE_ENVIRONMENT as COMPONENT_STORE_ENVIRONMENT  # noqa: E402
from component_store import READ_ONLY_STORE_ENVIRONMENT as COMPONENT_STORE_READ_ONLY_ENVIRONMENT  # noqa: E402
import persistent_test_filesystem as persistent_fs
from private_scratch import PRIVATE_SCRATCH_MIB, SCRATCH_SIZE_MIB  # noqa: E402
from lock_context import LockMode, LockPurpose, describe_context, held_flock, published_holder, read_holder_set


RUNS_DIRECTORY = Path(".artifacts") / "test-jobs" / "runs"
# Enough recent runs of one job to compare a failure with the passes before
# it, without letting a hunt that repeats a job fill the disk with its logs.
RETAINED_RUNS = 5
LOG_NAME = "output.log"
RESULT_NAME = "result.json"
PROGRESS_NAME = "progress"
EVENTS_NAME = "events.jsonl"
#: One line per guest a VM job booted (`tests/vm/vm_acceptance/drive_writes.py`).
VM_RUNS_NAME = "vm-runs.jsonl"
#: Where a failing sealed Rust test keeps bounded failure evidence below the
#: run's output (`test_job_rust.FAILURE_EVIDENCE_NAME`). It goes again once
#: the job's command ended if no test kept anything there.
FAILURE_EVIDENCE_NAME = "failure-evidence"
MAX_VM_RUNS_BYTES = 256 * 1024
EXECUTED_OUTCOMES = frozenset({"passed", "failed"})

JOB_ID_ENVIRONMENT = "SEEDDESK_JOB_ID"
SCRATCH_ENVIRONMENT = "SEEDDESK_JOB_SCRATCH_DIRECTORY"
OUTPUT_ENVIRONMENT = "SEEDDESK_JOB_OUTPUT_DIRECTORY"
FAILURE_EVIDENCE_ENVIRONMENT = "SEEDDESK_TEST_FAILURE_EVIDENCE"
PROGRESS_ENVIRONMENT = "SEEDDESK_GATE_PROGRESS_DIRECTORY"
PROGRESS_PARENT_ENVIRONMENT = "SEEDDESK_GATE_PROGRESS_PARENT"
# Line-separated exact test, module, or class filters for `make job ONLY=...` diagnostics; removed
# by `STRIPPED_ENVIRONMENT` so a narrowed run never passes for a gate job.
ONLY_ENVIRONMENT = "SEEDDESK_TEST_JOB_ONLY"
# Line-separated test filters (same format as `ONLY_ENVIRONMENT`) for Flake Gate `run-one --focus`;
# empty focus runs the whole job since changed shared helpers can affect any test. Stripped from
# inherited envs so other gates cannot run focused.
FOCUS_ENVIRONMENT = "SEEDDESK_TEST_JOB_FOCUS"
# Max ephemeral tmpfs scratch size (cgroup-accounted) for `PRIVATE_SCRATCH_MIB` jobs unless
# overridden in `SCRATCH_SIZE_MIB`; avoids shared-disk flush contention that slowed runtime tests to
# ~25% CPU.
# ENOSPC ("No space left on device") or SQLite ("database or disk is full") failures in output
# annotate this limit.
SCRATCH_MEMORY_BYTES = 4 * 1024 ** 3
NO_SPACE_WORDS = ("No space left on device", "database or disk is full")
# Every job's command runs under this umask, whoever started it. A person's
# shell commonly has 002, under which a fixture made by a plain create is
# group-writable and the installation-safety checks it exercises refuse it,
# while a chat's or the merge manager's service has 022: a verdict must not
# depend on which of them ran the job.
JOB_UMASK = 0o022
# Uniform soft limits (nofile, core, stack in bytes; synced with sdscheduler/src/host.cpp and
# verified by `machine_world`) applied regardless of caller.
# Hard limits and memory-derived kernel limits (locked memory, processes) stay machine-specific.
JOB_WORLD_LIMITS = {"nofile": 4096, "core": 0, "stack": 8 * 1024 * 1024}


def limited_command(command: str) -> tuple[str, ...]:
    """The shell that runs `command` under `JOB_WORLD_LIMITS`: it sets them on itself and then becomes the
    job's own shell, so the job's process is `/bin/bash -c <command>` as before and its runner's limits stay."""

    limits = (f"ulimit -S -n {JOB_WORLD_LIMITS['nofile']} && ulimit -S -c {JOB_WORLD_LIMITS['core']} && "
              f"ulimit -S -s {JOB_WORLD_LIMITS['stack'] // 1024} && exec /bin/bash -c \"$1\"")
    return ("/bin/bash", "-c", limits, "bash", command)
# The gate trace's root node and its bounds, as `scripts/job_trace.py`
# declares them; the runner writes the same records without importing it.
PROGRESS_ROOT = "gate"
MAX_PROGRESS_EVENT = 4096
MAX_PROGRESS_TRACE = 32 * 1024 * 1024
# How the gate trace names a job's kind, in the words its estimate reads.
PROGRESS_KINDS = {"build": "build", "check": "tests", "format": "tests", "tests": "tests", "vm": "vm"}

# Enclosing-gate state, proof-store location, checklists, profiles, failure records, and live
# dependency-attempt authorities stripped so each job is judged solely on its own command.
STRIPPED_ENVIRONMENT = (
    persistent_fs.ROOT_ENV,
    persistent_fs.REQUEST_ENV,
    diagnostic_app_failures.ENVIRONMENT,
    # The host terminal's Full Repository operation chooses its own failure
    # policy and records. MAKEFLAGS can still carry command-line assignments
    # into nested Make; these removals concern environment variables only.
    "KEEP_GOING",
    "VM_KEEP_GOING",
    "SEEDDESK_VM_CASE_CHAIN_KEEP_GOING",
    "SEEDDESK_VM_RETAIN_FAILURES",
    "RECORDS_DIRECTORY",
    "SEEDDESK_FULL_REPOSITORY_RECORDS_DIRECTORY",
    STORE_ENVIRONMENT,
    PROGRESS_ENVIRONMENT,
    "SEEDDESK_GATE_PROGRESS_PARENT",
    "SEEDDESK_GATE_PROGRESS_ATTEMPT",
    # The tree check's seconds, a reading the gate takes for its own account
    # (`test_job_gate.TREE_CHECK_ENVIRONMENT`): no job sees it.
    "SEEDDESK_GATE_TREE_CHECK",
    "SEEDDESK_GATE_PROGRESS_DISABLED",
    "SEEDDESK_GATE_ENVIRONMENT",
    "SEEDDESK_GATE_HISTORY_FILE",
    # Broker collision/refresh signals (`test_job_gate.CANONICAL_COLLISION_ENVIRONMENT`,
    # `REPOSITORY_COLLISION_ENVIRONMENT`, `CANONICAL_REFRESH_ENVIRONMENT`); stripped so nested gates
    # inside tests never read or answer the enclosing gate's offer.
    "SEEDDESK_GATE_CANONICAL_COLLISION",
    "SEEDDESK_GATE_REPOSITORY_COLLISION",
    "SEEDDESK_GATE_CANONICAL_REFRESH",
    "SEEDDESK_TEST_RESOURCE_PROFILE_FD",
    "SEEDDESK_DEPENDENCY_SECURITY_ATTEMPT_REQUIRED",
    "SEEDDESK_GATE_PROGRESS_CARGO_ACTIVE",
    "SEEDDESK_ARTIFACT_HANDOFF_SOCKET",
    "SEEDDESK_ARTIFACT_HANDOFF_CREDENTIAL",
    "SEEDDESK_ARTIFACT_QUARANTINE",
    # The delegated background group a sandboxed gate was given
    # (`gate_slots::TEST_WORKER_CGROUP_ENV`): a gate a test starts inside a job
    # never makes cgroups in it.
    "SEEDDESK_TEST_WORKER_CGROUP",
    # Enclosing scheduler run's failure-evidence bind; jobs keep their own directory below output.
    FAILURE_EVIDENCE_ENVIRONMENT,
    ONLY_ENVIRONMENT,
    FOCUS_ENVIRONMENT,
    # What the Flake Gate is told about its own run: the merge manager's
    # repairs and the attempt it belongs to. A Flake Gate a test starts inside
    # a job reads none of them.
    "SEEDDESK_GATE_REPAIRS",
    "SEEDDESK_FLAKE_ATTEMPT",
    "SEEDDESK_GATE_ATTEMPT_ID",
)


class RunnerError(RuntimeError):
    """A job could not be started as declared."""

    def __init__(self, message, *, status=2):
        super().__init__(message)
        self.status = status


@dataclass(frozen=True)
class JobResult:
    job: str
    passed: bool
    exit_status: int
    executed: int | None
    seconds: float
    output_directory: Path
    message: str
    cpu_seconds: float | None = None
    #: How the command ended: "exited", or "deadline" when a caller's cap
    #: stopped it (`process_scope.Execution.termination`).
    termination: str = "exited"
    #: Every guest a VM job booted and what it wrote to each drive.
    vm_runs: tuple[dict, ...] = ()
    #: Guest records past what one result keeps, or that were not records.
    vm_runs_dropped: int = 0
    capability_skips: tuple[dict, ...] = ()
    #: The memory ceiling its cgroup held it to, where the job reached it and
    #: the kernel ended one of its processes there (`memory_ceiling_reached`).
    memory_ceiling_bytes: int | None = None
    measured_as: str | None = None

    def document(self) -> dict[str, object]:
        return {
            "schema": 1,
            "job": self.job,
            "passed": self.passed,
            "exit_status": self.exit_status,
            "executed_checks": self.executed,
            "seconds": round(self.seconds, 3),
            "cpu_seconds": None if self.cpu_seconds is None else round(self.cpu_seconds, 3),
            "message": self.message,
            "termination": self.termination,
            "vm_runs": list(self.vm_runs),
            "vm_runs_dropped": self.vm_runs_dropped,
            "capability_skips": list(self.capability_skips),
            "memory_ceiling_bytes": self.memory_ceiling_bytes,
            **({"measured_as":self.measured_as} if self.measured_as is not None else {}),
        }


def read_result(output: Path) -> JobResult | None:

    try:
        document = json.loads((output / RESULT_NAME).read_text(encoding="utf-8"))
    except (OSError, ValueError):
        return None
    return result_from_document(document, output)


def result_from_document(document: object, output: Path) -> JobResult | None:
    """Parse ordinary verdict bytes already held by a trusted output reader."""
    from test_capabilities import report_records

    if not isinstance(document, dict) or document.get("schema") != 1 or not isinstance(document.get("job"), str):
        return None
    try:
        cpu = document.get("cpu_seconds")
        return JobResult(
            job=document["job"],
            passed=document.get("passed") is True,
            exit_status=int(document.get("exit_status", 1)),
            executed=document.get("executed_checks") if isinstance(document.get("executed_checks"), int) else None,
            seconds=float(document.get("seconds", 0.0)),
            output_directory=output,
            message=str(document.get("message", "")),
            cpu_seconds=float(cpu) if isinstance(cpu, (int, float)) else None,
            termination=str(document.get("termination", "exited")),
            **vm_runs_of(document.get("vm_runs"), document.get("vm_runs_dropped")),
            capability_skips=report_records(document.get("capability_skips", ())),
            memory_ceiling_bytes=ceiling if type(ceiling := document.get("memory_ceiling_bytes")) is int
            and ceiling > 0 else None,
            measured_as=document.get("measured_as") if document.get("measured_as") in
                (document["job"],document["job"]+":restore") else None,
        )
    except (TypeError, ValueError):
        return None


def vm_runs_of(documents: object, dropped: object = 0) -> dict[str, object]:
    """`JobResult`'s VM-run fields from untrusted documents: at most
    `MAX_VM_RUNS` valid runs, and a count of everything else."""

    from check_observation import MAX_VM_RUNS, normalize_vm_run

    runs: list[dict] = []
    skipped = dropped if isinstance(dropped, int) and not isinstance(dropped, bool) and dropped >= 0 else 0
    for document in documents if isinstance(documents, list) else ():
        run = normalize_vm_run(document)
        if run is None or len(runs) >= MAX_VM_RUNS:
            skipped += 1
        else:
            runs.append(run)
    return {"vm_runs": tuple(runs), "vm_runs_dropped": min(skipped, 1 << 31)}


def _open_report(directory: int, leaf: str, flags: int) -> int:
    """Open one regular report without following a leaf or replaced parent."""
    descriptor = os.open(leaf, flags | os.O_CLOEXEC | os.O_NOFOLLOW | os.O_NONBLOCK, 0o666, dir_fd=directory)
    try:
        metadata = os.fstat(descriptor)
        if not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != os.geteuid() or metadata.st_nlink != 1:
            raise RunnerError("a job report is not an owned, singly-linked regular file")
        return descriptor
    except BaseException:
        os.close(descriptor)
        raise


def _publish_result(directory: int, result: JobResult) -> None:
    """Replace the fixed result leaf through the pre-execution directory pin."""
    while True:
        temporary = ".result-" + secrets.token_hex(12) + ".partial"
        try:
            descriptor = os.open(temporary, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_CLOEXEC | os.O_NOFOLLOW,
                                 0o666, dir_fd=directory)
        except FileExistsError:
            continue
        break
    try:
        with os.fdopen(descriptor, "w", encoding="utf-8") as stream:
            stream.write(json.dumps(result.document(), indent=1) + "\n")
        os.replace(temporary, RESULT_NAME, src_dir_fd=directory, dst_dir_fd=directory)
    finally:
        with suppress(FileNotFoundError):
            os.unlink(temporary, dir_fd=directory)


def _displaced(output: Path, directory: int) -> bool:
    """Whether `output` no longer names the run directory pinned as `directory`."""

    try:
        named = os.stat(output, follow_symlinks=False)
    except OSError:
        return True
    pinned = os.fstat(directory)
    return (named.st_dev, named.st_ino) != (pinned.st_dev, pinned.st_ino)


def read_vm_runs(output: Path, *, directory: int | None = None) -> dict[str, object]:

    try:
        with ((output / VM_RUNS_NAME).open("rb") if directory is None else
              os.fdopen(_open_report(directory, VM_RUNS_NAME, os.O_RDONLY), "rb")) as stream:
            data = stream.read(MAX_VM_RUNS_BYTES + 1)
    except (OSError, RunnerError):
        return vm_runs_of([])
    lines = data.splitlines()
    dropped = 0
    if len(data) > MAX_VM_RUNS_BYTES:
        lines, dropped = lines[:-1], 1
    documents = []
    for line in lines:
        try:
            documents.append(json.loads(line))
        except ValueError:
            dropped += 1
    return vm_runs_of(documents, dropped)


def executed_checks(events: Path, *, directory: int | None = None) -> dict[str, str]:

    started: dict[str, str] = {}
    outcomes: dict[str, str] = {}
    try:
        stream = (events.open(encoding="utf-8", errors="replace") if directory is None else
                  os.fdopen(_open_report(directory, EVENTS_NAME, os.O_RDONLY), "r", encoding="utf-8", errors="replace"))
    except FileNotFoundError:
        return outcomes
    except (OSError, RunnerError):
        # A pinned trace the job replaced with something else records nothing.
        if directory is None:
            raise
        return outcomes
    with stream:
        for line in stream:
            try:
                event = json.loads(line)
            except ValueError:
                continue
            if not isinstance(event, dict):
                continue
            key = event.get("key")
            if event.get("event") == "start" and isinstance(event.get("check"), str) and isinstance(key, str):
                started[key] = event["check"]
            elif event.get("event") == "finish" and key in started:
                outcome = event.get("outcome")
                outcomes[started[key]] = outcome if isinstance(outcome, str) else "unknown"
    return outcomes


def run_directory(root: Path, job: Job, *, records_directory: Path | None = None) -> Path:
    # Microseconds keep the names in the order the runs started, which is
    # the order `prune_runs` reads them in.
    stamp = datetime.now(timezone.utc).strftime("%Y%m%dT%H%M%S.%f")
    parent = root / RUNS_DIRECTORY if records_directory is None else records_directory / "jobs"
    return prepare_output(parent / job.id / f"{stamp}-{os.getpid()}-{secrets.token_hex(3)}")


def prepare_output(directory: Path) -> Path:
    """Create a run's output directory and trace file; callers keeping runs outside `RUNS_DIRECTORY`
    (e.g., flake hunt) pass their own path here.
    """

    (directory / PROGRESS_NAME).mkdir(parents=True, mode=0o755)
    (directory / PROGRESS_NAME / EVENTS_NAME).touch()
    return directory


def progress_key(parent: str, name: str) -> str:
    """A gate-trace node's key, exactly as `job_trace.key` derives it."""

    import hashlib

    return hashlib.sha256((parent + "\0" + name).encode()).hexdigest()[:24]


def job_node(job: Job) -> str:
    """The node a job's run is in the gate's trace: one per job and gate."""

    return progress_key(PROGRESS_ROOT, job.id)


def _append_event(trace: Path | int, record: bytes) -> None:

    if len(record) > MAX_PROGRESS_EVENT:
        return
    owned = not isinstance(trace, int)
    try:
        descriptor = os.open(trace / EVENTS_NAME, os.O_WRONLY | os.O_APPEND | os.O_CLOEXEC | os.O_NOFOLLOW) if owned else trace
        if descriptor < 0:
            return
    except OSError:
        return
    try:
        if os.fstat(descriptor).st_size < MAX_PROGRESS_TRACE:
            os.write(descriptor, record)
    except OSError:
        pass
    finally:
        if owned:
            os.close(descriptor)


def _progress_event(trace: Path | int, event: str, **fields: object) -> None:
    record = dict(event=event, at=time.monotonic(), **fields)
    _append_event(trace, (json.dumps(record, separators=(",", ":")) + "\n").encode())


class TraceForwarder:
    """Copy a run's own trace into its gate's, whole lines only, in order."""

    def __init__(self, source: Path, destination: Path | int, *, source_directory: int | None = None):
        self.source = source
        self.destination = destination
        self.source_directory = source_directory
        self.offset = 0
        self.pending = b""

    def forward(self) -> None:
        try:
            with (self.source.open("rb") if self.source_directory is None else
                  os.fdopen(_open_report(self.source_directory, EVENTS_NAME, os.O_RDONLY), "rb")) as stream:
                stream.seek(self.offset)
                chunk = stream.read(MAX_PROGRESS_TRACE)
        except (OSError, RunnerError):
            return
        self.offset += len(chunk)
        lines = (self.pending + chunk).split(b"\n")
        self.pending = lines.pop()
        for line in lines:
            if line:
                _append_event(self.destination, line + b"\n")


def prune_runs(root: Path, job: Job, keep: Path, *, keep_directory: int | None = None) -> None:
    """Keep the newest runs of a job and always preserve `keep`. When `keep_directory` is pinned by
    `run_job`, only prune inside that pinned directory without following symlinks left by the job.
    """

    parent = root / RUNS_DIRECTORY / job.id
    # A caller retaining a complete diagnostic owns its records. It must
    # neither lose those records nor prune an unrelated ordinary run.
    if keep.parent.resolve() != parent.resolve():
        return
    try:
        directory = os.open(parent, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC | os.O_NOFOLLOW)
    except OSError:
        return
    try:
        if keep_directory is not None:
            try:
                kept = os.stat(keep.name, dir_fd=directory, follow_symlinks=False)
            except OSError:
                return
            pinned = os.fstat(keep_directory)
            if (kept.st_dev, kept.st_ino) != (pinned.st_dev, pinned.st_ino):
                return
        with os.scandir(directory) as entries:
            runs = sorted(entry.name for entry in entries if entry.is_dir(follow_symlinks=False))
        retained = 0
        for name in reversed(runs):
            if name == keep.name:
                retained += 1
                continue
            try:
                descriptor = os.open(name, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC | os.O_NOFOLLOW,
                                     dir_fd=directory)
            except OSError:
                continue
            try:
                with held_flock(descriptor, LockMode.EXCLUSIVE, blocking=False,
                                purpose=LockPurpose.TEST_JOB_RUN_PRUNE) as held:
                    if not held:
                        continue
                    retained += 1
                    if retained > RETAINED_RUNS:
                        shutil.rmtree(name, dir_fd=directory, ignore_errors=True)
            finally:
                os.close(descriptor)
    finally:
        os.close(directory)


def job_environment(
    base: Mapping[str, str], job: Job, scratch: Path, output: Path, *, parent: str | None = None,
    only: tuple[str, ...] = (), vm_keep_going: bool = False, retain_vm_failures: bool = False,
    diagnostic_app_failures_json: str | None = None, focus: tuple[str, ...] = (),
) -> dict[str, str]:
    environment = {name: value for name, value in base.items() if name not in STRIPPED_ENVIRONMENT}
    if focus and job.kind == "tests":
        environment[FOCUS_ENVIRONMENT] = "\n".join(focus)
    # Only a build job takes runtime component outputs from the shared store;
    # no other job learns where it is, so none can plant an entry there.
    if job.kind != "build":
        environment.pop(COMPONENT_STORE_ENVIRONMENT, None)
        environment.pop(COMPONENT_STORE_READ_ONLY_ENVIRONMENT, None)
    if only:
        environment[ONLY_ENVIRONMENT] = "\n".join(only)
    if job.kind == "vm":
        if vm_keep_going:
            environment["SEEDDESK_VM_CASE_CHAIN_KEEP_GOING"] = "1"
        if retain_vm_failures:
            environment["SEEDDESK_VM_RETAIN_FAILURES"] = "1"
    if diagnostic_app_failures_json is not None:
        # Runtime composers stage or publish the stand-ins: build-runtime
        # composes release, the two fault compositions the runtimes VMs boot.
        composer = job.id in ("build-runtime", "build-runtime-fault", "build-runtime-fault-mutator") and job.kind == "build"
        if not (composer or job.kind == "vm" and vm_keep_going):
            raise RunnerError("Failed application replacements require a keep-going VM diagnostic or its runtime composers.")
        failures = diagnostic_app_failures.decode(diagnostic_app_failures_json)
        environment[diagnostic_app_failures.ENVIRONMENT] = json.dumps(failures, sort_keys=True)
    environment[JOB_ID_ENVIRONMENT] = job.id
    environment[SCRATCH_ENVIRONMENT] = os.fspath(scratch)
    environment[OUTPUT_ENVIRONMENT] = os.fspath(output)
    environment[PROGRESS_ENVIRONMENT] = os.fspath(output / PROGRESS_NAME)
    if parent is not None:
        environment[PROGRESS_PARENT_ENVIRONMENT] = parent
    return environment


def link_repositories(root: Path, environment: Mapping[str, str]) -> str | None:
    """Create asset-repo links via `app_location.link_repositories` (or return the error); no-op
    without host input so jobs sharing a checkout never reuse another host list's links.
    """

    try:
        app_location.link_repositories(root, app_location.host_repositories(environment))
    except (app_location.HostInputError, OSError) as error:
        return f"The asset repositories the host named cannot be reached from this checkout: {error}"
    return None


def run_job(
    root: Path,
    job: Job,
    *,
    environment: Mapping[str, str] | None = None,
    echo: Callable[[str], None] | None = None,
    output: Path | None = None,
    forward: Path | None = None,
    tick: Callable[[], None] | None = None,
    launcher: tuple[str, ...] = (),
    deadline=None,
    only: tuple[str, ...] = (), vm_keep_going: bool = False, retain_vm_failures: bool = False,
    diagnostic_app_failures_json: str | None = None, focus: tuple[str, ...] = (),
    pass_fds: tuple[int, ...] = (),
) -> JobResult:
    """Run and judge one job once. `tick` runs ~10 Hz; `launcher` (Test Worker Pool), `deadline`
    (`process_scope.ExecutionDeadline`), and `forward` (gate trace) control supervision, while
    `pass_fds` retains launcher FDs alongside inherited and custody FDs.
    """

    root = root.resolve()
    output = run_directory(root, job) if output is None else output
    descriptor = os.open(output, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC | os.O_NOFOLLOW)
    progress_directory = trace = log_reader = -1
    try:
        with held_flock(descriptor, LockMode.SHARED, purpose=LockPurpose.TEST_JOB_RUN_LEASE):
            # The command can replace any path in its writable checkout (run dir, reports, trace
            # parent), so all post-run I/O uses descriptors pinned before launch and never follows
            # symlinks.
            progress_directory = os.open(PROGRESS_NAME, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC | os.O_NOFOLLOW,
                                         dir_fd=descriptor)
            if forward is not None:
                with suppress(OSError):
                    trace = os.open(forward / EVENTS_NAME, os.O_WRONLY | os.O_APPEND | os.O_CLOEXEC | os.O_NOFOLLOW)
            # Short: each Python test's temporary directory lies directly below it.
            scratch = Path(tempfile.mkdtemp(prefix="j"))
            log_path = output / LOG_NAME
            node = job_node(job) if forward is not None else None
            forwarder = None if forward is None else TraceForwarder(
                output / PROGRESS_NAME / EVENTS_NAME, trace, source_directory=progress_directory)
            if forward is not None:
                _progress_event(trace, "start", key=node, parent=PROGRESS_ROOT, name=job.id,
                                kind=PROGRESS_KINDS.get(job.kind, "build"))

            def observe() -> None:
                if forwarder is not None:
                    forwarder.forward()
                if tick is not None:
                    tick()

            import test_capabilities
            report_key = secrets.token_bytes(32)
            base_environment = dict(os.environ if environment is None else environment)
            unlinked = link_repositories(root, base_environment)
            if job.kind == "tests":
                import theme_assets
                import app_location
                # The trusted job runner converts its exact held source list
                # to a bounded read-only test input before withholding that list.
                base_environment.pop("SEEDDESK_TEST_THEME_CANDIDATES", None)
                candidates = theme_assets.candidate_snapshot(app_location.host_repositories(base_environment), output / "theme-candidates.json")
                if candidates is not None:
                    base_environment["SEEDDESK_TEST_THEME_CANDIDATES"] = str(candidates)
            if job.kind in EXECUTING_KINDS:
                base_environment[test_capabilities.REPORT_KEY_ENV] = report_key.hex()
                if test_capabilities.CONTEXT_ENV not in base_environment:
                    context = test_capabilities.runtime_job_context(root, job, only=only)
                    if context is not None:
                        base_environment[test_capabilities.CONTEXT_ENV] = json.dumps(context)
                        condition = test_capabilities.host_condition({'test_capabilities': context})
                        if condition:
                            base_environment[test_capabilities.HOST_CONDITION_ENV] = condition
                if only:
                    base_environment.pop(test_capabilities.HOST_CONDITION_ENV, None)
            else:
                for name in (test_capabilities.REPORT_KEY_ENV, test_capabilities.CONTEXT_ENV,
                             test_capabilities.HOST_CONDITION_ENV):
                    base_environment.pop(name, None)
            usage_before = resource.getrusage(resource.RUSAGE_CHILDREN)
            ceiling = None
            ceiling_detail = None
            started = time.monotonic()
            started_wall = time.time()
            filesystem_custody = None
            filesystem_parent = None
            try:
                with log_path.open("w", encoding="utf-8") as log:  # atomic-write: exempt a live log, appended to as it runs
                    log_reader = os.open(LOG_NAME, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW | os.O_NONBLOCK,
                                         dir_fd=descriptor)
                    filled = sandboxed = False

                    def write(text: str) -> None:
                        nonlocal filled
                        filled = filled or any(words in text for words in NO_SPACE_WORDS)
                        log.write(text)
                        log.flush()
                        if echo is not None:
                            echo(text)

                    condition = base_environment.get(test_capabilities.HOST_CONDITION_ENV)
                    if condition:
                        write('SeedDesk host unusable: ' + job.id + ': ' + condition + '\n')
                        execution = Execution(78, None)
                    elif unlinked is not None:
                        write(unlinked + "\n")
                        execution = Execution(1, None)
                    else:
                        inherited_umask = os.umask(JOB_UMASK)
                        try:
                            command_environment = job_environment(
                                base_environment, job, scratch, output, parent=node,
                                only=only, vm_keep_going=vm_keep_going, retain_vm_failures=retain_vm_failures,
                                diagnostic_app_failures_json=diagnostic_app_failures_json, focus=focus,
                            )
                            descriptors = None
                            if pass_fds:
                                from compiler_cache import inherited_descriptors
                                descriptors = tuple(dict.fromkeys((*inherited_descriptors(), *pass_fds)))
                            if job.kind == "tests":
                                # This trusted owner outlives the runtime and its
                                # entire process scope, including cancellation.
                                filesystem_parent = persistent_fs.Filesystems(root, {})
                                filesystem_custody = persistent_fs.OwnedDirectory(filesystem_parent.parent)
                                command_environment[persistent_fs.ROOT_ENV] = str(filesystem_custody.descriptor)
                                from compiler_cache import inherited_descriptors
                                descriptors = tuple(dict.fromkeys((*inherited_descriptors(), filesystem_custody.descriptor, *pass_fds)))
                            # Only the command's own output can say its scratch filled: the runner's words before it
                            # (an unusable host, unreachable repositories) were written with no sandbox made.
                            filled, sandboxed = False, True
                            execution = supervise(
                                [*private_scratch_launcher(job, launcher, scratch), *limited_command(job.command)],
                                environment=command_environment,
                                pass_fds=descriptors,
                                cwd=root,
                                output=write,
                                merge_stderr=True,
                                tick=observe,
                                deadline=deadline,
                            )
                        finally:
                            os.umask(inherited_umask)
                    if (sandboxed and filled and execution.exit_code != 0
                            and private_scratch_launcher(job, launcher, scratch) != tuple(launcher)):
                        write(f"\n{scratch_full_words(job.id, scratch)}\n")
                    # The job's cgroup outlives its processes until its caller closes it.
                    ceiling = memory_ceiling_reached(base_environment)
                    if ceiling is not None:
                        oom_processes, oom_step = _oom_ceiling_context(
                            base_environment, progress_directory, log_reader,
                            job_id=job.id, started_wall=started_wall, finished_wall=time.time(),
                        )
                        ceiling_detail = memory_ceiling_words(
                            job.id, ceiling, killed_processes=oom_processes, active_step=oom_step,
                        )
                        write(f"\n{ceiling_detail}. Find what held that much: every Test "
                              "Job is held to the Test Worker Pool's JOB_MEMORY_CEILING_BYTES "
                              "(scripts/test_job_model.py).\n")
                status = execution.exit_code
            finally:
                shutil.rmtree(scratch, ignore_errors=True)
                # Only a failing test keeps evidence; a run that kept none
                # leaves no empty directory behind.
                with suppress(OSError):
                    os.rmdir(FAILURE_EVIDENCE_NAME, dir_fd=descriptor)
                try:
                    if filesystem_custody is not None:
                        filesystem_custody.close()
                finally:
                    if filesystem_parent is not None:
                        filesystem_parent.close()
            seconds = time.monotonic() - started
            usage_after = resource.getrusage(resource.RUSAGE_CHILDREN)
            cpu_seconds = max(0.0, (usage_after.ru_utime + usage_after.ru_stime)
                              - (usage_before.ru_utime + usage_before.ru_stime))
            if forwarder is not None:
                forwarder.forward()
            outcomes = executed_checks(output / PROGRESS_NAME / EVENTS_NAME, directory=progress_directory)
            displaced = _displaced(output, descriptor)
            import test_capabilities
            try:
                # The log this runner wrote, whatever now stands at its name.
                skipped = test_capabilities.read_report(Path(f"/proc/self/fd/{log_reader}"), report_key)
            except (ValueError, OSError) as error:
                status = 1
                skipped = ()
                report_error = f"invalid capability skip report: {error}"
            else:
                report_error = None
            executed = sum(1 for outcome in outcomes.values() if outcome in EXECUTED_OUTCOMES)
            if displaced:
                # Whoever reads this run by its name would read what the
                # command put there instead of what this runner recorded.
                status = status or 1
                passed, message = False, (f"{job.id} moved or replaced its own run directory, so {output} "
                                          "no longer holds this run's records")
            elif execution.termination == "deadline":
                passed, message = False, f"{job.id} ran past its cap and was stopped"
            elif ceiling is not None:
                # A job a process of which the kernel ended at its own ceiling failed,
                # even where what it started carried on without that process.
                status = status or 1
                passed, message = False, (ceiling_detail or memory_ceiling_words(job.id, ceiling))
            elif status != 0:
                passed, message = False, f"{job.id} failed with status {status}"
                if report_error:
                    message += f" ({report_error})"
            elif job.kind in EXECUTING_KINDS and executed == 0:
                passed = False
                noun = "case" if job.kind == "vm" else "test"
                message = (
                    f"{job.id} exited successfully but executed no {noun}; a {job.kind} job that runs "
                    f"nothing proves nothing, so check its command's selection"
                )
            else:
                passed, message = True, f"{job.id} passed"
            result = JobResult(
                job=job.id,
                passed=passed,
                exit_status=status,
                executed=executed if job.kind in EXECUTING_KINDS else None,
                seconds=seconds,
                output_directory=output,
                message=message,
                cpu_seconds=cpu_seconds,
                termination=execution.termination,
                **read_vm_runs(output, directory=descriptor),
                capability_skips=skipped,
                memory_ceiling_bytes=ceiling,
            )
            _publish_result(descriptor, result)
            if forward is not None:
                _progress_event(trace, "finish", key=node, success=passed)
            prune_runs(root, job, output, keep_directory=descriptor)
            return result
    finally:
        for pinned in (log_reader, trace, progress_directory):
            if pinned >= 0:
                os.close(pinned)
        os.close(descriptor)


def private_scratch_bytes(job_id: str) -> int:
    mib = SCRATCH_SIZE_MIB.get(job_id)
    return SCRATCH_MEMORY_BYTES if mib is None else mib * 1024 ** 2


def private_scratch_launcher(job: Job, launcher: tuple[str, ...] | list[str], scratch: Path) -> tuple[str, ...]:
    """Mounts a tmpfs of `private_scratch_bytes` at `scratch` for `PRIVATE_SCRATCH_MIB` `tests` jobs
    under `bwrap`. Adds the mount just before `--` (after all parent binds so it overlays them)
    while preserving `scratch`'s path for Unix socket lengths.
    """

    launcher = tuple(launcher)
    if (job.kind != "tests" or job.id not in PRIVATE_SCRATCH_MIB
            or not any(Path(argument).name == "bwrap" for argument in launcher)):
        return launcher
    mount = ("--perms", "0700", "--size", str(private_scratch_bytes(job.id)), "--tmpfs", os.fspath(scratch))
    if launcher[-1] == "--":
        return (*launcher[:-1], *mount, "--")
    return (*launcher, *mount)


def scratch_full_words(job: str, scratch: Path) -> str:
    """The line a failing job with a private scratch gets when its output says a filesystem was full. It claims only
    what is known: the words came from the output, which may also mean a full checkout disk or a fixture's text."""
    said = " or ".join(f'"{words}"' for words in NO_SPACE_WORDS)
    return (f"{job} failed, and its output says {said}. Its scratch directory {scratch} is a memory filesystem of "
            f"at most {private_scratch_bytes(job) // 1024 ** 2} MiB (SCRATCH_MEMORY_BYTES in scripts/test_job_runner.py, "
            "or the job's own size in scripts/private_scratch.py, for the jobs listed there), which may be what filled")


def _cgroup_memory_events(directory: Path, *, local: bool = False) -> dict[str, int]:
    name = "memory.events.local" if local else "memory.events"
    events: dict[str, int] = {}
    for line in (directory / name).read_text(encoding="ascii").splitlines():
        parts = line.split()
        if len(parts) == 2 and parts[1].isdigit():
            events[parts[0]] = int(parts[1])
    return events


def memory_ceiling_reached(environment: Mapping[str, str]) -> int | None:
    """The ceiling the job running in `environment` reached, read from its
    cgroup, which the runner names to a job it divided; None otherwise."""

    group = environment.get("SEEDDESK_TEST_JOB_CGROUP")
    if not group:
        return None
    directory = Path(group)
    try:
        if (_cgroup_memory_events(directory, local=True).get("oom", 0) <= 0
                or _cgroup_memory_events(directory).get("oom_kill", 0) <= 0):
            return None
        ceiling = (directory / "memory.max").read_text(encoding="ascii").strip()
        return int(ceiling) if ceiling.isdigit() else None
    except (OSError, ValueError):
        return None


def _sanitize_single_line(text: str, limit: int) -> str:
    cleaned = " ".join(
        "".join(" " if ord(ch) < 0x20 or ord(ch) == 0x7F else ch for ch in text).split()
    )
    return cleaned[:limit].rstrip()


def _cgroup_field_matches_leaf(line: str, field_prefix: str, leaf: str) -> bool:
    if not leaf:
        return False
    pos = line.find(field_prefix)
    if pos < 0:
        return False
    start = pos + len(field_prefix)
    end = line.find(",", start)
    value = line[start:] if end < 0 else line[start:end]
    needle = f"/{leaf}"
    search = 0
    while True:
        found = value.find(needle, search)
        if found < 0:
            return False
        after = found + len(needle)
        if after == len(value) or value[after] == "/":
            return True
        search = after


def parse_oom_killed_processes(kernel_log: str, cgroup_leaf: str) -> list[str]:
    results: list[str] = []
    seen: set[str] = set()
    pending_killed_line = False
    for raw_line in kernel_log.splitlines():
        line = raw_line.rstrip("\r")
        if "oom-kill:" in line:
            matched = (
                _cgroup_field_matches_leaf(line, "oom_memcg=", cgroup_leaf)
                or _cgroup_field_matches_leaf(line, "task_memcg=", cgroup_leaf)
            )
            pending_killed_line = False
            if not matched:
                continue
            task = ""
            pid = ""
            task_pos = line.find(",task=")
            if task_pos >= 0:
                task_start = task_pos + 6
                pid_tag = line.find(",pid=", task_start)
                task_end = pid_tag if pid_tag >= 0 else line.find(",", task_start)
                raw_task = line[task_start:] if task_end < 0 else line[task_start:task_end]
                task = _sanitize_single_line(raw_task, 64)
                if pid_tag >= 0:
                    pid_start = pid_tag + 5
                    pid_end = pid_start
                    while pid_end < len(line) and line[pid_end].isdigit():
                        pid_end += 1
                    pid = line[pid_start:pid_end]
            if task:
                entry = f"{task} (pid {pid})" if pid else task
                if entry not in seen:
                    seen.add(entry)
                    results.append(entry)
            else:
                pending_killed_line = True
            continue
        if pending_killed_line:
            pending_killed_line = False
            pos = line.find("Killed process ")
            if pos >= 0:
                pid_start = pos + len("Killed process ")
                pid_end = pid_start
                while pid_end < len(line) and line[pid_end].isdigit():
                    pid_end += 1
                open_paren = line.find("(", pid_end)
                close_paren = line.find(")", open_paren + 1) if open_paren >= 0 else -1
                if open_paren >= 0 and close_paren > open_paren + 1:
                    task = _sanitize_single_line(line[open_paren + 1:close_paren], 64)
                    pid = line[pid_start:pid_end]
                    if task:
                        entry = f"{task} (pid {pid})" if pid else task
                        if entry not in seen:
                            seen.add(entry)
                            results.append(entry)
    return results


def _is_generic_cargo_span(name: str) -> bool:
    if not name.startswith("Cargo ") or len(name) <= len("Cargo ") + 17:
        return False
    parts = name.rsplit(" ", 1)
    return len(parts) == 2 and len(parts[1]) == 16 and all(ch in "0123456789abcdef" for ch in parts[1])


def infer_active_build_step(events_text: str, log_tail: str, *, job_id: str = "") -> str | None:
    order: list[str] = []
    unfinished: dict[str, str] = {}
    for line in events_text.splitlines():
        if not line:
            continue
        try:
            ev = json.loads(line)
        except ValueError:
            continue
        if not isinstance(ev, dict):
            continue
        ev_type = ev.get("event")
        ev_key = ev.get("key")
        if not isinstance(ev_key, str) or not ev_key:
            continue
        if ev_type == "start":
            name = ev.get("name") or ev.get("check") or ""
            if isinstance(name, str):
                if ev_key not in unfinished:
                    order.append(ev_key)
                unfinished[ev_key] = _sanitize_single_line(name, 160)
        elif ev_type == "finish":
            unfinished.pop(ev_key, None)
    descriptive: list[str] = []
    cargo_fallback: str | None = None
    for key in order:
        name = unfinished.get(key, "")
        if not name or (job_id and name == job_id):
            continue
        if _is_generic_cargo_span(name):
            cargo_fallback = name
        else:
            descriptive.append(name)
    if descriptive:
        if len(descriptive) >= 2:
            return _sanitize_single_line(f"{descriptive[-2]} / {descriptive[-1]}", 160)
        return descriptive[-1]

    compiling_fallback: str | None = None
    for raw_line in reversed(log_tail.splitlines()):
        line = raw_line.rstrip(" \r")
        if not line:
            continue
        if line.startswith("[production] Starting "):
            return _sanitize_single_line(line[len("[production] Starting "):].rstrip(". "), 160)
        if line.startswith("Building the fault executables of "):
            return _sanitize_single_line("fault build: " + line[len("Building the fault executables of "):].rstrip(". "), 160)
        if line.startswith("Building the file-operations probe "):
            return _sanitize_single_line(line.rstrip(". "), 160)
        if line.startswith("Building the managed X server's pinned "):
            return _sanitize_single_line(
                "Xwayland build (" + line[len("Building the managed X server's pinned "):].rstrip(". ") + ")", 160
            )
        if line.startswith(("Starting the focused ", "Starting only the focused ")):
            return _sanitize_single_line(line.rstrip(". "), 160)
        if "make: Entering directory '" in line and "/sdscheduler'" in line:
            return "sdscheduler build"
        if compiling_fallback is None:
            trimmed = line.removeprefix("[production] ").lstrip(" ")
            if trimmed.startswith("Compiling "):
                crate = _sanitize_single_line(trimmed[len("Compiling "):].split(" ", 1)[0], 80)
                if crate:
                    compiling_fallback = f"compiling {crate}"
    return compiling_fallback or cargo_fallback


def _read_kernel_oom_log(started_wall: float, finished_wall: float) -> str:
    since = f"@{max(0, int(started_wall) - 15)}"
    until = f"@{int(finished_wall) + 5}"
    for command in (
        ["journalctl", "-k", "-o", "cat", "--no-pager", "--since", since, "--until", until],
        ["dmesg"],
    ):
        try:
            completed = subprocess.run(
                command, capture_output=True, text=True, timeout=10, check=False,
            )
            if completed.returncode == 0 and completed.stdout:
                return completed.stdout
        except (OSError, subprocess.SubprocessError):
            pass
    return ""


def _oom_ceiling_context(
    environment: Mapping[str, str],
    progress_directory: int,
    log_reader: int,
    *,
    job_id: str,
    started_wall: float,
    finished_wall: float,
) -> tuple[list[str], str | None]:
    killed: list[str] = []
    group = environment.get("SEEDDESK_TEST_JOB_CGROUP", "")
    leaf = Path(group).name if group else ""
    if leaf:
        kernel_log = _read_kernel_oom_log(started_wall, finished_wall)
        if kernel_log:
            killed = parse_oom_killed_processes(kernel_log, leaf)
    events_text = ""
    if progress_directory >= 0:
        try:
            fd = os.open(EVENTS_NAME, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW | os.O_NONBLOCK,
                         dir_fd=progress_directory)
            try:
                events_text = os.read(fd, 4 * 1024 * 1024).decode("utf-8", "replace")
            finally:
                os.close(fd)
        except OSError:
            pass
    log_tail = ""
    if log_reader >= 0:
        try:
            size = os.fstat(log_reader).st_size
            offset = max(0, size - 65536)
            log_tail = os.pread(log_reader, 65536, offset).decode("utf-8", "replace")
        except OSError:
            pass
    return killed, infer_active_build_step(events_text, log_tail, job_id=job_id)


def memory_ceiling_words(
    job: str,
    ceiling: int,
    *,
    killed_processes: Sequence[str] = (),
    active_step: str | None = None,
) -> str:
    if killed_processes:
        shown = list(killed_processes[:4])
        victims = ", ".join(shown)
        if len(killed_processes) > 4:
            victims += f", and {len(killed_processes) - 4} more"
    else:
        victims = "one of its processes"
    base = f"{job} reached its memory ceiling of {ceiling / 1024 ** 3:.1f} GiB, and the kernel ended {victims} there"
    if active_step:
        return f'{base} during "{_sanitize_single_line(active_step, 160)}"'
    return base


def validate_repetitions(repeat: int) -> None:
    """Validate a finite positive integer without a scheduler policy ceiling."""
    if type(repeat) is not int or repeat < 1:
        raise RunnerError(f"a job must be repeated a positive integer number of times, not {repeat}")


def build_dependencies(definitions: Definitions, job_id: str) -> tuple[Job, ...]:
    """The build jobs `job_id` needs, transitively, in definition order."""

    return tuple(
        definitions.by_id[identifier]
        for identifier in definitions.dependency_closure(job_id)
        if definitions.by_id[identifier].kind == "build"
    )


@contextmanager
def diagnostic_build_phase(root: Path, announce):
    """Keep one checkout's diagnostic build closures from rewriting each other."""
    path = root / RUNS_DIRECTORY.parent / 'diagnosis-build.lock'
    path.parent.mkdir(parents=True, exist_ok=True)
    def describe(metadata):
        return (f'type/mode={stat.filemode(metadata.st_mode)} uid={metadata.st_uid} '
                f'euid={os.geteuid()} nlink={metadata.st_nlink}')
    try:
        descriptor = os.open(path, os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW | os.O_CLOEXEC | os.O_NONBLOCK, 0o600)
    except OSError as error:
        try:
            detail = 'lstat: ' + describe(path.lstat())
        except OSError:
            detail = 'metadata unavailable'
        raise RunnerError(f'The diagnostic build holder could not be opened: errno={error.errno}; {detail}') from error
    try:
        metadata = os.fstat(descriptor)
        if not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != os.geteuid() or metadata.st_nlink != 1:
            raise RunnerError('The diagnostic build holder requires an owned, singly-linked regular file; '
                              'fstat: ' + describe(metadata))
    except BaseException:
        os.close(descriptor)
        raise
    def waiting():
        if announce is not None:
            try:
                contexts = read_holder_set(path)
                context = '; '.join(describe_context(value) for value in contexts) or 'not yet published'
            except (OSError, ValueError, RuntimeError):
                context = 'unavailable'
            announce("Waiting for this checkout's diagnostic build phase. "
                     "Requested purpose=acceptance_build_lane. Published acquisition: "
                     + context)
    with os.fdopen(descriptor, 'r+b') as file:
        with held_flock(file, LockMode.EXCLUSIVE, purpose=LockPurpose.ACCEPTANCE_BUILD_LANE,
                        on_wait=waiting), \
                published_holder(path, LockPurpose.ACCEPTANCE_BUILD_LANE, LockMode.EXCLUSIVE):
            yield


def run_for_diagnosis(
    root: Path,
    definitions: Definitions,
    job_id: str,
    *,
    echo: Callable[[str], None] | None = None,
    announce: Callable[[str], None] | None = None,
    requester=None,
    repeat: int = 1,
    only: tuple[str, ...] = (),
) -> list[JobResult]:
    """Run one job with its build dependencies locally inside an already-admitted job."""

    del requester
    if job_id not in definitions.by_id:
        raise RunnerError(f"no job {job_id!r} is defined in TestJobDefinitions.json")
    target = definitions.by_id[job_id]
    validate_repetitions(repeat)
    if only and target.kind != "tests":
        raise RunnerError(f"ONLY narrows a tests job to some of its tests; {job_id} is a {target.kind} job")
    runs = [(job, 1, ()) for job in build_dependencies(definitions, job_id)]
    runs += [(target, run, only) for run in range(1, repeat + 1)]
    with ExitStack() as build_phase:
        if any(job.kind == 'build' for job, _, _ in runs):
            build_phase.enter_context(diagnostic_build_phase(root, announce))
        results: list[JobResult] = []
        for job, run, narrowed in runs:
            if job.kind != 'build':
                build_phase.close()
            if announce is not None:
                which = f", run {run} of {repeat}" if job is target and repeat > 1 else ""
                scope = f", only {', '.join(narrowed)}" if narrowed else ""
                announce(f"Running {job.id} ({job.kind}{which}{scope}).")
            result = run_job(root, job, echo=echo, only=narrowed)
            results.append(result)
            if announce is not None:
                announce(f"{result.message}; its log is {result.output_directory / LOG_NAME}")
            if not result.passed:
                break
        return results




def job_document(job: Job) -> dict[str, object]:
    """What `run-one` needs to run a job exactly as its gate read it."""

    document = {"id": job.id, "kind": job.kind, "command": job.command, "description": job.description,
            "depends_on": list(job.depends_on), "skip_hashing": job.skip_hashing,
            "host_needs": list(job.host_needs)}
    if job.memory_mib is not None:
        document["memory_mib"] = job.memory_mib
    return document


def job_from_document(document: object) -> Job:
    if not isinstance(document, dict):
        raise RunnerError("the job file holds no job")
    try:
        job = Job(
            id=str(document["id"]), kind=str(document["kind"]), command=str(document["command"]),
            description=str(document.get("description", "")),
            depends_on=tuple(str(item) for item in document.get("depends_on", ())),
            skip_hashing=document.get("skip_hashing") is True,
            host_needs=tuple(str(item) for item in document.get("host_needs", ())),
            memory_mib=document.get("memory_mib"),
        )
        test_job_model.job_memory_ceiling(job.memory_mib)
    except (KeyError, TypeError, ValueError) as error:
        raise RunnerError(f"the job file is incomplete: {error}") from error
    if job.kind not in KINDS or not job.command.strip():
        raise RunnerError(f"the job file describes no runnable job: {job.id!r}")
    return job


def run_one(root: Path, job_file: Path, output: Path, forward: Path | None,
            cap_seconds: float | None = None, *, vm_keep_going: bool = False,
            retain_vm_failures: bool = False, diagnostic_app_failures_json: str | None = None,
            focus: tuple[str, ...] = (), only: tuple[str, ...] = ()) -> int:
    """Run one job for a gate or the flake hunt, which run several at once,
    and stop it if that caller goes away or the cap runs out."""

    try:
        job = job_from_document(json.loads(job_file.read_text(encoding="utf-8")))
    except (OSError, ValueError) as error:
        raise RunnerError(f"cannot read the job file {job_file}: {error}") from error
    gate = os.getppid()

    def gate_alive() -> None:
        if os.getppid() != gate:
            raise RunnerError(f"the gate that started {job.id} is gone")

    deadline = None if cap_seconds is None else ExecutionDeadline.after(cap_seconds, source="lane_cap")
    result = run_job(root, job, output=output, forward=forward, tick=gate_alive, deadline=deadline,
                     vm_keep_going=vm_keep_going, retain_vm_failures=retain_vm_failures,
                     diagnostic_app_failures_json=diagnostic_app_failures_json, focus=focus, only=only)
    return 0 if result.passed else 1


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    one = commands.add_parser("run-one", help="run one job for a gate or the flake hunt, in a process of its own")
    one.add_argument("--root", type=Path, required=True)
    one.add_argument("--job-file", type=Path, required=True)
    one.add_argument("--output", type=Path, required=True)
    one.add_argument("--forward-trace", type=Path)
    one.add_argument("--cap-seconds", type=float)
    one.add_argument("--vm-keep-going", action="store_true")
    one.add_argument("--retain-vm-failures", action="store_true")
    one.add_argument("--diagnostic-app-failures")
    one.add_argument("--focus", action="append", default=[], metavar="NAME",
                     help="a test or module a Flake Gate run repeats (`FOCUS_ENVIRONMENT`)")
    one.add_argument("--only", action="append", default=[], metavar="NAME",
                     help="a test or module selected by a focused diagnostic")
    arguments = parser.parse_args(argv)
    try:
        return run_one(arguments.root.resolve(), arguments.job_file, arguments.output, arguments.forward_trace,
                       arguments.cap_seconds, vm_keep_going=arguments.vm_keep_going,
                       retain_vm_failures=arguments.retain_vm_failures,
                       diagnostic_app_failures_json=arguments.diagnostic_app_failures,
                       focus=tuple(arguments.focus), only=tuple(arguments.only))
    except RunnerError as error:
        print(f"Test job runner: {error}", file=sys.stderr)
        return 2


if __name__ == "__main__":
    raise SystemExit(command_main(main))
