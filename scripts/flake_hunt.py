#!/usr/bin/env python3
"""Flake hunting: run every Test Job of canonical, lowest streak first, and report every failure.

The Mutator's Flake hunt panel starts and stops this supervisor and reads what
it publishes; nothing else does. The loop needs no model at all:

    start a hunt in the hunt worktree
    while the hunt runs:
        follow the canonical branch into the hunt worktree
        pick the jobs with the lowest success streak that are not running
        run them
        a run that passes raises its job's streak by one
        a run that fails sets the streak to zero, parks the job and writes a
        failure report
        a run that looks stuck while it still runs gets a report of its own

In repair mode the first report starts one Mutator repair chat for the entire
hunt. Every later failure and stuck report goes to that same chat, with one
claim per job. Accepted repairs merge automatically; the chat remains ready
for later reports and further accepted repairs. Stuck report groups remain
diagnostic context, not a boundary between repair chats.

Explore-only hunts use the same loop and reports, but start no model. Failed
jobs stay parked until explicitly reset or a new hunt starts; claims never
release them. Every report retains its hunt's mode so it cannot be picked up
for automatic repair after a restart or a later hunt.

**The hunt worktree follows canonical and nobody edits it.** It is a detached
checkout the Mutator owns, beside the merge manager's scratch checkout. Every
tick the supervisor reads the canonical branch and, when it moved, checks the
worktree out at the new commit. A run that was still going while the files
changed under it proves nothing either way: if it failed, the failure is
recorded as inconclusive, no streak changes and no report is written, because
a report is what starts a model. Its builds write only this worktree's own
outputs, so they never wait for a canonical ``make check`` and never hold one
off.

**A parked job waits for its repair.** A failed job stays parked until its
claim in ``<home>/claims/<job>.json`` says the repair landed and the hunt
worktree stands on that landing, or that the claim was released, whichever the
Mutator records after the job was parked. It then runs first, at streak 0.
A person can release one job by hand from the panel; that request arrives as a
file in the hunt's ``requests`` directory.

**A stuck job is reported while it runs.** A hung job never fails on its own:
it holds its place until the hunt's cap, hours later. Every tick the supervisor
compares each running job other than a build with its usual passing duration
(the Test Worker Pool's measurement), and every running job with how long its
log and progress events have been silent, and the first time a run looks stuck it writes a report naming the test
it started and never finished, so a repair chat can inspect the run while it
still runs. The run itself goes on; how it ends is recorded like any other.

**Every job, whatever the proof store holds.** The jobs are the ones
``TestJobDefinitions.json`` declares at ``HEAD``. A gate runs only the jobs its
changed files name; the hunt is the one check that covers all of canonical, so
it runs every job, ignoring proofs and ``skip_hashing`` alike, and writes no
proof: nothing it runs can stand in for a gate's own run.

**A check that answers to the outside world runs once for every ``HEAD``.** A
``skip_hashing`` check — the OSV advisory checks, the host preflight — judges
something outside this checkout, so repeating it finds no flake in the
repository and only spends the rate limits of crates.io and OSV. It runs once
at each ``HEAD``; a pass leaves it done until ``HEAD`` moves, and a failure is
reported like any other and parks it like any other.

**The lowest streak wins, across every kind of job.** The job the hunt offers
next is the idle one that has been proven least often, whatever it costs to
run, with ties decided at random. The one preference is a tie-break and
nothing more: at the same streak a VM job goes first, because a guest is worth
more to a job that takes minutes than to one that finishes in twenty seconds.
A VM job never outranks a lower streak.

**Build jobs run once for every ``HEAD``.** A build's outputs are what the jobs
after it read, so a build runs when ``HEAD`` moved, before any job that depends
on it runs at that commit, and only while none of them is running: a rebuild
never rewrites what a running job is reading. A build that may start is offered
ahead of every streak, as a gate offers its builds first. A build that fails is
reported and holds the jobs that need it until ``HEAD`` moves.

**The hunt runs its jobs exactly as a gate does.** It is one requester of the
Test Worker Pool, in its fourth and lowest class, so the hunt never delays a
gate, a repair chat's gate included, and idle capacity keeps re-proving
canonical. It starts, measures and stops its runs through the executor every
gate uses (``scripts/sdscheduler_client.py``). It offers one job at a time and
offers the next the moment the pool starts one, so the pool alone decides how
many run. The difference from a gate is only what it offers: every job, again
and again, lowest streak first.

**Streaks live for one hunt.** ``start`` creates a fresh hunt with every streak
at zero; nothing carries over from an earlier hunt, and a hunt started under
an earlier SeedDesk session is over. Claims outlive hunts, because the repair
chats they name do.

**A host condition is one of exactly three things**: the filesystem the hunt
writes to is out of space; the kernel's out-of-memory killer took a job's
process; the VM preflight reported that QEMU or ``/dev/kvm`` is unusable (its
reserved exit status 78). A host condition pauses launching for a while and
never touches a streak. Nothing else is a host condition. Load, CPU
oversubscription, I/O pressure, slowness, a deadline that ran out: a check has
to survive every one of those, and a job that fails under them has a defect its
repair chat fixes like any other flake.
"""

from __future__ import annotations

import argparse
import contextlib
import json
import os
import random
import re
import select
import signal
import shutil
import socket
import statistics
import subprocess
import sys
import time
from dataclasses import dataclass, field
from pathlib import Path

sys.dont_write_bytecode = True

SCRIPTS = Path(__file__).resolve().parent
ROOT = SCRIPTS.parent
if os.fspath(SCRIPTS) not in sys.path:
    sys.path.insert(0, os.fspath(SCRIPTS))

from process_scope import pin_process  # noqa: E402
from test_job_runner import LOG_NAME  # noqa: E402
import atomic_file
import sdscheduler_client as sds
import unix_socket_address
from test_job_gate import GUEST_INPUT_PREPARATION_JOB


@dataclass
class Ended:

    result: object = None
    status: int | None = None
    retry: bool = False


@dataclass
class _RunSummary:
    exit_status: int
    passed: bool
    termination: str = "exited"
    message: str = ""
    memory_ceiling_bytes: int | None = None

#: Below the Git common directory: every chat's sandbox is shown it read-only,
#: which is how a chat that meets a flake finds the chat already repairing it.
HOME_RELATIVE = Path("seeddesk") / "flake-hunt"
STATE_FILE = "state.json"
CLAIMS_DIRECTORY = "claims"
REQUESTS_DIRECTORY = "requests"
MAX_CONTROL_FILE_BYTES = 64 * 1024
OPTIONS_FILE = "options.json"
PID_FILE = "supervisor.pid"
LIVE_SOCKET = "supervisor.live"
#: The kinds of job a hunt keeps streaks for; build jobs run once per HEAD.
FAMILIES = ("vm", "tests", "check", "format")
BUILD = "build"
DEFAULT_CAP_HOURS = {"vm": 8.0, "tests": 3.0, "check": 3.0, "format": 3.0, "build": 3.0}
HOST_PAUSE_SECONDS = 300.0
SHUTDOWN_GRACE_SECONDS = 60.0
MINIMUM_FREE_BYTES = 2 * 1024 ** 3
RETAINED_PASSING_RUNS = 100
VM_PREFLIGHT_UNUSABLE_STATUS = 78
LOG_TAIL_LINES = 40
PROBLEM_ZONES_SHOWN = 15
#: Non-build jobs are stuck after 2x their last passing duration plus >=60s. Builds and jobs
#: reporting only active build spans (e.g. Clippy) vary with component-store reuse (gate uses store,
#: hunt checkout does not), so only silence flags them.
STUCK_DURATION_FACTOR = 2.0
STUCK_MINIMUM_EXCESS_SECONDS = 60.0
STUCK_SILENCE_SECONDS = 300.0
STUCK_CHECK_SECONDS = 30.0
EXCERPT_LINES = 6
EXCERPT_WIDTH = 240
VM_MODE = re.compile(r"--mode\s+([a-z]+)")


class HuntError(RuntimeError):
    pass




@dataclass(frozen=True)
class Lane:

    identity: str
    family: str
    description: str
    command: tuple[str, ...]
    #: Every build job this one reads the outputs of, in definition order.
    builds: tuple[str, ...] = ()
    job: dict = field(default_factory=dict)
    mode: str = ""
    #: A check that answers to the outside world rather than to this
    #: checkout (a `skip_hashing` check): it runs once for every HEAD.
    once: bool = False

    def record(self) -> dict:
        return {
            "identity": self.identity, "family": self.family, "description": self.description,
            "command": list(self.command), "builds": list(self.builds), "mode": self.mode, "once": self.once,
        }


def lane_for(job, definitions) -> Lane:
    from test_job_runner import build_dependencies, job_document

    mode = ""
    if job.kind == "vm":
        found = VM_MODE.search(job.command)
        mode = found.group(1) if found else ""
    description = job.description.split(". ")[0].rstrip(".")
    return Lane(
        identity=job.id, family=job.kind, description=description, command=("/bin/bash", "-c", job.command),
        builds=tuple(dependency.id for dependency in build_dependencies(definitions, job.id)),
        job=job_document(job), mode=mode, once=job.kind == "check" and job.skip_hashing,
    )


def read_inventory(root: Path, head: str):
    """The definitions and file mapping the hunt runs from: the committed
    HEAD's, composed with every asset repository the Mutator names to the hunt
    (`SEEDDESK_APP_REPOSITORIES`) at the commit its clone stands at."""

    from app_location import HostInputError
    from test_job_model import CommitTree, ModelError, read_snapshot, with_repositories

    try:
        snapshot = read_snapshot(with_repositories(root, CommitTree(root, head)))
    except (ModelError, HostInputError) as error:
        raise HuntError(f"the jobs at {head[:9]} could not be read: {error}") from error
    if not snapshot.definitions.jobs:
        raise HuntError(f"HEAD {head[:9]} defines no Test Jobs")
    return snapshot


def repository_identity() -> str:
    """Combined commit string for configured asset repositories (empty if none); since hunt jobs
    compose canonical with them, a clone moving invalidates like HEAD moving.
    """

    from app_location import HostInputError, host_repositories
    from test_job_model import repository_head

    try:
        repositories = host_repositories()
    except HostInputError as error:
        raise HuntError(f"the asset repositories named to the hunt cannot be read: {error}") from error
    return " ".join(f"{repository.name}@{(repository_head(repository.checkout) if repository.checkout.is_dir() else None) or 'none'}"
                    for repository in repositories)


def derive_lanes(root: Path, head: str, pattern: str | None) -> tuple[list[Lane], dict[str, frozenset[str]]]:

    from test_job_model import files_by_job

    snapshot = read_inventory(root, head)
    definitions = snapshot.definitions
    expression = re.compile(pattern) if pattern else None
    lanes = [lane_for(job, definitions) for job in definitions.jobs
             if job.kind != BUILD and (expression is None or expression.search(job.id))]
    if not lanes:
        raise HuntError("the selection matched no job")
    needed = {build for lane in lanes for build in lane.builds}
    if any(lane.family == "vm" for lane in lanes) and GUEST_INPUT_PREPARATION_JOB in definitions.by_id:
        needed.add(GUEST_INPUT_PREPARATION_JOB)
    builds = [lane_for(job, definitions) for job in definitions.jobs
              if job.kind == BUILD and (job.id in needed or expression is None or expression.search(job.id))]
    named = files_by_job(snapshot)
    inputs = {lane.identity: frozenset(named.get(lane.identity, {})) for lane in builds}
    return builds + lanes, inputs




def choose_lanes(lane_states: dict[str, dict], running: dict[str, dict], free: int,
                 rng: random.Random) -> list[str]:
    """Offers idle jobs globally lowest-streak first (VM jobs break ties at equal streak because
    guest runs take minutes vs. ~20s, never outranking a lower streak; remaining ties random). Pool
    decides how many run at once.
    """

    if free <= 0:
        return []
    candidates = [
        (state["streak"], identity)
        for identity, state in lane_states.items()
        if state["status"] == "idle" and identity not in running
    ]
    chosen: list[str] = []
    while candidates and len(chosen) < free:
        lowest = min(streak for streak, _ in candidates)
        tied = [identity for streak, identity in candidates if streak == lowest]
        vm_tied = [identity for identity in tied if lane_states[identity]["family"] == "vm"]
        identity = rng.choice(vm_tied or tied)
        chosen.append(identity)
        candidates = [entry for entry in candidates if entry[1] != identity]
    return chosen


@dataclass(frozen=True)
class Verdict:
    outcome: str  # passed | failed | host
    reason: str


def classify(exit_code: int, termination: str, log_tail: str, oom_evidence: bool,
             exhausted: str | None) -> Verdict:
    """Only disk exhaustion, whole-host OOM (host_oom), and VM preflight unusable QEMU or /dev/kvm
    status are host conditions; deadlines, load/slowness, unexplained kills, and job/test
    memory-ceiling kills are check failures.
    """

    if termination == "deadline":
        return Verdict("failed", "the job ran longer than the hunt's cap and was stopped; decide from the "
                                 "log whether it hung or only crawled, and note that a check which cannot "
                                 "finish under load is not robust")
    if exhausted:
        return Verdict("host", exhausted)
    if "No space left on device" in log_tail:
        return Verdict("host", "the run reported that its filesystem has no space left")
    if exit_code == VM_PREFLIGHT_UNUSABLE_STATUS:
        return Verdict("host", "the VM preflight reported that QEMU or /dev/kvm is unusable (status 78)")
    if exit_code == 0:
        return Verdict("passed", "")
    if exit_code == 128 + signal.SIGKILL and oom_evidence:
        return Verdict("host", "the kernel's out-of-memory killer took the job's process")
    if termination == "cancelled":
        return Verdict("failed", "the run was cancelled before it finished")
    return Verdict("failed", f"exit status {exit_code}")


LIBTEST_FAILED = re.compile(r"^test (\S+) \.\.\. FAILED\s*$", re.M)
LIBTEST_FAILURES_SECTION = re.compile(r"^failures:\n((?:    \S+\n)+)", re.M)
UNITTEST_FAILED = re.compile(r"^(?:FAIL|ERROR): (\S+) \(([\w.]+)\)", re.M)
# The summary's "Last causal boundary" line says "case/failed at case.<mode>.<case>"
# and its "Recent actions" list says "case/failed case.<mode>.<case>".
VM_CASE_BOUNDARY = re.compile(r"case/(?:failed|cancelled)(?: at)? case\.([\w-]+)\.([\w-]+)")
VM_REPORTED = re.compile(r"^What the run reported:\n((?:  .*\n?)+)", re.M)


def failing_check_names(family: str, log_text: str, vm_summary: str = "") -> list[str]:

    names: list[str] = []

    def add(name: str) -> None:
        if name and name not in names:
            names.append(name)

    if family == "vm":
        for mode, case in VM_CASE_BOUNDARY.findall(vm_summary or log_text):
            add(f"{mode}/{case}")
        return names
    # A tests or check job runs Rust tests, Python tests or both: read both.
    for name in LIBTEST_FAILED.findall(log_text):
        add(name)
    for section in LIBTEST_FAILURES_SECTION.findall(log_text):
        for line in section.splitlines():
            add(line.strip())
    for method, qualified in UNITTEST_FAILED.findall(log_text):
        add(qualified if qualified.endswith(method) else f"{qualified}.{method}")
    return names


def vm_reported(vm_summary: str) -> str:
    match = VM_REPORTED.search(vm_summary)
    return match.group(1).strip() if match else ""




def write_json_atomically(path: Path, document: object) -> None:
    temporary = path.with_name(path.name + ".tmp")
    atomic_file.write_text(temporary, json.dumps(document, indent=1, sort_keys=True), encoding="utf-8")
    os.replace(temporary, path)


def read_json(path: Path) -> dict:
    return json.loads(path.read_text(encoding="utf-8"))


def tail(text: str, lines: int = LOG_TAIL_LINES) -> str:
    return "\n".join(text.splitlines()[-lines:])


def read_text_tail(path: Path, lines: int = LOG_TAIL_LINES, max_bytes: int = 256 * 1024) -> str:
    try:
        with path.open("rb") as handle:
            handle.seek(0, os.SEEK_END)
            size = handle.tell()
            handle.seek(max(0, size - max_bytes))
            data = handle.read().decode("utf-8", errors="replace")
    except OSError:
        return ""
    return tail(data, lines)


def git_head(root: Path) -> str:
    completed = subprocess.run(["git", "-C", str(root), "rev-parse", "--verify", "HEAD"],
                               capture_output=True, text=True, check=False)
    if completed.returncode != 0:
        raise HuntError(f"git rev-parse HEAD failed in {root}: {completed.stderr.strip()}")
    return completed.stdout.strip()


def git_output(root: Path, *arguments: str) -> str:
    completed = subprocess.run(["git", "-C", str(root), *arguments], capture_output=True, text=True, check=False)
    if completed.returncode != 0:
        raise HuntError(f"git {' '.join(arguments)} failed in {root}: {completed.stderr.strip()}")
    return completed.stdout.strip()


def hunt_home(root: Path) -> Path:

    common = Path(git_output(root, "rev-parse", "--path-format=absolute", "--git-common-dir"))
    return common / HOME_RELATIVE


def is_hunt_worktree(root: Path) -> bool:
    """True if root is a linked worktree rather than the canonical checkout; the hunt
    force-checks-out new canonical commits, which would discard user edits.
    """

    git_directory = Path(git_output(root, "rev-parse", "--path-format=absolute", "--git-dir"))
    common = Path(git_output(root, "rev-parse", "--path-format=absolute", "--git-common-dir"))
    return git_directory.resolve() != common.resolve()


def follow_canonical(root: Path, branch: str, *, target: str | None = None) -> str:

    target = target or git_output(root, "rev-parse", "--verify", f"refs/heads/{branch}^{{commit}}")
    if git_head(root) != target:
        git_output(root, "checkout", "--quiet", "--detach", "--force", target)
    return target


def is_ancestor(root: Path, ancestor: str, descendant: str) -> bool:
    completed = subprocess.run(["git", "-C", str(root), "merge-base", "--is-ancestor", ancestor, descendant],
                               capture_output=True, check=False)
    return completed.returncode == 0


def read_control_file(path: Path) -> dict | None:

    try:
        with path.open("rb") as handle:
            data = handle.read(MAX_CONTROL_FILE_BYTES + 1)
    except OSError:
        return None
    if len(data) > MAX_CONTROL_FILE_BYTES:
        return None
    try:
        document = json.loads(data.decode("utf-8"))
    except (UnicodeDecodeError, ValueError):
        return None
    return document if isinstance(document, dict) else None


def exhausted_filesystem(paths: list[Path]) -> str | None:
    for path in paths:
        try:
            statistics_ = os.statvfs(path)
        except OSError:
            continue
        free = statistics_.f_bavail * statistics_.f_frsize
        if free < MINIMUM_FREE_BYTES:
            return (f"the filesystem holding {path} has {free // 1024 ** 2} MiB free, below the "
                    f"{MINIMUM_FREE_BYTES // 1024 ** 2} MiB a job needs")
    return None


#: Matches kernel cgroup OOM kills at a job or test memory ceiling
#: (test_job_model.JOB_MEMORY_CEILING_BYTES, rust_test_runtime.TEST_MEMORY_CEILING_BYTES); these
#: count as check failures, never host OOM.
OWN_CEILING_KILL = re.compile(
    r"oom-kill:constraint=CONSTRAINT_MEMCG,.*\boom_memcg=[^,]*/"
    r"(?:seeddesk-background-work\.service/job-\d+|sdscheduler[^,/]*|sdsjobs[^,/]*\.slice/sds-run-[^,/]*\.service)(?:/[^,]*)?,")


def host_oom(kernel_log: str) -> bool:

    return any("Out of memory: Killed process" in line
               or "oom-kill:" in line and not OWN_CEILING_KILL.search(line)
               for line in kernel_log.splitlines())


def oom_evidence(started: float, finished: float) -> bool:
    try:
        completed = subprocess.run(
            ["journalctl", "-k", "-o", "cat", "--no-pager",
             "--since", f"@{int(started) - 5}", "--until", f"@{int(finished) + 5}"],
            capture_output=True, text=True, timeout=30, check=False)
    except (OSError, subprocess.TimeoutExpired):
        return False
    if completed.returncode != 0:
        return False
    return host_oom(completed.stdout)


def host_sample() -> dict:
    sample: dict = {}
    try:
        sample["load_1m"] = float(Path("/proc/loadavg").read_text().split()[0])
    except (OSError, ValueError, IndexError):
        pass
    sample["cpus"] = os.cpu_count() or 0
    try:
        for line in Path("/proc/pressure/io").read_text().splitlines():
            if line.startswith("full"):
                sample["io_pressure_full_avg60"] = float(re.search(r"avg60=([\d.]+)", line).group(1))
    except (OSError, AttributeError, ValueError):
        pass
    try:
        for line in Path("/proc/meminfo").read_text().splitlines():
            if line.startswith("MemAvailable:"):
                sample["memory_available_gib"] = round(int(line.split()[1]) / 1024 ** 2, 1)
    except (OSError, ValueError, IndexError):
        pass
    return sample


def format_host_sample(sample: dict) -> str:
    parts = []
    if "load_1m" in sample:
        parts.append(f"load {sample['load_1m']:.1f} on {sample.get('cpus', '?')} CPUs")
    if "io_pressure_full_avg60" in sample:
        parts.append(f"I/O pressure full avg60 {sample['io_pressure_full_avg60']:.1f}%")
    if "memory_available_gib" in sample:
        parts.append(f"{sample['memory_available_gib']} GiB memory available")
    return ", ".join(parts) or "unmeasured"


def format_duration(seconds: float) -> str:
    seconds = max(0, int(seconds))
    hours, remainder = divmod(seconds, 3600)
    minutes, secs = divmod(remainder, 60)
    if hours:
        return f"{hours}h{minutes:02d}m"
    if minutes:
        return f"{minutes}m{secs:02d}s"
    return f"{secs}s"


def format_clock(epoch: float | None) -> str:
    if not epoch:
        return "-"
    return time.strftime("%Y-%m-%d %H:%M:%S", time.localtime(epoch))




def indent(text: str, prefix: str = "  ") -> str:
    return "\n".join(prefix + line for line in text.splitlines()) if text else prefix + "(empty)"


def render_failure_report(record: dict) -> str:
    lines = []
    number = record["number"]
    kind = record["kind"]
    if kind == "build":
        lane = record["lane"]
        lines.append(f"Flake hunt report #{number:04d}: build job {lane['identity']} failed for commit "
                     f"{record['commit'][:9]}")
        lines.append(f"Job:       {lane['description']}")
        lines.append(f"Run:       #{record['run']}, {record['reason']}")
        lines.append(f"Runner:    {record.get('runner') or 'local'}")
        lines.append(f"Log:       {record['log']}")
        lines.append("Explore only: this build and the jobs reading its outputs wait until explicitly reset or "
                     "a new hunt starts. Every other job keeps running; no repair chat starts."
                     if record.get("mode") == "explore_only" else
                     "The jobs that read this build's outputs wait until canonical moves; every other job keeps "
                     "running. Once the repair lands, the hunt builds again on its own.")
        lines.append("")
        lines.append("Log tail:")
        lines.append(indent(record.get("log_tail", "")))
        lines.append("Command:")
        lines.append(indent(" ".join(lane["command"])))
        return "\n".join(lines) + "\n"
    if kind == "host":
        lines.append(f"Flake hunt report #{number:04d}: a host condition is holding the hunt")
        lines.append(f"Condition: {record['reason']}")
        lines.append(f"Runner:    {record.get('runner') or 'local'}")
        lines.append("This is one of the three host conditions the hunt recognises: no disk space,")
        lines.append("the kernel's out-of-memory killer, or an unusable QEMU or /dev/kvm.")
        lines.append("It is not a test failure and no streak changed.")
        lines.append("Load, pressure, slowness and timeouts are never host conditions.")
        lines.append("The hunt resumes on its own once the condition clears.")
        return "\n".join(lines) + "\n"
    if kind == "stuck":
        return render_stuck_report(record)
    lane = record["lane"]
    lines.append(f"Flake hunt report #{number:04d}: job {lane['identity']} failed")
    lines.append(f"Job:       {lane['description']}")
    lines.append(f"Commit:    {record['commit'][:9]} (canonical when the run started)")
    lines.append(f"Run:       #{record['run']}, started {format_clock(record['started'])}, "
                 f"ran {format_duration(record['duration'])}, {record['reason']}")
    lines.append(f"Runner:    {record.get('runner') or 'local'}")
    lines.append(f"Streak:    was {record['streak_before']} (passing runs in a row before this one); this job "
                 f"has failed {record['lane_failures']} of {record['lane_runs']} runs in this hunt")
    names = record.get("check_names") or []
    lines.append("Harness names for the declaration line (\"I hit a flaky test: <name>\"):")
    if names:
        lines.extend(f"  {name}" for name in names)
    else:
        lines.append(f"  (none parsed from the output; use the job identity {lane['identity']})")
    lines.append("Artifacts:")
    lines.append(f"  log:       {record['log']}")
    for path in record.get("vm_artifacts", ()):
        lines.append(f"  VM run:    {path}")
    if record.get("vm_reported"):
        lines.append("What the VM run reported:")
        lines.append(indent(record["vm_reported"]))
    if record.get("vm_summary"):
        lines.append("VM failure summary (failure-summary.txt, first lines):")
        lines.append(indent("\n".join(record["vm_summary"].splitlines()[:25])))
    lines.append("Log tail:")
    lines.append(indent(record.get("log_tail", "")))
    lines.append(f"Host at the time: {format_host_sample(record.get('host', {}))}")
    lines.append("Load, pressure and slowness are never the explanation; a check must survive them.")
    lines.append("If a commit whose gate never ran this job caused the failure, the repair also widens that "
                 "file's tjm.json entry so it names this job; the check history shows which jobs each gate ran.")
    if record.get("mode") == "explore_only":
        lines.append("Explore only: no repair chat is started. This job stays parked until explicitly reset or "
                     "a new hunt starts. This report and the failing run are kept for later investigation.")
    else:
        lines.append("The job is parked until its repair lands; it then runs first, at streak 0.")
    lines.append("Command:")
    lines.append(indent(" ".join(lane["command"])))
    return "\n".join(lines) + "\n"


def render_stuck_report(record: dict) -> str:

    lane = record["lane"]
    lines = [f"Flake hunt report #{record['number']:04d}: job {lane['identity']} looks stuck while it runs"]
    lines.append(f"Job:       {lane['description']}")
    lines.append(f"Commit:    {record['commit'][:9]} (canonical when the run started)")
    usual = record.get("usual")
    if usual:
        compared = f"; it usually passes in {format_duration(usual)}"
    elif lane.get("family") == BUILD:
        compared = "; a build has no usual duration, so only silence flags it"
    else:
        compared = "; never measured passing"
    lines.append(f"Run:       #{record['run']}, started {format_clock(record['started'])}, running for "
                 f"{format_duration(record['elapsed'])}{compared}")
    lines.append("Why it looks stuck: " + "; ".join(record.get("stuck", [])) + ".")
    flagged_with = record.get("flagged_with") or []
    if flagged_with:
        lines.append(("Flagged in the same check for the same reason, and saved for later, "
                      if record.get("mode") == "explore_only" else
                      "Flagged in the same check for the same reason, and handed to the same repair chat, ")
                     + "because one cause often stops several runs at once: "
                     + ", ".join(f"{other['job']} (report #{other['number']:04d})" for other in flagged_with)
                     + ".")
    unfinished = record.get("unfinished") or []
    lines.append("Started and never finished (the harness's names, for the declaration line):")
    if unfinished:
        lines.extend(f"  {name}" for name in unfinished)
    else:
        lines.append(f"  (none reported; use the job identity {lane['identity']})")
    lines.append(f"Runner:    {record.get('runner') or record.get('venue') or 'local'}")
    lines.append(f"Log:       {record['log']}")
    lines.append("Log tail:")
    lines.append(indent(record.get("log_tail", "")))
    lines.append(f"Host at the time: {format_host_sample(record.get('host', {}))}")
    lines.append("The run is still going. Inspect it before anything ends it: its log and SDScheduler status.")
    lines.append("A stuck job is a defect exactly like a failure, deterministic or not. Load, pressure and")
    lines.append("slowness are never the explanation: a check that cannot finish under them has a defect to repair.")
    lines.append("The hunt leaves the run to end by itself or at its cap, and records that end like any other.")
    if record.get("mode") == "explore_only":
        lines.append("Explore only: this report starts no repair chat and is kept for later investigation.")
    lines.append("Command:")
    lines.append(indent(" ".join(lane["command"])))
    return "\n".join(lines) + "\n"


def columns(*values) -> list[int]:
    return [max((len(str(value)) for value in column), default=0) for column in values]


def report_ranges(numbers: list[int]) -> str:
    """Report numbers as runs, so forty waiting reports take one short line: #0001–#0041, #0043."""
    runs: list[list[int]] = []
    for number in sorted(numbers):
        if runs and number == runs[-1][1] + 1:
            runs[-1][1] = number
        else:
            runs.append([number, number])
    return ", ".join(f"#{first:04d}" if first == last else f"#{first:04d}–#{last:04d}" for first, last in runs)


RUST_PANIC = re.compile(r"panicked at ")
COMPILER_ERROR = re.compile(r"^error(\[\w+\])?: ")
RAISED = re.compile(r"^(?:[A-Za-z_]\w*\.)*[A-Z]\w*: \S")
FORMAT_DIFFERENCE = re.compile(r"^Diff in ")
FAILURE_WORDS = re.compile(r"\bfail(?:ed|ure|s)?\b|\berror\b", re.IGNORECASE)
REPORT_NUMBER = re.compile(r"#?(\d{1,6})")


def clip(line: str, width: int = EXCERPT_WIDTH) -> str:
    line = line.strip()
    return line if len(line) <= width else line[:width - 1] + "…"


def failure_excerpt(record: dict) -> list[str]:
    if record.get("kind") == "host":
        return [clip(record.get("reason", ""))]
    if record.get("vm_reported"):
        return [clip(line) for line in record["vm_reported"].splitlines() if line.strip()][:EXCERPT_LINES]
    lines = record.get("log_tail", "").splitlines()
    chosen: list[str] = []

    def add(line: str) -> None:
        line = clip(line)
        if line and line not in chosen:
            chosen.append(line)

    for index, line in enumerate(lines):
        following = lines[index + 1].strip() if index + 1 < len(lines) else ""
        if RUST_PANIC.search(line):
            add(line)
            if following and not following.startswith("note:"):
                add(following)
        elif COMPILER_ERROR.match(line):
            add(line)
            if following.startswith("-->"):
                add(following)
        elif RAISED.match(line) or FORMAT_DIFFERENCE.match(line):
            add(line)
    if not chosen:
        spoken = [line for line in lines if FAILURE_WORDS.search(line)]
        for line in (spoken or [line for line in lines if line.strip()])[-3:]:
            add(line)
    return chosen[:EXCERPT_LINES]


def report_subject(record: dict) -> str:
    if record.get("kind") == "host":
        return "host condition"
    return record.get("lane", {}).get("identity", "?")


def render_report_summary(record: dict, state: dict, handed: bool) -> str:
    number = record["number"]
    kind = record.get("kind")
    hunt_argument = f" --hunt {state['hunt_id']}" if state.get("hunt_id") else ""
    queue = ("saved for later; Explore only" if record.get("mode") == "explore_only"
             else "handed to a repair chat" if handed else "not yet handed to a repair chat")
    lines = []
    if kind == "host":
        lines.append(f"Report #{number:04d} · a host condition held the hunt · {queue}")
        lines.append(f"When:     {format_clock(record.get('queued_at'))}")
        lines.append(f"What:     {record.get('reason', '')}")
        lines.append("It is not a test failure, and no streak changed.")
        return "\n".join(lines) + "\n"
    lane = record["lane"]
    identity = lane["identity"]
    family = "build" if kind == "build" else lane.get("family", "?")
    if kind == "stuck":
        lines.append(f"Report #{number:04d} · {identity} ({family} job) looked stuck while it ran · {queue}")
        lines.append(f"Run:      #{record.get('run', '?')} at commit {record.get('commit', '')[:9]}, started "
                     f"{format_clock(record.get('started'))}, running {format_duration(record.get('elapsed', 0))}")
        lines.append("Why:      " + "; ".join(record.get("stuck", [])))
        for name in (record.get("unfinished") or [])[:5]:
            lines.append(f"Unfinished: {name}")
        lines.append(f"Log:      {record.get('log', '-')}")
        lines.append(f"The whole report: python3 scripts/flake_hunt.py report {number}{hunt_argument} --full")
        return "\n".join(lines) + "\n"
    lines.append(f"Report #{number:04d} · {identity} ({family} job) failed · {queue}")
    commit = record.get("commit", "")[:9]
    head = (state.get("head") or "")[:9]
    moved = f" (HEAD is now {head})" if head and commit and head != commit else " (still HEAD)"
    started = f", started {format_clock(record['started'])}" if record.get("started") else ""
    duration = f", ran {format_duration(record['duration'])}" if record.get("duration") is not None else ""
    lines.append(f"Run:      #{record.get('run', '?')} at commit {commit}{moved}{started}{duration}, "
                 f"{record.get('reason', '')}")
    if kind != "build":
        lines.append(f"Then:     streak {record.get('streak_before', '?')} before this run, which was failure "
                     f"{record.get('lane_failures', '?')} of {record.get('lane_runs', '?')} runs")
    current = state.get("builds" if kind == "build" else "lanes", {}).get(identity)
    if current:
        streak = "" if kind == "build" else f"streak {current['streak']}, "
        status = current["status"]
        if status == "parked":
            status = (f"parked; saved report #{current.get('last_report', 0):04d}"
                      if record.get("mode") == "explore_only" else
                      f"parked until its repair lands (report #{current.get('last_report', 0):04d})")
        lines.append(f"Now:      {streak}failed {current['failures']} of {current['runs']} runs, {status}")
    names = record.get("check_names") or []
    if names:
        lines.append(f"Failed:   {names[0]}")
        lines.extend(f"          {name}" for name in names[1:5])
        if len(names) > 5:
            lines.append(f"          ... and {len(names) - 5} more")
    lines.append("What went wrong:")
    lines.extend(f"  {line}" for line in failure_excerpt(record))
    lines.append(f"Log:      {record.get('log', '-')}")
    for path in record.get("vm_artifacts", ()):
        lines.append(f"VM run:   {path}")
    lines.append(f"The whole report: python3 scripts/flake_hunt.py report {number}{hunt_argument} --full")
    return "\n".join(lines) + "\n"


def render_report_list(records: list[dict], handed: set[int]) -> str:
    if not records:
        return "This hunt has no reports yet.\n"
    rows = []
    for record in records:
        subject = report_subject(record)
        what = (record.get("check_names") or failure_excerpt(record) or [""])[0]
        rows.append((f"#{record['number']:04d}", time.strftime("%H:%M", time.localtime(record.get("queued_at", 0))),
                     "saved" if record.get("mode") == "explore_only"
                     else "handed" if record["number"] in handed else "waiting", subject, clip(what, 120)))
    width = columns(*zip(*rows))
    lines = [f"  {number}  {clock}  {queue:<{width[2]}}  {subject:<{width[3]}}  {what}"
             for number, clock, queue, subject, what in rows]
    lines.append("Summarise one with: python3 scripts/flake_hunt.py report 33 (an unquoted # starts a shell "
                 "comment, so write 33 or '#0033')")
    return "\n".join(lines) + "\n"


def handed_reports(directory: Path, home: Path) -> set[int]:
    """The reports of this hunt the Mutator has handed to a repair chat, as the
    claims record them: each claim lists the reports it took, as
    ``<hunt>#<number>``."""

    prefix = f"{directory.name}#"
    handed: set[int] = set()
    try:
        claims = sorted((home / CLAIMS_DIRECTORY).glob("*.json"))
    except OSError:
        return handed
    for path in claims:
        claim = read_control_file(path) or {}
        keys = claim.get("handled")
        for key in keys if isinstance(keys, list) else ():
            if isinstance(key, str) and key.startswith(prefix) and key[len(prefix):].isdigit():
                handed.add(int(key[len(prefix):]))
    return handed


def running_health(directory: Path, running: dict[str, dict], measured: dict[str, dict],
                   now: float) -> dict[str, dict]:
    """Builds stuck-detection health for running jobs (hung jobs hold slots until the hunt cap):
    elapsed time, baseline duration (none during builds per STUCK_DURATION_FACTOR), SDScheduler
    silence, unfinished progress tests, and stuck reasons.
    """

    health = {}
    for identity, record in running.items():
        if record.get("scheduler_state") == "waiting":
            # Queued in SDScheduler waiting for a worker core: not running yet, so never stuck.
            continue
        if record.get("live_output", True) is not True:
            # No live log progress has been observed from SDScheduler yet.
            continue
        started = float(record.get("started_at", now))
        job = directory / "runs" / f"{int(record.get('run', 0)):06d}" / "job"
        touched = max(started, float(record.get("last_output_at", started)))
        # Uses SDScheduler progress_kinds to spot active build spans (whose duration varies with
        # Cargo reuse) without parsing output; nested tests/vm spans still receive ordinary duration
        # checks.
        kinds = {kind for kind in (record.get("progress_kinds") or ())
                 if isinstance(kind, str) and kind}
        building = (record.get("family") == BUILD
                    or "build" in kinds and not kinds.intersection({"tests", "vm"}))
        seconds = measured.get(identity, {}).get("seconds")
        usual = (float(seconds) if not building
                 and isinstance(seconds, (int, float)) and seconds > 0 else None)
        elapsed = max(0.0, now - started)
        silent = max(0.0, now - touched)
        stuck = []
        rules = []
        if (usual is not None and elapsed > STUCK_DURATION_FACTOR * usual
                and elapsed - usual >= STUCK_MINIMUM_EXCESS_SECONDS):
            stuck.append(f"has run {format_duration(elapsed)}, over twice its usual {format_duration(usual)}")
            rules.append("duration")
        if silent >= STUCK_SILENCE_SECONDS:
            stuck.append(f"has written nothing for {format_duration(silent)}")
            rules.append("silence")
        unfinished_names = [str(name) for name in (record.get("progress_unfinished") or ()) if name][-2:]
        health[identity] = {"elapsed": elapsed, "usual": usual, "silent": silent,
                            "unfinished": unfinished_names,
                            "stuck": stuck, "rules": rules, "venue": record.get("venue"),
                            "log": str(job / LOG_NAME)}
    return health


def measured_durations() -> dict[str, dict]:

    try:
        return sds.read_measurements(ROOT)
    except Exception:  # noqa: BLE001 - the summary never fails for want of them
        return {}


def render_summary(state: dict, now: float | None = None, handed: set[int] = frozenset(),
                   health: dict[str, dict] | None = None) -> str:
    now = now or time.time()
    lanes = state.get("lanes", {})
    builds = state.get("builds", {})
    running = state.get("running", {})
    counters = state.get("counters", {})
    explore_only = state.get("options", {}).get("mode") == "explore_only"
    lines = []
    head = (state.get("head") or "")[:9] or "-"
    # A stopped hunt's clock stopped with it. A hunt stopped before the stop
    # was recorded ends at its last state write, which the stop made.
    stopped = state.get("phase") == "stopped"
    ended = state.get("stopped_at", state.get("written_at", now)) if stopped else now
    uptime = format_duration(ended - state.get("started_at", ended))
    active_running = [record for record in running.values() if record.get("scheduler_state") != "waiting"]
    queued_running = len(running) - len(active_running)
    vm_running = sum(1 for record in active_running if record.get("family") == "vm")
    queued_text = f", {queued_running} queued" if queued_running else ""
    lines.append(f"Flake hunt {state.get('hunt_id', '?')} · HEAD {head} · {state.get('phase', '?')} · "
                 f"{len(active_running)} jobs running{' (' + str(vm_running) + ' VM)' if vm_running else ''}{queued_text}"
                 f" · {'ran' if stopped else 'up'} {uptime}")
    if explore_only:
        lines.append("Explore only: failed jobs stay parked; reports are saved without starting repair chats.")
    offered = state.get("offered")
    if offered and offered.get("job"):
        lines.append(f"Next: {offered['job']}, waiting for the Test Worker Pool because {offered['reason']}")
    elif offered:
        # The scheduler's hunt offers no job of its own while it waits for the
        # host to publish the source: only why it waits is known.
        lines.append(f"Next: {offered['reason']}")
    if builds:
        statuses = [build["status"] for build in builds.values()]
        parts = [f"{statuses.count(status)} {status}" for status in ("built", "running", "stale", "failed")
                 if statuses.count(status)]
        lines.append(f"Builds for {head}: " + ", ".join(parts))
        failed = [identity for identity, build in builds.items() if build["status"] == "failed"]
        if failed:
            label = "Failed builds, parked until reset: " if explore_only else "Failed builds, whose jobs wait for canonical to move: "
            lines.append(label + ", ".join(failed[:8])
                         + (f" and {len(failed) - 8} more" if len(failed) > 8 else ""))
    waiting = [number for number in state.get("reports", []) if number not in handed]
    lines.append(f"Runs: {counters.get('passed', 0)} passed, {counters.get('failed', 0)} failed, "
                 f"{counters.get('inconclusive', 0)} inconclusive, {counters.get('host', 0)} host conditions "
                 f"· {'reports saved for later' if explore_only else 'reports not yet handed to a repair chat'}: {len(waiting)}"
                 f"{' (' + report_ranges(waiting) + ')' if waiting else ''}")
    host = state.get("host_condition")
    if host:
        lines.append(f"Host condition since {format_clock(host['since'])}: {host['reason']} "
                     f"(launching paused; no streak changed)")
    problem = sorted(
        (identity for identity, lane in lanes.items() if lane["failures"]),
        key=lambda identity: (lanes[identity]["streak"], identity),
    )
    # A build keeps its failures across HEADs like a job, but has no streak:
    # it runs once per commit. It is listed after the jobs, so every failure
    # the Runs line counts is named somewhere below it.
    failed_builds = sorted(identity for identity, build in builds.items() if build.get("failures"))
    lines.append("Problem zones (jobs and builds that failed in this hunt, lowest streak first):")
    if problem or failed_builds:
        rows = []
        for identity in problem:
            lane = lanes[identity]
            note = ""
            if lane["status"] == "parked":
                note = (f", parked; report saved for later (report #{lane.get('last_report', 0):04d})"
                        if explore_only else f", parked until its repair lands (report #{lane.get('last_report', 0):04d})")
            rows.append((identity, f"streak {lane['streak']}", lane["failures"], lane["runs"], note))
        for identity in failed_builds:
            build = builds[identity]
            note = {"failed": ", parked until reset" if explore_only else ", holds its readers until canonical moves",
                    "built": f", built at {head}"}.get(build["status"], f", {build['status']}")
            if build.get("last_report"):
                note += f" (last report #{build['last_report']:04d})"
            rows.append((identity, "build", build["failures"], build["runs"], note))
        shown = rows[:PROBLEM_ZONES_SHOWN]
        width = columns(*zip(*[row[:4] for row in shown]))
        for identity, kind, failures, runs, note in shown:
            lines.append(f"  {identity:<{width[0]}}  {kind:<{width[1]}}  failed "
                         f"{failures:>{width[2]}} of {runs:>{width[3]}} runs{note}")
        if len(rows) > PROBLEM_ZONES_SHOWN:
            lines.append(f"  ... and {len(rows) - PROBLEM_ZONES_SHOWN} more")
    else:
        lines.append("  none yet")
    done = sum(1 for lane in lanes.values() if lane["status"] == "done")
    if done:
        lines.append(f"Done for {head}: {done} checks that answer to the outside world; they run again when "
                     "HEAD moves")
    idle_lowest = sorted(
        (identity for identity, lane in lanes.items() if lane["status"] == "idle"),
        key=lambda identity: (lanes[identity]["streak"], identity),
    )[:8]
    if idle_lowest:
        lines.append("Lowest streaks waiting to run: " + ", ".join(
            f"{identity} {lanes[identity]['streak']}{' (never run)' if not lanes[identity]['runs'] else ''}"
            for identity in idle_lowest))
    lines.append("Kinds:")
    kinds = []
    once_notes = {}
    for family in FAMILIES:
        members = [lane for lane in lanes.values() if lane["family"] == family]
        if not members:
            continue
        # Excludes once-per-commit checks from streak stats so they do not pin the family minimum,
        # listing them afterward; status == "done" handles legacy state files written before once
        # was recorded.
        once = [lane for lane in members if lane.get("once") or lane["status"] == "done"]
        continuous = [lane for lane in members if lane not in once] or members
        streaks = [lane["streak"] for lane in continuous]
        kinds.append((family, len(members), min(streaks), int(statistics.median(streaks)), max(streaks),
                      sum(1 for lane in members if not lane["runs"]), sum(lane["failures"] for lane in members)))
        if once and continuous is not members:
            once_streaks = sorted({lane["streak"] for lane in once})
            span = (f"{once_streaks[0]}" if len(once_streaks) == 1
                    else f"{once_streaks[0]}–{once_streaks[-1]}")
            once_notes[family] = f" · {len(once)} run once per commit, streak {span}"
    if builds:
        records = list(builds.values())
        built = sum(1 for build in records if build["status"] == "built")
        kinds.append((BUILD, len(records), None, None, None, sum(1 for build in records if not build["runs"]),
                      sum(build.get("failures", 0) for build in records)))
        once_notes[BUILD] = f" · {built} built for {head}"
    if kinds:
        width = columns(*zip(*[tuple("" if value is None else value for value in row) for row in kinds]))
        for row in kinds:
            family, count, lowest, median, highest, never, failures = (
                f"{value:<{width[0]}}" if index == 0 else f"{'' if value is None else value:>{width[index]}}"
                for index, value in enumerate(row))
            streaks = ("runs once per commit" if row[0] == BUILD
                       else f"streak min {lowest} / median {median} / max {highest}")
            lines.append(f"  {family}  {count} jobs · {streaks} · "
                         f"{never} never run · {failures} failures{once_notes.get(row[0], '')}")
    if running:
        health = health or {}

        def usually(identity: str) -> str:
            usual = health.get(identity, {}).get("usual")
            return f", usually {format_duration(usual)}" if usual else ""

        oldest = sorted(running.items(), key=lambda item: item[1]["started_at"])
        lines.append("Running: " + ", ".join(
            f"{identity} ({format_duration(now - record['started_at'])}{usually(identity)})"
            for identity, record in oldest))
        stuck = [(identity, health[identity]) for identity, _ in oldest if health.get(identity, {}).get("stuck")]
        for identity, found in stuck:
            detail = "; ".join(found["stuck"])
            if found["unfinished"]:
                detail += "; unfinished: " + ", ".join(clip(name, 120) for name in found["unfinished"])
            reported = running[identity].get("stuck_report")
            runner = f" on {found['venue']}" if found.get("venue") else ""
            lines.append(f"Stuck? {identity}{runner} {detail}. Inspect it while it runs: its log {found['log']}."
                         + (f" Report #{reported:04d} hands it to a repair chat." if reported else ""))
    return "\n".join(lines) + "\n"




DEFAULT_MAX_CONCURRENT = 4
DEFAULT_MAX_WAVES = 4
DEFAULT_WAVE_SIZE = 192
DEFAULT_PIPELINE_LOW_WATER = 16
TICK_SECONDS = 1.0


class Hunt:
    def __init__(self, directory: Path, *, root: Path, options: dict, home: Path | None = None, head_reader=None,
                 inventory=None, ancestor=None, rng: random.Random | None = None, clock=time.time, requester=None,
                 measurements=None, repositories_reader=None):
        self.directory = directory
        self.root = root
        self.options = options
        self.explore_only = options.get("mode", "repair") == "explore_only"
        #: Where the claims live; they outlive every hunt.
        self.home = home or directory.parent.parent
        branch = options.get("branch")
        self.head_reader = head_reader or (
            (lambda: follow_canonical(root, branch)) if branch else (lambda: git_head(root)))
        self.inventory = inventory or (lambda head: derive_lanes(root, head, options.get("select")))
        self.repositories_reader = repositories_reader or repository_identity
        self.ancestor = ancestor or (lambda older, newer: is_ancestor(root, older, newer))
        self.measurements = measurements or measured_durations
        self.rng = rng or random.Random()
        self.clock = clock
        self.stop_requested = False
        self._stop_wake_w: int | None = None
        self.lanes: dict[str, Lane] = {}
        self.build_inputs: dict[str, frozenset[str]] = {}
        self.state: dict = {
            "hunt_id": directory.name, "started_at": self.clock(), "root": str(root), "head": None,
            "repositories": "",
            "phase": "starting", "lanes": {}, "builds": {}, "running": {},
            "counters": {"passed": 0, "failed": 0, "inconclusive": 0, "host": 0, "runs": 0},
            "reports": [], "host_condition": None, "offered": None,
            "options": options, "supervisor_pid": os.getpid(),
            "session": options.get("session", ""), "branch": branch or "",
        }
        self.submit_enabled = True
        self.max_concurrent = max(1, int(options.get("max_concurrent", DEFAULT_MAX_CONCURRENT)))
        self.max_waves = min(self.max_concurrent, max(1, int(options.get("max_waves", DEFAULT_MAX_WAVES))))
        self.wave_size = max(1, int(options.get("wave_size", DEFAULT_WAVE_SIZE)))
        self.active_requests: dict[str, dict] = {}
        self.waves: dict[int, dict] = {}
        self.offered: str | None = None
        self.next_run = 1
        self.next_report = 1
        self.passing_runs: list[int] = []
        self.host_pause_until = 0.0
        self.stuck_checked_at = 0.0
        for name in ("runs", "reports", REQUESTS_DIRECTORY):
            (directory / name).mkdir(parents=True, exist_ok=True)


    def write_state(self) -> None:
        self.state["written_at"] = self.clock()
        write_json_atomically(self.directory / STATE_FILE, self.state)

    def log(self, message: str) -> None:
        print(f"{format_clock(self.clock())} {message}", flush=True)


    def publish_start(self, ready_socket: str | None = None) -> None:
        """Publishes the host-visible PID via SO_PEERCRED to the trusted launcher before signalling
        readiness, because jobs retain only namespace-local procfs and mount no host procfs.
        """
        with contextlib.ExitStack() as cleanup:
            peer = None
            pid = os.getpid()
            if ready_socket is not None:
                peer = cleanup.enter_context(socket.socket(socket.AF_UNIX, socket.SOCK_STREAM))
                cleanup.callback(peer.shutdown, socket.SHUT_RDWR)
                peer.connect(ready_socket)
                message = bytearray()
                while len(message) < 32:
                    byte = peer.recv(1)
                    if byte == b"\n":
                        break
                    if not byte:
                        raise HuntError("the hunt launcher ended before acknowledging the supervisor")
                    message.extend(byte)
                else:
                    raise HuntError("the hunt launcher sent an invalid supervisor PID")
                if not message.isdigit() or int(message) <= 1:
                    raise HuntError("the hunt launcher sent an invalid supervisor PID")
                pid = int(message)
            self.state["supervisor_pid"] = pid
            self.state["supervisor_namespace_pid"] = os.getpid()
            atomic_file.write_text(self.directory / PID_FILE, f"{pid}\n", encoding="utf-8")
            self.write_state()
            if peer is not None:
                peer.sendall(b"R")

    def run(self, ready: int | None = None, ready_socket: str | None = None) -> int:
        stop_r, stop_w = os.pipe2(os.O_NONBLOCK | os.O_CLOEXEC)
        self._stop_wake_w = stop_w
        try:
            signal.signal(signal.SIGTERM, self._request_stop)
            signal.signal(signal.SIGINT, self._request_stop)
            signal.signal(signal.SIGHUP, signal.SIG_IGN)
            with live_socket_address(self.directory) as address, socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as live:
                live.bind(address)
                live.listen(1)
                try:
                    self.publish_start(ready_socket)
                    if ready is not None:
                        os.close(ready)
                    self.submit_enabled = True
                    try:
                        self.adopt_head(self.head_reader(), self.repositories_reader())
                        while not self.stop_requested:
                            self.tick()
                            if self.stop_requested:
                                break
                            try:
                                readable, _, _ = select.select([stop_r], [], [], TICK_SECONDS)
                                if readable:
                                    try:
                                        os.read(stop_r, 64)
                                    except OSError:
                                        pass
                            except InterruptedError:
                                pass
                    finally:
                        self.shutdown()
                finally:
                    (self.directory / LIVE_SOCKET).unlink(missing_ok=True)
        finally:
            self._stop_wake_w = None
            os.close(stop_r)
            os.close(stop_w)
        return 0

    def _request_stop(self, _number, _frame) -> None:
        self.stop_requested = True
        wake_w = self._stop_wake_w
        if wake_w is not None:
            try:
                os.write(wake_w, b"\0")
            except OSError:
                pass

    def _cancel_active_requests(self, *, final: bool) -> None:
        cancelled_ids: set[int] = set()
        for req_id in list(self.waves):
            cancelled_ids.add(req_id)
            try:
                sds.cancel(req_id, root=self.root, timeout=5.0)
            except sds.SchedulerError:
                pass
        self.waves.clear()
        for identity, req in list(self.active_requests.items()):
            req_id = int(req["req_id"])
            if req_id not in cancelled_ids:
                cancelled_ids.add(req_id)
                try:
                    sds.cancel(req_id, root=self.root, timeout=5.0)
                except sds.SchedulerError:
                    pass
            self.active_requests.pop(identity, None)
            running = self.state["running"].pop(identity, None)
            if running is not None:
                self.finish_run(identity, running, None, final=final)

    def shutdown(self) -> None:
        self.state["phase"] = "stopping"
        self.state["offered"] = None
        self.write_state()
        self.reap()
        self._cancel_active_requests(final=True)
        self.state["running"] = {}
        self.state["phase"] = "stopped"
        self.state["stopped_at"] = self.clock()
        self.write_state()
        try:
            (self.directory / PID_FILE).unlink()
        except OSError:
            pass


    def adopt_head(self, head: str, repositories: str | None = None) -> None:
        """Reloads jobs on HEAD or asset-repo move, re-arms once-per-HEAD checks, and marks builds
        stale; parked jobs stay parked until release_parked verifies repair landing in claims.
        """
        previous = self.state["head"]
        self.state["head"] = head
        if repositories is not None:
            self.state["repositories"] = repositories
        try:
            self.install_lanes(*self.inventory(head))
        except HuntError as failure:
            self.log(f"the jobs could not be read at {head[:9]}: {failure}")
            if not self.lanes:
                raise
        for lane_state in self.state["lanes"].values():
            if lane_state["status"] == "done":
                lane_state["status"] = "idle"
                lane_state["reason"] = ""
        for build_state in self.state["builds"].values():
            if build_state["status"] != "running" and not (self.explore_only and build_state["status"] == "failed"):
                build_state["status"] = "stale"
                build_state["reason"] = ""
        # Stop admitting queued-but-unstarted jobs from stale-HEAD waves while letting already-running jobs finish.
        current_repos = self.state.get("repositories", "")
        for req_id, wave in list(self.waves.items()):
            if (wave.get("head") != head or wave.get("repositories", "") != current_repos) and not wave.get("stop_requested"):
                try:
                    sds.stop_jobs(req_id, [], stop_admission=True, kill_running=False, root=self.root)
                except sds.SchedulerError:
                    pass
                else:
                    wave["stop_requested"] = True
        named = self.state.get("repositories") or ""
        self.log(f"HEAD {head[:9]}{' (was ' + previous[:9] + ')' if previous else ''}"
                 f"{'; asset repositories ' + named if named else ''}; "
                 f"{len(self.state['lanes'])} jobs, {len(self.state['builds'])} builds")
        self.state["phase"] = "hunting"
        self.write_state()

    def install_lanes(self, lanes: list[Lane], build_inputs: dict[str, frozenset[str]]) -> None:
        self.lanes = {lane.identity: lane for lane in lanes}
        self.build_inputs = dict(build_inputs)
        previous_lanes = self.state["lanes"]
        previous_builds = self.state["builds"]
        lanes_table = {}
        builds_table = {}
        for lane in lanes:
            if lane.family == BUILD:
                record = previous_builds.get(lane.identity) or {
                    "status": "stale", "built_for": "", "built_repositories": "",
                    "runs": 0, "failures": 0, "reason": "", "last_report": 0,
                }
                record["description"] = lane.description
                builds_table[lane.identity] = record
                continue
            record = previous_lanes.get(lane.identity) or {
                "streak": 0, "runs": 0, "failures": 0, "status": "idle", "reason": "",
                "last_outcome": "", "last_run_at": None, "last_report": 0, "parked_at": None,
            }
            record["family"] = lane.family
            record["description"] = lane.description
            record["once"] = lane.once
            lanes_table[lane.identity] = record
        self.state["lanes"] = lanes_table
        self.state["builds"] = builds_table
        write_json_atomically(self.directory / "jobs.json", [lane.record() for lane in lanes])

    def build_ready(self, identity: str) -> bool:

        build = self.state["builds"].get(identity)
        return (build is not None and build["status"] == "built" and build["built_for"] == self.state["head"]
                and build.get("built_repositories") == self.state.get("repositories", "")
                and identity not in self.state["running"])

    def runnable(self, lane: Lane) -> bool:
        return all(self.build_ready(build) for build in lane.builds)

    def readers_running(self, identity: str) -> bool:
        """Whether any running job reads the outputs this build would rewrite."""

        return any(identity in self.lanes[running].builds for running in self.state["running"]
                   if running in self.lanes)

    def startable_builds(self) -> list[str]:

        startable = []
        for identity, build in self.state["builds"].items():
            if build["status"] != "stale" or identity in self.state["running"]:
                continue
            lane = self.lanes[identity]
            if not self.runnable(lane) or self.readers_running(identity):
                continue
            startable.append(identity)
        return startable

    def startable_build_wave(self) -> list[str]:
        """Returns all stale builds for one DAG wave in definition order, including transitive
        dependents whose prerequisites are built or in-wave so builds like build-runtime share one
        workspace without waiting a wave.
        """

        selected: set[str] = set()
        ordered: list[str] = []
        changed = True
        while changed:
            changed = False
            for identity, build in self.state["builds"].items():
                if identity in selected or build["status"] != "stale" or identity in self.state["running"]:
                    continue
                lane = self.lanes[identity]
                if self.readers_running(identity):
                    continue
                if all(self.build_ready(dep) or dep in selected for dep in lane.builds):
                    selected.add(identity)
                    ordered.append(identity)
                    changed = True
        return ordered


    def claim(self, identity: str) -> dict | None:
        return read_control_file(self.home / CLAIMS_DIRECTORY / f"{identity}.json")

    def release_parked(self) -> None:
        """Unparks jobs whose repair landed in the worktree or whose claim was released; only claims
        settled by Mutator after the job was parked count, ignoring stale claims from prior repairs.
        """

        if self.explore_only:
            return
        head = self.state["head"]
        for identity, lane_state in self.state["lanes"].items():
            if lane_state["status"] != "parked":
                continue
            claim = self.claim(identity)
            if claim is None:
                continue
            parked_at = float(lane_state.get("parked_at") or 0.0)
            try:
                settled = float(claim.get("settled_unix_ms") or 0) / 1000.0
            except (TypeError, ValueError):
                continue
            if settled <= parked_at:
                continue
            state = claim.get("state")
            landed = claim.get("landed_oid")
            if state == "released":
                reason = "its claim was released"
            elif state == "landed" and isinstance(landed, str) and head and self.ancestor(landed, head):
                reason = f"its repair landed in {landed[:9]}"
            else:
                continue
            lane_state["status"] = "idle"
            lane_state["reason"] = ""
            self.log(f"{identity} runs again: {reason}")

    def apply_requests(self) -> None:

        directory = self.directory / REQUESTS_DIRECTORY
        try:
            requests = sorted(directory.glob("*.json"))
        except OSError:
            return
        for path in requests:
            request = read_control_file(path)
            try:
                path.unlink()
            except OSError:
                pass
            if request is None or request.get("action") != "reset":
                continue
            identity = request.get("job")
            lane_state = self.state["lanes"].get(identity) if isinstance(identity, str) else None
            if lane_state is None:
                build_state = self.state["builds"].get(identity) if isinstance(identity, str) else None
                if build_state is not None and build_state["status"] == "failed":
                    build_state["status"] = "stale"
                    build_state["reason"] = ""
                    self.log(f"{identity} was reset from the panel; it builds again")
                continue
            lane_state["streak"] = 0
            if lane_state["status"] == "parked":
                lane_state["status"] = "idle"
                lane_state["reason"] = ""
            self.log(f"{identity} was reset from the panel; it runs again at streak 0")

    def report_stuck(self) -> None:
        """Files one stuck report per live run for repair inspection, skipping runs started before
        canonical moved and sharing a group across co-flagged runs so Mutator hands one cause to one
        repair chat.
        """

        now = self.clock()
        if now - self.stuck_checked_at < STUCK_CHECK_SECONDS or not self.state["running"]:
            return
        self.stuck_checked_at = now
        health = running_health(self.directory, self.state["running"], self.measurements(), now)
        groups: dict[tuple[str, ...], list[str]] = {}
        for identity, found in health.items():
            running = self.state["running"].get(identity)
            lane = self.lanes.get(identity)
            if (running is None or lane is None or not found["stuck"] or running.get("stuck_report")
                    or running.get("head") != self.state["head"]
                    or running.get("repositories", "") != self.state.get("repositories", "")):
                continue
            groups.setdefault(tuple(found["rules"]), []).append(identity)
        for members in groups.values():
            first = self.next_report
            numbers = {identity: first + offset for offset, identity in enumerate(members)}
            for identity in members:
                found = health[identity]
                running = self.state["running"][identity]
                stuck_log_tail = read_text_tail(Path(found["log"]))
                if not stuck_log_tail and running.get("sdscheduler_id") is not None:
                    live_text = sds.read_log(int(running["sdscheduler_id"]), identity, root=self.root)
                    if live_text:
                        stuck_log_tail = tail(live_text)
                number = self.queue_report({
                    "kind": "stuck", "lane": self.lanes[identity].record(), "commit": running.get("head") or "",
                    "run": running["run"], "started": running["started_at"], "elapsed": found["elapsed"],
                    "usual": found["usual"], "silent": found["silent"], "stuck": found["stuck"],
                    "unfinished": found["unfinished"], "venue": found.get("venue"), "log": found["log"],
                    "log_tail": stuck_log_tail, "host": host_sample(),
                    "check_names": found["unfinished"], "group": f"stuck-{first:04d}",
                    "flagged_with": [{"job": other, "number": numbers[other]}
                                     for other in members if other != identity],
                })
                running["stuck_report"] = number
                self.log(f"run #{running['run']} {identity} looks stuck ({'; '.join(found['stuck'])}); "
                         f"report #{number:04d}")


    def tick(self) -> None:
        self.reap()
        self.check_host()
        self.apply_requests()
        try:
            head = self.head_reader()
        except HuntError as failure:
            self.log(f"cannot read HEAD: {failure}")
            head = self.state["head"]
        try:
            repositories = self.repositories_reader()
        except HuntError as failure:
            self.log(f"cannot read the asset repositories: {failure}")
            repositories = self.state.get("repositories", "")
        if head != self.state["head"] or repositories != self.state.get("repositories", ""):
            self.adopt_head(head, repositories)
        self.release_parked()
        self.report_stuck()
        self.launch()
        self.write_state()

    def check_host(self) -> None:
        now = self.clock()
        condition = self.state.get("host_condition")
        exhausted = exhausted_filesystem([self.directory, self.root])
        if exhausted:
            if condition is None:
                self.note_host_condition(exhausted, now)
            else:
                condition["reason"] = exhausted
            self.host_pause_until = max(self.host_pause_until, now + HOST_PAUSE_SECONDS)
        elif condition is not None and now >= self.host_pause_until:
            self.log("host condition cleared")
            self.state["host_condition"] = None

    def note_host_condition(self, reason: str, now: float, runner: str = "local") -> None:
        self.state["host_condition"] = {"since": now, "reason": reason}
        self.host_pause_until = max(self.host_pause_until, now + HOST_PAUSE_SECONDS)
        self.log(f"host condition: {reason}")
        self.queue_report({"kind": "host", "reason": reason, "runner": runner})

    def _submit_wave(self, batch: list[Lane], *, kind: str) -> bool:
        if not batch:
            return False
        job_ids = [lane.identity for lane in batch]
        try:
            reply = sds.submit(
                self.root,
                jobs=job_ids,
                dirty=False,
                ignore_proofs=True,
                record_proofs=False,
                queue=sds.MAIN_QUEUE,
                priority=[sds.APP_TIER_MUTATOR, sds.TIER_FLAKE_HUNT],
                request_kind="flake_hunt",
                replaceable=False,
                expand_dependencies=False,
                assets=sds.asset_entries(self.root, include_base=False),
                root=self.root,
            )
        except sds.SchedulerError as error:
            self.state["offered"] = {"job": job_ids[0], "reason": str(error)}
            return False
        req_id = int(reply["id"])
        now = self.clock()
        self.waves[req_id] = {
            "kind": kind,
            "identities": set(job_ids),
            "head": self.state["head"],
            "repositories": self.state.get("repositories", ""),
            "waiting_count": len(batch),
            "stop_requested": False,
        }
        first_run = self.next_run
        for lane in batch:
            number = self.next_run
            self.next_run += 1
            job_dir = self.directory / "runs" / f"{number:06d}" / "job"
            job_dir.mkdir(parents=True, exist_ok=True)
            self.active_requests[lane.identity] = {"req_id": req_id, "run": number, "lane": lane}
            self.state["running"][lane.identity] = {
                "run": number,
                "family": lane.family,
                "head": self.state["head"],
                "repositories": self.state.get("repositories", ""),
                "pid": None,
                "started_at": now,
                "last_output_at": now,
                "venue": "local",
                "live_output": True,
                "scheduler_state": "waiting",
                "sdscheduler_id": req_id,
            }
            if lane.family == BUILD:
                self.state["builds"][lane.identity]["status"] = "running"
            else:
                self.state["lanes"][lane.identity]["status"] = "running"
        self.offered = None
        self.state["offered"] = None
        if len(batch) == 1:
            self.log(f"run #{first_run} {batch[0].identity} submitted (SDScheduler request #{req_id})")
        else:
            preview = ", ".join(job_ids[:4]) + (f", +{len(job_ids) - 4} more" if len(job_ids) > 4 else "")
            self.log(f"wave #{req_id} submitted ({len(batch)} {kind}: {preview})")
        return True

    def launch(self) -> None:
        """Submits batched waves of stale builds or lowest-streak lanes to SDScheduler so runners
        saturate cores while sharing one workspace and prerequisite build per machine instead of
        cloning/rebuilding per lane.
        """
        if not self.submit_enabled:
            return
        if self.state["phase"] != "hunting" or self.clock() < self.host_pause_until:
            self.state["offered"] = None
            return
        while len(self.waves) < self.max_waves:
            builds = self.startable_build_wave()
            if builds:
                batch = [self.lanes[identity] for identity in builds]
                if not self._submit_wave(batch, kind="builds"):
                    return
                continue
            # Pipeline the next lane wave once existing lane waves drop to a small waiting tail,
            # so the next wave's workspace and prerequisite builds warm up before cores go idle.
            low_water = min(DEFAULT_PIPELINE_LOW_WATER, self.wave_size // 4)
            if any(wave["kind"] == "lanes" and wave.get("waiting_count", 0) > low_water
                   for wave in self.waves.values()):
                return
            lanes = self.next_lane_batch(self.wave_size)
            if not lanes:
                self.offered = None
                self.state["offered"] = None
                return
            self._submit_wave(lanes, kind="lanes")
            return

    def next_lane_batch(self, limit: int) -> list[Lane]:
        """Choose up to `limit` runnable lowest-streak lanes, preserving `self.offered` tie stability."""
        if limit <= 0:
            return []
        running = self.state["running"]
        runnable = {identity: state for identity, state in self.state["lanes"].items()
                    if self.runnable(self.lanes[identity])}
        first = choose_lanes(runnable, running, 1, self.rng)
        if not first:
            return []
        kept = runnable.get(self.offered) if self.offered not in running else None
        choice = runnable[first[0]]
        if kept is not None and kept["status"] == "idle" and kept["streak"] == choice["streak"] \
                and (kept["family"] == "vm") == (choice["family"] == "vm"):
            chosen = [self.offered]
        else:
            chosen = [first[0]]
        if limit > 1:
            already = dict(running)
            already[chosen[0]] = {"family": runnable[chosen[0]]["family"]}
            chosen.extend(choose_lanes(runnable, already, limit - 1, self.rng))
        return [self.lanes[identity] for identity in chosen]

    def next_lane(self) -> Lane | None:
        builds = self.startable_builds()
        if builds:
            return self.lanes[builds[0]]
        batch = self.next_lane_batch(1)
        return batch[0] if batch else None

    def _materialize_job_log(
        self,
        req_id: int,
        identity: str,
        entry: dict | None,
        entries: dict[str, dict],
        dest: Path,
        *,
        job_state: str,
    ) -> None:
        if entry is not None:
            runner = str(entry.get("runner") or "local")
            local_raw = entry.get("local_log")
            local_truncated = bool(entry.get("local_log_truncated"))
            log_raw = (
                (local_raw if not local_truncated else None)
                or (entry.get("log") if runner == "local" else None)
            )
            if log_raw:
                source = Path(str(log_raw))
                try:
                    if source.is_file() and source.stat().st_size > 0:
                        with source.open("rb") as src_handle, atomic_file.replacing(dest, "wb") as dst_handle:
                            shutil.copyfileobj(src_handle, dst_handle)
                        return
                except OSError:
                    pass
            first_window = sds.read_log_window(req_id, identity, 0, root=self.root)
            if first_window is not None and first_window["size"] > 0:
                try:
                    written = 0
                    with atomic_file.replacing(dest, "wb") as dst_handle:
                        reply: dict | None = first_window
                        while reply is not None:
                            chunk = reply["text"].encode("utf-8", "replace")
                            if written < sds.FAILED_JOB_LOG_MAX_BYTES:
                                take = chunk[:sds.FAILED_JOB_LOG_MAX_BYTES - written]
                                dst_handle.write(take)
                                written += len(take)
                            offset = reply["next_offset"]
                            if offset >= reply["size"] or offset == reply["offset"]:
                                break
                            reply = sds.read_log_window(req_id, identity, offset, root=self.root)
                    if written > 0:
                        return
                except OSError:
                    pass
            if local_raw and local_truncated:
                mirror = Path(str(local_raw))
                try:
                    if mirror.is_file() and mirror.stat().st_size > 0:
                        with mirror.open("rb") as src_handle, atomic_file.replacing(dest, "wb") as dst_handle:
                            shutil.copyfileobj(src_handle, dst_handle)
                        return
                except OSError:
                    pass
            tail_text = entry.get("log_tail")
            if isinstance(tail_text, str) and tail_text:
                atomic_file.write_text(dest, tail_text, encoding="utf-8", errors="replace")
                return
        ipc_text = sds.read_log(req_id, identity, root=self.root)
        if ipc_text:
            atomic_file.write_text(dest, ipc_text, encoding="utf-8", errors="replace")
            return
        if job_state == "blocked":
            for dep_id, dep_entry in entries.items():
                if dep_id == identity or dep_entry.get("state") != "failed":
                    continue
                dep_text = str(dep_entry.get("log_tail") or "") or (sds.read_log(req_id, dep_id, root=self.root) or "")
                dep_err = str(dep_entry.get("error") or "")
                header = f"Blocked because prerequisite {dep_id} failed"
                if dep_err:
                    header += f" ({dep_err})"
                body = f"{header}.\n\n{dep_text}" if dep_text else f"{header}.\n"
                atomic_file.write_text(dest, body, encoding="utf-8", errors="replace")
                return
        if entry is not None and entry.get("error"):
            atomic_file.write_text(dest, f"{entry['error']}\n", encoding="utf-8", errors="replace")

    def reap(self) -> None:
        if not self.active_requests and not self.waves:
            return
        # Group active identities by SDScheduler request id so each wave requires one status IPC call.
        req_groups: dict[int, list[str]] = {}
        for req_id, wave in list(self.waves.items()):
            req_groups[req_id] = list(wave["identities"])
        for identity, req in list(self.active_requests.items()):
            req_id = int(req["req_id"])
            identities = req_groups.setdefault(req_id, [])
            if identity not in identities:
                identities.append(identity)

        now = self.clock()
        current_head = self.state.get("head", "")
        current_repos = self.state.get("repositories", "")
        for req_id, identities in list(req_groups.items()):
            wave = self.waves.get(req_id)
            if (wave is not None
                    and (wave.get("head") != current_head or wave.get("repositories", "") != current_repos)
                    and not wave.get("stop_requested")):
                try:
                    sds.stop_jobs(req_id, [], stop_admission=True, kill_running=False, root=self.root)
                except sds.SchedulerError:
                    pass
                else:
                    wave["stop_requested"] = True
            try:
                st = sds.status(req_id, root=self.root, auto_start=False)
            except sds.SchedulerUnavailable:
                continue
            except sds.SchedulerError as error:
                if "no request" not in str(error).lower():
                    continue
                self.log(f"wave #{req_id} is no longer known to SDScheduler ({error}); releasing {len(identities)} job(s)")
                self.waves.pop(req_id, None)
                for identity in identities:
                    self.active_requests.pop(identity, None)
                    self.state["running"].pop(identity, None)
                    if identity in self.state["builds"] and self.state["builds"][identity]["status"] == "running":
                        self.state["builds"][identity]["status"] = "stale"
                    elif identity in self.state["lanes"] and self.state["lanes"][identity]["status"] == "running":
                        self.state["lanes"][identity]["status"] = "idle"
                continue
            entries = {str(entry.get("id")): entry for entry in (st.get("jobs") or ())}
            req_state = str(st.get("state", ""))
            req_ended = req_state in ("passed", "failed", "cancelled", "replaced")
            wave_waiting = 0

            for identity in identities:
                entry = entries.get(identity)
                job_state = str(entry.get("state") or "") if entry is not None else ""
                running = self.state["running"].get(identity)

                if not req_ended and job_state in ("", "waiting"):
                    wave_waiting += 1
                    if running is not None:
                        running["scheduler_state"] = "waiting"
                        running["started_at"] = now
                        running["last_output_at"] = now
                    continue

                if not req_ended and job_state == "running":
                    if running is not None:
                        if running.get("scheduler_state") != "running":
                            running["scheduler_state"] = "running"
                            running["started_at"] = now
                            running["last_output_at"] = now
                        runner = str(entry.get("runner") or "local")
                        running["venue"] = runner
                        if isinstance(entry.get("progress_kinds"), list):
                            running["progress_kinds"] = list(entry["progress_kinds"])
                        else:
                            running.pop("progress_kinds", None)
                        if isinstance(entry.get("progress_unfinished"), list):
                            running["progress_unfinished"] = list(entry["progress_unfinished"])
                        else:
                            running.pop("progress_unfinished", None)
                        if "log_bytes" in entry or "log_mtime" in entry:
                            sig = (entry.get("log_bytes"), entry.get("log_mtime"))
                            running["live_output"] = True
                            if running.get("_log_sig") is not None and sig != running.get("_log_sig"):
                                running["last_output_at"] = now
                            running["_log_sig"] = sig
                        elif runner == "local":
                            log_raw = entry.get("local_log") or entry.get("log")
                            if log_raw:
                                try:
                                    st_info = Path(str(log_raw)).stat()
                                    running["live_output"] = True
                                    sig = (st_info.st_size, st_info.st_mtime_ns)
                                    if running.get("_log_sig") is not None and sig != running.get("_log_sig"):
                                        running["last_output_at"] = now
                                    running["_log_sig"] = sig
                                except OSError:
                                    # Log path is unobservable from this sandbox and daemon gave no log_bytes/log_mtime.
                                    running["live_output"] = False
                    continue

                self.active_requests.pop(identity, None)
                if wave is not None:
                    wave["identities"].discard(identity)
                running = self.state["running"].pop(identity, None)
                if running is None:
                    continue
                if entry is not None and entry.get("runner"):
                    running["venue"] = str(entry["runner"])

                if (wave is not None and wave.get("stop_requested")
                        and running.get("scheduler_state") == "waiting"
                        and job_state in ("blocked", "proven", "cancelled", "")):
                    if identity in self.state["builds"]:
                        if self.state["builds"][identity]["status"] == "running":
                            self.state["builds"][identity]["status"] = "stale"
                    elif identity in self.state["lanes"]:
                        if self.state["lanes"][identity]["status"] == "running":
                            self.state["lanes"][identity]["status"] = "idle"
                    continue

                # A dependent build blocked only because a prerequisite build in the same wave failed
                # did not fail on its own; release it back to stale without filing a duplicate report.
                if identity in self.state["builds"] and job_state == "blocked":
                    if self.state["builds"][identity]["status"] == "running":
                        self.state["builds"][identity]["status"] = "stale"
                    continue

                # A lane blocked because a prerequisite build failed never ran; release it back to idle
                # and mark any failed expanded build stale so the next wave rebuilds cleanly.
                if identity in self.state["lanes"] and job_state == "blocked":
                    if self.state["lanes"][identity]["status"] == "running":
                        self.state["lanes"][identity]["status"] = "idle"
                    for dep_id, dep_entry in entries.items():
                        if dep_id not in identities and dep_entry.get("state") == "failed":
                            dep_build = self.state["builds"].get(dep_id)
                            if dep_build is not None and dep_build["status"] == "built":
                                dep_build["status"] = "stale"
                    self.log(f"releasing blocked lane {identity} from wave #{req_id} (prerequisite did not pass)")
                    continue

                job_dir = self.directory / "runs" / f"{running['run']:06d}" / "job"
                job_dir.mkdir(parents=True, exist_ok=True)
                self._materialize_job_log(req_id, identity, entry, entries, job_dir / LOG_NAME, job_state=job_state)
                if job_state == "failed" and entry is not None and entry.get("vm_artifacts"):
                    try:
                        fetched = sds.fetch_artifacts(
                            req_id, identity, dest=job_dir / "vm-artifacts",
                            max_bytes=sds.EVIDENCE_FETCH_MAX_BYTES, root=self.root,
                        )
                        left = sds.omitted_artifacts_line(fetched, entry.get("runner"))
                        if left is not None:
                            self.log(f"run #{running['run']} {identity}'s VM artifacts are fetched. {left}")
                    except sds.SchedulerError as error:
                        self.log(f"run #{running['run']} {identity}'s VM artifacts could not be fetched: {error}")

                if job_state == "passed" or (req_state == "passed" and job_state == ""):
                    ended = Ended(_RunSummary(exit_status=0, passed=True), status=0)
                elif job_state == "cancelled" or req_state in ("cancelled", "replaced"):
                    ended = Ended(_RunSummary(exit_status=143, passed=False, termination="cancelled"), status=143)
                else:
                    log_tail_text = read_text_tail(job_dir / LOG_NAME)
                    raw_exit = entry.get("exit") if entry is not None else None
                    if isinstance(raw_exit, int) and not isinstance(raw_exit, bool):
                        exit_code = raw_exit
                    else:
                        exit_code = 1
                    if "SeedDesk host unusable:" in log_tail_text:
                        exit_code = VM_PREFLIGHT_UNUSABLE_STATUS
                    job_error = str((entry.get("error") if entry is not None else "") or st.get("reason") or "")
                    termination = "deadline" if "time limit" in job_error.lower() else "exited"
                    mem_ceiling = 1 if "memory ceiling" in job_error.lower() else None
                    ended = Ended(
                        _RunSummary(
                            exit_status=exit_code,
                            passed=False,
                            termination=termination,
                            message=job_error,
                            memory_ceiling_bytes=mem_ceiling,
                        ),
                        status=exit_code,
                    )
                self.finish_run(identity, running, ended, final=False)

            if wave is not None:
                wave["waiting_count"] = wave_waiting
                if req_ended or not wave["identities"]:
                    self.waves.pop(req_id, None)

    def read_result(self, running: dict, ended: Ended | None, final: bool) -> dict:
        """What one run's end says, in the words the verdict reads. A run
        that left no verdict was stopped with the hunt, or its runner died."""

        run_directory = self.directory / "runs" / f"{running['run']:06d}"
        document: dict = {"log": str(run_directory / "job" / LOG_NAME), "started": running["started_at"]}
        result = None if ended is None else ended.result
        if result is not None:
            return document | {"exit_code": result.exit_status, "termination": result.termination,
                               "passed": result.passed, "message": result.message,
                               "memory_ceiling_bytes": result.memory_ceiling_bytes}
        status = None if ended is None else ended.status
        if status is None:
            status = -signal.SIGTERM
        return document | {"exit_code": status if status >= 0 else 128 - status,
                           "termination": "cancelled" if final else "runner-lost"}

    def finish_run(self, identity: str, running: dict, ended: Ended | None, final: bool) -> None:
        if running.get("unusable_evidence"):
            # A real pass with unusable source/environment evidence changes no
            # streak. Preserve its actual status; it is none of the three host
            # conditions and must never become a synthetic VM-preflight 78.
            table = self.state["builds"] if identity in self.state["builds"] else self.state["lanes"]
            if identity in table:
                table[identity]["status"] = "stale" if identity in self.state["builds"] else "idle"
                table[identity]["last_outcome"] = "inconclusive"
            self.state["counters"]["inconclusive"] += 1
            self.log(f"run #{running['run']} {identity}: inconclusive, {running['unusable_evidence']}")
            result = self.read_result(running, ended, final)
            write_json_atomically(self.directory / "runs" / f"{running['run']:06d}" / "outcome.json", {
                "identity": identity, "outcome": "inconclusive", "reason": running["unusable_evidence"],
                "exit_code": result.get("exit_code"), "termination": result.get("termination"),
                "started": running["started_at"], "finished": self.clock(), "commit": running.get("head")})
            if not running.get("stuck_report"):
                self.retain_passing_run(running["run"])
            return
        if ended is not None and ended.retry and ended.status == 79:
            # A venue condition is no sample of the job and cannot start a repair.
            for build in self.state["builds"].values():
                if build["status"] != "running":
                    build["status"] = "stale"
            if identity in self.state["builds"]:
                self.state["builds"][identity]["status"] = "stale"
            elif identity in self.state["lanes"]:
                self.state["lanes"][identity]["status"] = "idle"
            self.log(f"run #{running['run']} {identity}: server unavailable; it runs again locally")
            return
        lane = self.lanes.get(identity)
        if identity in self.state["builds"]:
            self.finish_build(identity, running, ended, final)
            return
        lane_state = self.state["lanes"].get(identity)
        run_directory = self.directory / "runs" / f"{running['run']:06d}"
        finished = self.clock()
        result = self.read_result(running, ended, final)
        if lane_state is None or lane is None:
            return
        lane_state["status"] = "idle"
        if final and result.get("termination") in ("cancelled", "runner-lost"):
            self.log(f"run #{running['run']} {identity} stopped with the hunt")
            return
        lane_state["runs"] += 1
        lane_state["last_run_at"] = finished
        self.state["counters"]["runs"] += 1
        log_path = Path(result.get("log") or run_directory / "job" / "output.log")
        log_tail = read_text_tail(log_path)
        log_text = read_text_tail(log_path, 4000, 8 * 1024 * 1024)
        exit_code = int(result.get("exit_code", 1))
        started = float(result.get("started", running["started_at"]))
        # A job that reached its own memory ceiling failed, whatever else the
        # kernel's messages hold; its runner names it.
        own_ceiling = bool(result.get("memory_ceiling_bytes"))
        oom = exit_code == 128 + signal.SIGKILL and not own_ceiling and oom_evidence(started, finished)
        verdict = classify(exit_code, result.get("termination", "exited"), log_tail, oom,
                           exhausted_filesystem([self.directory, self.root]))
        if verdict.outcome == "failed" and own_ceiling:
            verdict = Verdict("failed", str(result.get("message")))
        if verdict.outcome == "passed" and result.get("passed") is False:
            # The job exited cleanly but its runner still judged it failed:
            # a tests or vm job that ran no test proves nothing.
            verdict = Verdict("failed", str(result.get("message") or "the runner judged the run failed"))
        lane_state["last_outcome"] = verdict.outcome
        write_json_atomically(run_directory / "outcome.json", {
            "identity": identity, "outcome": verdict.outcome, "reason": verdict.reason, "exit_code": exit_code,
            "termination": result.get("termination"), "started": started, "finished": finished,
            "commit": running.get("head"),
        })
        if verdict.outcome == "passed":
            lane_state["streak"] += 1
            self.state["counters"]["passed"] += 1
            if (lane.once and running.get("head") == self.state["head"]
                    and running.get("repositories", "") == self.state.get("repositories", "")):
                lane_state["status"] = "done"
                self.log(f"run #{running['run']} {identity} passed; it runs again when HEAD or an asset repository moves")
            else:
                self.log(f"run #{running['run']} {identity} passed; streak {lane_state['streak']}")
            if not running.get("stuck_report"):
                self.retain_passing_run(running["run"])
            return
        if verdict.outcome == "host":
            self.state["counters"]["host"] += 1
            lane_state["runs"] -= 1
            self.state["counters"]["runs"] -= 1
            self.log(f"run #{running['run']} {identity}: host condition, {verdict.reason}")
            if self.state.get("host_condition") is None:
                self.note_host_condition(verdict.reason, finished, running.get("venue") or "local")
            if not running.get("stuck_report"):
                self.retain_passing_run(running["run"])
            return
        started_at_head = running.get("head") or ""
        if started_at_head and self.state["head"] and started_at_head != self.state["head"]:
            # Canonical moved and checked out the worktree under this running job, so a failure says
            # nothing about either commit; mark inconclusive without touching the streak or starting
            # a repair chat.
            lane_state["runs"] -= 1
            self.state["counters"]["runs"] -= 1
            self.state["counters"]["inconclusive"] = self.state["counters"].get("inconclusive", 0) + 1
            lane_state["last_outcome"] = "inconclusive"
            self.log(f"run #{running['run']} {identity} failed while canonical moved from "
                     f"{started_at_head[:9]} to {self.state['head'][:9]} under it; inconclusive, it runs again")
            if not running.get("stuck_report"):
                self.retain_passing_run(running["run"])
            return
        if running.get("repositories", "") != self.state.get("repositories", ""):
            # An asset repository's clone moved, appeared or went while this run
            # was going: the same as canonical moving under it.
            lane_state["runs"] -= 1
            self.state["counters"]["runs"] -= 1
            self.state["counters"]["inconclusive"] = self.state["counters"].get("inconclusive", 0) + 1
            lane_state["last_outcome"] = "inconclusive"
            self.log(f"run #{running['run']} {identity} failed while the asset repositories moved from "
                     f"{running.get('repositories') or 'none'} to {self.state.get('repositories') or 'none'} under it; "
                     "inconclusive, it runs again")
            if not running.get("stuck_report"):
                self.retain_passing_run(running["run"])
            return
        streak_before = lane_state["streak"]
        lane_state["streak"] = 0
        lane_state["failures"] += 1
        lane_state["status"] = "parked"
        lane_state["parked_at"] = finished
        self.state["counters"]["failed"] += 1
        record = {
            "kind": "failure", "lane": lane.record(), "commit": started_at_head, "run": running["run"],
            "started": started, "duration": finished - started, "reason": verdict.reason,
            "streak_before": streak_before, "lane_failures": lane_state["failures"], "lane_runs": lane_state["runs"],
            "log": str(log_path), "log_tail": log_tail, "host": host_sample(),
            "runner": running.get("venue") or "local",
        }
        if lane.family == "vm":
            record.update(self.vm_evidence(run_directory / "job" / "vm-artifacts"))
        record["check_names"] = failing_check_names(lane.family, log_text, record.get("vm_summary", ""))
        number = self.queue_report(record)
        lane_state["last_report"] = number
        lane_state["reason"] = f"report #{number:04d}"
        self.log(f"run #{running['run']} {identity} failed; report #{number:04d}")

    def finish_build(self, identity: str, running: dict, ended: Ended | None, final: bool) -> None:
        """A build ended: its outputs answer to the composition it started at,
        or it failed there and holds its readers until that composition moves."""

        build = self.state["builds"][identity]
        lane = self.lanes[identity]
        run_directory = self.directory / "runs" / f"{running['run']:06d}"
        finished = self.clock()
        result = self.read_result(running, ended, final)
        build["status"] = "stale"
        if final and result.get("termination") in ("cancelled", "runner-lost"):
            self.log(f"run #{running['run']} build {identity} stopped with the hunt")
            return
        build["runs"] += 1
        log_path = Path(result.get("log") or run_directory / "job" / "output.log")
        log_tail = read_text_tail(log_path)
        exit_code = int(result.get("exit_code", 1))
        started = float(result.get("started", running["started_at"]))
        # A job that reached its own memory ceiling failed, whatever else the
        # kernel's messages hold; its runner names it.
        own_ceiling = bool(result.get("memory_ceiling_bytes"))
        oom = exit_code == 128 + signal.SIGKILL and not own_ceiling and oom_evidence(started, finished)
        verdict = classify(exit_code, result.get("termination", "exited"), log_tail, oom,
                           exhausted_filesystem([self.directory, self.root]))
        if verdict.outcome == "failed" and own_ceiling:
            verdict = Verdict("failed", str(result.get("message")))
        built_at = running.get("head") or ""
        if verdict.outcome == "host":
            build["runs"] -= 1
            self.state["counters"]["host"] += 1
            if self.state.get("host_condition") is None:
                self.note_host_condition(verdict.reason, finished, running.get("venue") or "local")
            if not running.get("stuck_report"):
                self.retain_passing_run(running["run"])
            return
        if built_at != self.state["head"]:
            self.log(f"run #{running['run']} build {identity} {verdict.outcome} at {built_at[:9]}, which HEAD has left; "
                     "it builds again at the current HEAD")
            # Inconclusive builds get bounded log retention, never build credit.
            if not running.get("stuck_report"):
                self.retain_passing_run(running["run"])
            return
        if running.get("repositories", "") != self.state.get("repositories", ""):
            self.log(f"run #{running['run']} build {identity} {verdict.outcome} while the asset repositories moved from "
                     f"{running.get('repositories') or 'none'} to {self.state.get('repositories') or 'none'} under it; "
                     "inconclusive, it builds again for the current asset repositories")
            if not running.get("stuck_report"):
                self.retain_passing_run(running["run"])
            return
        if verdict.outcome == "passed":
            build["status"] = "built"
            build["built_for"] = built_at
            build["built_repositories"] = running.get("repositories", "")
            build["built_output_key"] = running.get("output_key")
            self.log(f"run #{running['run']} build {identity} passed")
            if not running.get("stuck_report"):
                self.retain_passing_run(running["run"])
            return
        build["failures"] += 1
        self.state["counters"]["failed"] += 1
        build["status"] = "failed"
        number = self.queue_report({
            "kind": "build", "lane": lane.record(), "commit": built_at, "run": running["run"],
            "reason": verdict.reason, "log": str(log_path), "log_tail": log_tail,
            "runner": running.get("venue") or "local",
        })
        build["last_report"] = number
        build["reason"] = f"report #{number:04d}"
        self.log(f"run #{running['run']} build {identity} failed; report #{number:04d}")

    def vm_evidence(self, fetched_dir: Path | None) -> dict:
        """Reads only SDScheduler-fetched artifacts in this run's fresh isolated fetched_dir; paths
        named in the runner's log are never followed because the log is runner-controlled text.
        """
        evidence: dict = {"vm_artifacts": [], "vm_summary": "", "vm_reported": ""}
        if fetched_dir is None or not fetched_dir.is_dir():
            return evidence
        candidates = []
        if (fetched_dir / "failure-summary.txt").is_file():
            candidates.append(fetched_dir)
        else:
            try:
                sub_dirs = sorted(p for p in fetched_dir.iterdir() if p.is_dir())
            except OSError:
                sub_dirs = []
            for sub in sub_dirs:
                if (sub / "failure-summary.txt").is_file():
                    candidates.append(sub)
            if not candidates and any(fetched_dir.iterdir()):
                candidates.append(fetched_dir)
        for path in candidates:
            evidence["vm_artifacts"].append(str(path))
            summary = path / "failure-summary.txt"
            if summary.exists() and not evidence["vm_summary"]:
                try:
                    evidence["vm_summary"] = summary.read_text(encoding="utf-8", errors="replace")
                    evidence["vm_reported"] = vm_reported(evidence["vm_summary"])
                except OSError:
                    pass
        return evidence

    def retain_passing_run(self, number: int) -> None:
        import shutil

        self.passing_runs.append(number)
        while len(self.passing_runs) > RETAINED_PASSING_RUNS:
            shutil.rmtree(self.directory / "runs" / f"{self.passing_runs.pop(0):06d}", ignore_errors=True)

    def queue_report(self, record: dict) -> int:
        number = self.next_report
        self.next_report += 1
        record["number"] = number
        record["runner"] = str(record.get("runner") or record.get("venue") or "local")
        record["mode"] = "explore_only" if self.explore_only else "repair"
        record["queued_at"] = self.clock()
        reports = self.directory / "reports"
        atomic_file.write_text(reports / f"{number:04d}.txt", render_failure_report(record), encoding="utf-8")
        write_json_atomically(reports / f"{number:04d}.json", record)
        self.state["reports"].append(number)
        self.write_state()
        return number




def home_argument(arguments: argparse.Namespace) -> Path:
    return Path(arguments.home).resolve() if getattr(arguments, "home", None) else hunt_home(ROOT)


def current_hunt(home: Path) -> Path:
    link = home / "current"
    if not link.exists():
        raise HuntError("no hunt has been started here; start one from the Mutator's Flake hunt panel")
    directory = link.resolve()
    if not (directory / STATE_FILE).exists():
        raise HuntError(f"{directory} holds no hunt state")
    return directory


def selected_hunt(home: Path, identity: str | None) -> Path:
    if identity is None:
        return current_hunt(home)
    if not re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9_-]{0,127}", identity):
        raise HuntError("that is not a hunt identity; list retained hunts with scripts/flake_hunt.py hunts")
    directory = home / "hunts" / identity
    if directory.is_symlink() or not (directory / STATE_FILE).is_file():
        raise HuntError(f"no retained hunt named {identity}")
    return directory


def command_hunts(arguments: argparse.Namespace) -> int:
    home = home_argument(arguments)
    hunts = home / "hunts"
    if not hunts.is_dir():
        print("No hunts have been retained here.")
        return 0
    for directory in sorted(hunts.iterdir(), key=lambda path: path.name, reverse=True):
        if not directory.is_dir() or directory.is_symlink():
            continue
        try:
            state = load_state(directory)
        except (OSError, ValueError):
            print(f"{directory.name} · state unreadable")
            continue
        mode = "Explore only" if state.get("options", {}).get("mode") == "explore_only" else "Automatic repair"
        print(f"{directory.name} · {mode} · {state.get('phase', '?')} · "
              f"{len(state.get('reports', []))} reports · commit {(state.get('head') or '')[:9]}")
    print("Read saved reports with: python3 scripts/flake_hunt.py report --hunt ID [NUMBER] [--full]")
    return 0


@contextlib.contextmanager
def live_socket_address(directory: Path):
    # A long repository location is reached through its folder
    # (`unix_socket_address`); clients reach the same path in their namespace.
    with unix_socket_address.address(directory / LIVE_SOCKET) as address:
        yield address


def supervisor_alive(directory: Path) -> bool:
    endpoint = directory / LIVE_SOCKET
    if endpoint.exists():
        # A kernel listener works across PID namespaces. The retained PID is
        # host-visible for the Mutator, never a namespace-local liveness test.
        with live_socket_address(directory) as address, socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as peer:
            peer.setblocking(False)
            try:
                peer.connect(address)
                return True
            except (BlockingIOError, InterruptedError):
                return True
            except OSError:
                return False
    try:
        pid = int((directory / PID_FILE).read_text().strip())
    except (OSError, ValueError):
        return False
    try:
        os.kill(pid, 0)
    except ProcessLookupError:
        return False
    except PermissionError:
        return True
    try:
        return b"flake_hunt" in Path(f"/proc/{pid}/cmdline").read_bytes()
    except OSError:
        return True


def load_state(directory: Path) -> dict:
    return read_json(directory / STATE_FILE)


def prepare_start(arguments: argparse.Namespace, *, by_hand: bool = False) -> tuple[Path, Path] | None:
    """Prepares a hunt worktree, refusing the canonical checkout (which would discard edits on
    checkout) and checking hand_start_refusal for by_hand starts before writing any state.
    """

    if not is_hunt_worktree(ROOT):
        print("The flake hunt runs in its own worktree, never in the canonical checkout. Start it from the "
              "Mutator's Flake hunt panel.", file=sys.stderr)
        return None
    refusal = hand_start_refusal() if by_hand else None
    if refusal is not None:
        print(refusal, file=sys.stderr)
        return None
    home = home_argument(arguments)
    link = home / "current"
    if link.exists():
        try:
            previous = link.resolve()
            if supervisor_alive(previous):
                print(f"A hunt is already running: {previous}. Stop it first.", file=sys.stderr)
                return None
        except OSError:
            pass
    (home / CLAIMS_DIRECTORY).mkdir(parents=True, exist_ok=True)
    hunt_id = f"{time.strftime('%Y%m%d-%H%M%S')}-{os.urandom(3).hex()}"
    directory = home / "hunts" / hunt_id
    directory.mkdir(parents=True, exist_ok=False)
    options = {"select": arguments.select, "cap_hours": dict(DEFAULT_CAP_HOURS),
               "branch": arguments.branch, "session": arguments.session or "", "mode": arguments.mode}
    write_json_atomically(directory / OPTIONS_FILE, options)
    temporary = home / f"current.{os.getpid()}"
    if temporary.is_symlink():
        temporary.unlink()
    os.symlink(Path("hunts") / hunt_id, temporary)
    os.replace(temporary, link)
    return home, directory


def hand_start_refusal() -> str | None:
    """SDScheduler accepts hunt submissions from both Mutator and terminal starts."""
    return None


def command_start(arguments: argparse.Namespace) -> int:
    prepared = prepare_start(arguments, by_hand=True)
    if prepared is None:
        return 1
    home, directory = prepared
    # The supervisor closes its end of this pipe once the hunt's state exists,
    # and a supervisor that dies first closes it too: either ends the wait
    # below at that moment.
    ready, announce = os.pipe()
    try:
        with (directory / "supervisor.log").open("w", encoding="utf-8") as log:  # atomic-write: exempt a live log, appended to as it runs
            subprocess.Popen([sys.executable, "-B", str(Path(__file__).resolve()), "supervise", "--hunt", str(directory),
                              "--home", str(home), "--ready-fd", str(announce)],
                             stdin=subprocess.DEVNULL, stdout=log, stderr=subprocess.STDOUT, start_new_session=True,
                             cwd=ROOT, pass_fds=(announce,))
    finally:
        os.close(announce)
    try:
        select.select([ready], [], [], 30)
    finally:
        os.close(ready)
    print(f"Flake hunt started: {directory}")
    return 0


def command_supervise_start(arguments: argparse.Namespace) -> int:
    prepared = prepare_start(arguments)
    if prepared is None:
        return 1
    home, directory = prepared
    # This is the namespace's long-lived main program. Daemonizing then
    # exiting a launcher would cause bubblewrap to end the whole namespace.
    sys.stdout.flush()
    sys.stderr.flush()
    with (directory / "supervisor.log").open("w", encoding="utf-8") as log:  # atomic-write: exempt a live append-only supervisor log
        os.dup2(log.fileno(), 1)
        os.dup2(log.fileno(), 2)
    return Hunt(directory, root=ROOT, home=home, options=read_json(directory / OPTIONS_FILE)).run(
        ready_socket=arguments.ready_socket)


def command_supervise(arguments: argparse.Namespace) -> int:
    directory = Path(arguments.hunt).resolve()
    home = Path(arguments.home).resolve() if arguments.home else directory.parent.parent
    return Hunt(directory, root=ROOT, home=home, options=read_json(directory / OPTIONS_FILE)).run(
        ready=arguments.ready_fd)


def command_status(arguments: argparse.Namespace) -> int:
    home = home_argument(arguments)
    directory = current_hunt(home)
    state = load_state(directory)
    now = time.time()
    health = running_health(directory, state.get("running", {}), measured_durations(), now)
    print(render_summary(state, now, handed=handed_reports(directory, home), health=health), end="")
    if not supervisor_alive(directory) and state.get("phase") != "stopped":
        print("The supervisor is not running; the hunt ended without stopping cleanly. Read supervisor.log.")
    if arguments.lanes:
        lanes = state.get("lanes", {})
        builds = state.get("builds", {})
        records = list(lanes.values()) + list(builds.values())
        width = columns(list(lanes) + list(builds), [lane["streak"] for lane in lanes.values()],
                        [record["runs"] for record in records], [record["failures"] for record in records])
        streak_width = max(width[1], len("build"))
        for identity in sorted(lanes, key=lambda key: (lanes[key]["streak"], key)):
            lane = lanes[identity]
            print(f"  {identity:<{width[0]}}  streak {lane['streak']:>{streak_width}}  runs {lane['runs']:>{width[2]}}"
                  f"  failed {lane['failures']:>{width[3]}}  "
                  f"{lane['status']}{' ' + lane['reason'] if lane.get('reason') else ''}")
        for identity in sorted(builds):
            build = builds[identity]
            print(f"  {identity:<{width[0]}}  {'build':>{len('streak') + 1 + streak_width}}  runs "
                  f"{build['runs']:>{width[2]}}  failed {build['failures']:>{width[3]}}  "
                  f"{build['status']}{' ' + build['reason'] if build.get('reason') else ''}")
    return 0


def read_reports(directory: Path) -> dict[int, dict]:
    records = {}
    for path in (directory / "reports").glob("*.json"):
        try:
            record = read_json(path)
        except (OSError, ValueError):
            continue
        if record.get("kind"):
            records[int(path.stem)] = record | {"number": int(path.stem)}
    return records


def command_report(arguments: argparse.Namespace) -> int:
    home = home_argument(arguments)
    directory = selected_hunt(home, arguments.hunt)
    records = read_reports(directory)
    handed = handed_reports(directory, home)
    if arguments.number is None:
        print(render_report_list([records[number] for number in sorted(records)], handed), end="")
        return 0
    match = REPORT_NUMBER.fullmatch(arguments.number.strip())
    if not match:
        raise HuntError(f"{arguments.number!r} is not a report number; write it as 33, 0033 or '#0033'")
    number = int(match.group(1))
    if number not in records:
        raise HuntError(f"This hunt has no report #{number:04d}"
                        + (f"; it has {report_ranges(list(records))}" if records else "; it has none yet"))
    if arguments.full:
        print((directory / "reports" / f"{number:04d}.txt").read_text(encoding="utf-8"), end="")
    else:
        print(render_report_summary(records[number], load_state(directory), number in handed), end="")
    return 0


def command_stop(arguments: argparse.Namespace) -> int:
    home = home_argument(arguments)
    directory = current_hunt(home)
    if not supervisor_alive(directory):
        print("The hunt is not running.")
        return 0
    pid = int((directory / PID_FILE).read_text().strip())
    # Pinned, the supervisor is signalled and waited for by its pidfd, which
    # turns readable the moment it exits; a supervisor already gone is stopped.
    try:
        supervisor = pin_process(pid)
    except ProcessLookupError:
        supervisor = None
    if supervisor is not None:
        try:
            if supervisor_alive(directory):
                signal.pidfd_send_signal(supervisor, signal.SIGTERM)
                if not select.select([supervisor], [], [], 120)[0]:
                    print("The supervisor has not stopped after 120 s; it is still stopping its jobs.")
                    return 1
        except ProcessLookupError:
            pass
        finally:
            os.close(supervisor)
    print(render_summary(load_state(directory), handed=handed_reports(directory, home)), end="")
    print("The hunt is stopped. Reports and failing runs are kept under the hunt directory.")
    return 0


def command_widened_budgets(arguments: argparse.Namespace) -> int:
    """Prints JSON list of test budgets widened in base..head so Mutator blocks auto-landing repairs
    that buy passes with larger deadlines; scans all changed files (not just Flake Gate ones) to
    catch helper edits.
    """

    import flake_gate

    root = Path(arguments.root).resolve()
    changed = [line for line in git_output(root, "diff", "--name-only", "--no-renames",
                                           f"{arguments.base}..{arguments.head}").splitlines()
               if line.endswith((".py", ".rs"))]
    selection = argparse.Namespace(base=arguments.base, head=arguments.head, changed=changed)
    print(json.dumps(flake_gate.widened_budgets(root, selection)))
    return 0


def parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    commands = parser.add_subparsers(dest="command", required=True)

    start = commands.add_parser("start", help="start a hunt with every streak at zero; with the fleet scheduler, only "
                                              "Mutator's Flake hunt panel starts one")
    start.add_argument("--home", default=None, help="where hunts keep their state; the Git common directory's "
                                                    "seeddesk/flake-hunt by default")
    start.add_argument("--branch", required=True, help="the canonical branch the hunt worktree follows")
    start.add_argument("--session", default="", help="the SeedDesk session the hunt belongs to")
    start.add_argument("--mode", choices=("repair", "explore_only"), default="repair",
                       help="repair failures automatically, or park failed jobs and save reports without models")
    start.add_argument("--select", default=None,
                       help="regular expression a job id must match; the builds those jobs need run too. "
                            "Exclude with a lookahead, e.g. '^(?!vm-desktop-sshfs$)'")
    start.set_defaults(function=command_start)
    guarded = commands.add_parser("supervise-start", parents=[start], add_help=False, help=argparse.SUPPRESS)
    guarded.add_argument("--ready-socket", required=True)
    guarded.set_defaults(function=command_supervise_start)

    for name, function, help_text in (
        ("status", command_status, "the streak table and what is running"),
        ("report", command_report, "summarise one report without handing it out, or list them all"),
        ("hunts", command_hunts, "list retained hunts and their report counts"),
        ("stop", command_stop, "stop the hunt and its jobs"),
    ):
        sub = commands.add_parser(name, help=help_text)
        sub.add_argument("--home", default=None)
        if name == "status":
            sub.add_argument("--lanes", action="store_true", help="list every job")
        if name == "report":
            sub.add_argument("--hunt", default=None, help="read a retained hunt by identity instead of the current one")
            sub.add_argument("number", nargs="?", default=None,
                             help="the report, as 33, 0033 or '#0033' (quote a #: the shell reads it as a "
                                  "comment); without one, every report of the hunt, one line each")
            sub.add_argument("--full", action="store_true", help="print the whole report as written")
        sub.set_defaults(function=function)

    widened = commands.add_parser("widened-budgets", help="list the test budgets a range made larger")
    widened.add_argument("--root", required=True)
    widened.add_argument("--base", required=True)
    widened.add_argument("--head", required=True)
    widened.set_defaults(function=command_widened_budgets)

    supervise_ = commands.add_parser("supervise", help=argparse.SUPPRESS)
    supervise_.add_argument("--hunt", required=True)
    supervise_.add_argument("--home", default=None)
    supervise_.add_argument("--ready-fd", type=int, default=None)
    supervise_.set_defaults(function=command_supervise)
    return parser


def main() -> int:
    return main_with(sys.argv[1:])


def main_with(argv: list[str]) -> int:
    arguments = parser().parse_args(argv)
    try:
        return int(arguments.function(arguments))
    except HuntError as failure:
        print(str(failure), file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
