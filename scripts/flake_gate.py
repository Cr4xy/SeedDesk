#!/usr/bin/env python3
"""The Flake Gate: five passing runs of the test jobs a changed test file names.

    flake_gate.py [--root ROOT] run       make flake-gate
    flake_gate.py [--root ROOT] run --keep-going   make flake-gate KEEP_GOING=1
    flake_gate.py [--root ROOT] check     what make check asks before it starts
    flake_gate.py [--root ROOT] ensure [--keep-going] [--accepts-commit COMMIT]
                                          what a linked worktree's own gate runs before its jobs
    flake_gate.py [--root ROOT] check --after-gate
                                          what a linked worktree's make check asks after its jobs
    flake_gate.py [--root ROOT] ensure --merged-from COMMIT [--keep-going]
                                          what a chat's make check runs after Mutator merged into it mid-gate
    flake_gate.py [--root ROOT] status    make flake-gate-info

Tree checks. Before planning any runs, `run` performs the same lightweight
`scripts/test_jobs.py check` validation as `make tree-check`: mappings, test
inventory, atomic writes, pauses, dependencies and capability declarations.
A failure starts no build or repetition and changes no flake proof. This
check runs even when all flake proofs already stand; only `make check`
accepts the commit.
Before joining the pool, it also uses the ordinary gate's clone compatibility
preflight for repository inputs reached by its builds, runs and pending lints.

Selection. A file whose `tjm.json` entry carries `"flake": true` — a test
module, a Rust file that holds only tests, a VM case body — and whose blob
differs between the base and HEAD needs a flake proof for every `tests` job
its entry names. VM jobs take no runs here: five fresh guests of a whole case
chain are the most expensive runs a candidate could be asked for and the
weakest smoke, so a VM case's flakes are left to ordinary gates, which run
the job once, and the flake hunt, which repeats every job on canonical. A
changed VM case body still has its widened budgets reported. The base is the job gate's own
(`scripts/gate_plan.py`): a chat's merge-base with its base branch, the
merge manager's integration base, a linked worktree's merge-base with what the
primary checkout stands on, and none at all in the canonical checkout, which
therefore selects nothing. The merge manager declares the commits its
own repairs made (`SEEDDESK_GATE_REPAIRS`), and then needs runs only for the
flagged files those repairs wrote and the candidate still holds: every other
flagged file came from a chat whose own Flake Gate proved it in the shared
store. SDScheduler selects all of this (`flake-plan`, "Job selection, keying
and proofs" in `docs/agents/reference/GATE_RESOURCE_SCHEDULING.md`), applying
the merge manager's declaration itself and refusing one that names another
range.

Key. A flake proof is keyed by SDScheduler on the flagged file's own content:
the job's definition, the environment and the file's `(path, blob id)`, never
the job's other inputs, so an unrelated change elsewhere leaves the runs
standing.

Environment. The key covers the environment the runs ran in, so a pass
counts only under that environment; SDScheduler keys each run when it plans
it. The gate reads where each proof stands from SDScheduler again after every
pass.

Runs. A flake proof takes five passing runs of the job on trees that hold that
content. SDScheduler fixes that number itself; no request names it. Any five
passes count: every run gets a lock contention seed of its own (below), so no
two meet the same schedule. Before scheduling those runs, the pending clippy-* and fmt-* jobs
named by changed flagged files run once through the ordinary job gate. Their
passes keep ordinary job proofs; a failure starts no repetitions. This never
accepts the commit, and the following make check reuses those proofs.
Every run a job still needs goes into the Test Worker Pool at once,
after the build jobs it depends on, pass by pass: the first run of every job,
then the second of every job, and so on, so a test that is simply broken
fails in the first pass rather than after another job's five runs. A job's
other runs wait for its first to pass, except while nothing else is queued:
as long as no other request above background work (automatic app rebuilds,
the Flake Hunt) has an unstarted job,
SDScheduler starts them at once (`early_occurrences_over`). Runs started
early run on when another fails, and their passes do not count then. Each run
counts for every changed flagged file that names the job. A passing run is
recorded the moment it passes, so an interruption keeps it, and a failed run
deletes every pass recorded for its keys, so the five start again after the
repair; a run that started before that failure counts for nothing when it
passes after it. SDScheduler keeps no record of the failure itself: this gate
names the failed run and its log while it runs, and the next refresh shows
the proof outstanding with no passes. While another gate sharing the store runs the same key, this one waits
for that run instead of starting its own.

Keep-going. By default the first failed run stops new starts, as the job gate
does; the runs already running finish and keep their passes. `--keep-going`
(`make flake-gate KEEP_GOING=1`) continues every independent run instead, so
one attempt names every failing run. A run's failure still deletes its keys'
passes, and the remaining runs of those flake proofs, which could only count
toward the five the repair must start again, stay pending with every run that
depends on a failed build. Any failure still fails the Flake Gate, and the
lint checks before the runs keep going too but, failing, still start no run.

A linked worktree's own `make check` asks for no separate step: before its
jobs, after the host checks, it runs `ensure`, which makes the runs still
outstanding exactly as `run` does, naming its gate's command as the one that
resumes them, and does nothing at all while every flake proof stands. Under
make check (`--accepts-commit`, the commit it started on) a checkout that
changed since is refused; under plain make test-all a checkout with
uncommitted changes owes nothing (its dirty diagnostic accepts nothing). After
its jobs, make check asks `check --after-gate`, so it never accepts a commit
with a flake proof outstanding.

A chat's make check refuses with `check` before it starts while a flake proof
is outstanding, so the chat's own commits are proven before any job runs.
When Mutator then merges canonical into the chat mid-gate and the gate
restarts on that merge in the same attempt, the merge may itself make flake
proofs owed: it combined a flagged file this chat changed with canonical's
change to the same file, and that merged content was never repeated. The
restarted gate runs `ensure --merged-from COMMIT`, naming the commit the gate
went on from. It confirms that Mutator made exactly this merge for this gate
(`test_job_gate.why_not_the_merge_gone_on_with`) and that the merge changed
the flagged file of every outstanding flake proof, then makes those runs as
`run` makes them: five passing runs each, in the shared store, before the
gate's jobs. Its projection names the operation `gate` and the gate's own
attempt, so the Mutator shows the runs as part of that gate. A flake proof
whose file the merge left unchanged, or a merge this gate cannot confirm,
refuses as `check` does, with status 78.

Records. SDScheduler keeps the flake proofs in `proofs_flake.txt` beside its
job proofs (`.git/seeddesk/sdscheduler/`): one line of the flake key per
passing run, at most five of one key, and five lines prove it. The same
content is therefore repeated once for every chat, for every linked
worktree's own gate and for the merge manager. Only SDScheduler writes them.

Sign-off. A person may sign a flagged file's exact content off in the
Mutator's Flake Gate panel, which has SDScheduler write the passing runs its
proof still lacks. The panel can also sign off one pass: every outstanding
flake proof gets one passing run, so each needs one run fewer, and a running
Flake Gate skips the runs that settles. Nothing records that a person signed
off rather than a run passing.

Lock contention. Every run of a pass is handed a seed of that pass's own
(`pass_seed`) for the lock contention a Rust test build injects
(`seeddesk::lock_diagnostics::contention`), so the five runs meet five
different schedules of injected holders rather than five chances at the same
one, and a failed run names the seed that reproduces it.

Budgets. A test that passes its runs with a deadline the same candidate made
larger is worse than a flake, because nobody sees it: every budget of a
changed flagged file that the candidate widened is reported with its runs.

Estimate. While it runs, the Flake Gate names when it expects to be done, as
the authoritative gate does: the job gate's own estimate from the durations
the Test Worker Pool measured of the runs and builds still to make, and of the
work they share the worker CPUs with, smoothed as the gate's observer smooths
the authoritative gate's. It names none while any of them was never measured.

The Mutator's panel and the merge manager read the checks and their runs from
`.artifacts/flake-gate/state.json`, which this script writes. Where a run
stands (its phase, queue, repetition and finish estimate) they read from the
run's attempt in SDScheduler, which this script reports to as it goes.
"""

from __future__ import annotations

import argparse
from contextlib import contextmanager
from dataclasses import dataclass, field, replace
import hashlib
import json
import math
import os
from pathlib import Path, PurePosixPath
import re
import secrets
import subprocess
import sys
import tempfile
import time
from typing import Callable, Iterator, Mapping

if __name__ == "__main__" and __spec__ is None:
    # The tree check runs only code compiled from the checkout's sources, and knows which (scripts/tree_check_memo.py,
    # "the code it ran"): every module is compiled from its source into a private bytecode directory that starts
    # empty and goes as the program ends, by a loader that records the digest of the source it compiled, and this
    # program then runs as such a module itself. The directory is made first: nothing the check's key reads may have
    # changed since (`tree_check_memo._changed_since_start`). `scripts/test_jobs.py` begins the same way.
    import atexit
    import hashlib
    from importlib import machinery
    import runpy
    import shutil

    class CompiledSource(machinery.SourceFileLoader):
        def source_to_code(self, data, path, *, _optimize=-1):
            self.compiled_source = hashlib.sha256(data).hexdigest()
            return super().source_to_code(data, path, _optimize=_optimize)

    sys.pycache_prefix = tempfile.mkdtemp(prefix="seeddesk-tree-check-bytecode-")
    atexit.register(shutil.rmtree, sys.pycache_prefix, True)
    sys.path_hooks.insert(0, machinery.FileFinder.path_hook(
        (machinery.ExtensionFileLoader, machinery.EXTENSION_SUFFIXES), (CompiledSource, machinery.SOURCE_SUFFIXES),
        (machinery.SourcelessFileLoader, machinery.BYTECODE_SUFFIXES)))
    sys.path_importer_cache.clear()
    sys.path.insert(0, os.path.dirname(os.path.realpath(__file__)))
    # When the check began and which modules the interpreter had loaded, which a pass its check takes is held to.
    # Its check keeps none (this program reads what no key holds), so nothing it reads is noted
    # (`tree_check_memo.guard`).
    import tree_check_memo
    tree_check_memo.guard(notes=False)
    runpy.run_module("flake_gate", run_name="__main__", alter_sys=True)
    raise SystemExit(0)
SCRIPTS = Path(__file__).resolve().parent
if os.fspath(SCRIPTS) not in sys.path:
    sys.path.insert(0, os.fspath(SCRIPTS))

import check_identity  # noqa: E402
import lock_context  # noqa: E402
from process_scope import command_main  # noqa: E402
from test_job_gate import (  # noqa: E402
    ESTIMATE_SECONDS,
    HOST_UNAVAILABLE_PREFIX,
    HOST_UNAVAILABLE_STATUS,
    PROOF_RECHECK_SECONDS,
    GateJob,
    GateError,
    Plan,
    capture_source_fingerprints,
    checkout_is_clean,
    composition_lines,
    clone_compatibility,
    count,
    describe_seconds,
    estimate_remaining,
    log_tail,
    mark_not_run,
    pin_asset_repository_clones,
    gated_repositories,
    previous_failures,
    report_failed_jobs,
    canonical_refresh_path,
    why_not_the_merge_gone_on_with,
)
from gate_plan import (  # noqa: E402
    FLAKE_REQUIRED_RUNS,
    PendingError,
    head_commit,
    pending_plan,
    proof_store_directory,
    require_selection_authority,
    resolve_base,
)
from test_job_model import (  # noqa: E402
    EMPTY_DEFINITIONS,
    CommitTree,
    Definitions,
    Job,
    ModelError,
    Tree,
    git,
    read_snapshot,
    with_repositories,
)
from test_job_runner import LOG_NAME, build_dependencies  # noqa: E402
import sdscheduler_client as sds  # noqa: E402


SCHEMA = 1
STATUS_LABEL = "Flake Gate runs"
#: Passing runs that establish one flake proof: SDScheduler's own number,
#: which no request carries.
REQUIRED_RUNS = FLAKE_REQUIRED_RUNS
#: The kinds of job whose runs a flagged file asks for. Never `vm`: see
#: "Selection" above.
RUN_KINDS = ("tests",)
#: What `make check` exits with while a flake proof is outstanding.
REQUIRED_EXIT = 78
#: The projection's operation while a chat's make check makes the runs that
#: Mutator's mid-gate merge into it made owed (`ensure_after_merge`).
IN_GATE_OPERATION = "gate"
ERROR_EXIT = 1

DIRECTORY = Path(".artifacts") / "flake-gate"
STATE_FILE = "state.json"
LOCK_FILE = "lock"

ATTEMPT_ENV = "SEEDDESK_FLAKE_ATTEMPT"
REPAIRS_ENV = "SEEDDESK_GATE_REPAIRS"
GATE_BASE_ENV = "SEEDDESK_GATE_BASE_OID"

#: The most rows one projection carries; the rest are counted. An installed
#: Mutator refuses a projection with more.
MAX_PROJECTED = 512
MAX_RECORD_BYTES = 32 << 20
MAX_DETAIL_CHARACTERS = 2000
MAX_LISTED = 60
#: How quickly the finish the projection names follows a changed estimate:
#: the time constant the authoritative gate smooths its
#: finish with, so both move alike.
FINISH_SMOOTHING_SECONDS = 10.0


class FlakeGateHostUnavailable(RuntimeError):
    """The host cannot run the Flake Gate, rather than a candidate failure."""


class FlakeGateError(RuntimeError):
    """The Flake Gate could not decide honestly what to run."""




@dataclass(frozen=True)
class FlakeProof:

    job: Job
    path: str
    blob: str
    key: str

    @property
    def identity(self) -> str:
        """What names this proof across revisions: the job and the file."""

        return f"{self.job.id}:{self.path}"


@dataclass
class Selection:
    head: str
    base: str | None
    definitions: Definitions
    proofs: list[FlakeProof] = field(default_factory=list)
    #: SDScheduler's `flake-plan` entry of each proof, by flake key: its record, standing and runs.
    entries: dict[str, dict] = field(default_factory=dict)
    #: SDScheduler's plan of the pending lint checks the changed flagged files name, if any.
    lint_plan: dict | None = None
    #: The changed flagged files, for the widened-budget report.
    changed: list[str] = field(default_factory=list)
    #: Whether the merge manager declared its own repairs.
    repairs: bool = False
    #: What it says about the asset repositories it composed with SeedDesk.
    composition: list[str] = field(default_factory=list)
    #: The exact composed trees whose flagged files were compared.
    head_tree: Tree | None = None
    base_tree: Tree | None = None
    #: The base each asset repository was compared from, by name, as the plan was asked.
    asset_bases: dict[str, str | None] = field(default_factory=dict)

    def comparison(self) -> str:
        if self.base is None:
            return f"{self.head[:12]}, a checkout with no base"
        return f"{self.head[:12]} against its base {self.base[:12]}"


def _git_text(root: Path, *arguments: str) -> str:
    try:
        return git(root, *arguments).decode("utf-8", "replace").strip()
    except ModelError as error:
        raise FlakeGateError(str(error)) from error


def _git_succeeds(root: Path, *arguments: str) -> bool:
    try:
        git(root, *arguments)
    except ModelError:
        return False
    return True


def flake_plan_document(root: Path, base: str, assets: list[dict] | None = None) -> dict:
    """SDScheduler's `flake-plan` of this checkout's HEAD against `base`, composed with `assets` (the host's list
    of asset repositories when not given), with the merge manager's own repair declaration passed on as its gate
    received it; SDScheduler refuses one that names another range."""

    try:
        require_selection_authority(root)
        if assets is None:
            assets = sds.asset_entries(root)
        return sds.flake_plan(root, base=base, assets=assets, repairs=os.environ.get(REPAIRS_ENV),
                              gate_base=os.environ.get(GATE_BASE_ENV, ""), failed=previous_failures(), root=root)
    except (PendingError, sds.SchedulerError) as error:
        raise FlakeGateError(str(error)) from error


def entries_by_key(document: Mapping[str, object]) -> dict[str, dict]:
    return {str(entry["key"]): dict(entry) for entry in document.get("entries") or ()}


def select(root: Path) -> Selection:

    try:
        head = head_commit(root)
        base = resolve_base(root)
    except PendingError as error:
        raise FlakeGateError(str(error)) from error
    if base is None:
        return Selection(head, None, EMPTY_DEFINITIONS)
    assets = sds.asset_entries(root)
    document = flake_plan_document(root, base, assets)
    if document.get("head") != head:
        raise FlakeGateError("The checkout moved while the Flake Gate planned; commit, then run make flake-gate again.")
    try:
        head_tree = with_repositories(root, CommitTree(root, head))
        snapshot = read_snapshot(head_tree)
        composition = composition_lines(root, head_tree)
        base_tree = with_repositories(root, CommitTree(root, base), side="base")
    except ModelError as error:
        raise FlakeGateError(str(error)) from error
    if snapshot.problems:
        raise FlakeGateError(
            f"HEAD's jobs and mappings have {count(len(snapshot.problems), 'problem')}, so which runs a "
            "changed test file needs cannot be read; make tree-check lists them")
    entries = entries_by_key(document)
    proofs = []
    for entry in entries.values():
        job = snapshot.definitions.by_id.get(str(entry["job"]))
        if job is None or job.kind not in RUN_KINDS:
            raise FlakeGateError(f"SDScheduler named a flake proof of {entry['job']}, which HEAD declares no test job of")
        proofs.append(FlakeProof(job, str(entry["path"]), str(entry["blob"]), str(entry["key"])))
    return Selection(head, base, snapshot.definitions, proofs, entries, document.get("lint_plan"),
                     changed=[str(path) for path in document.get("changed_flagged_files") or ()],
                     repairs=bool(document.get("repairs")), composition=composition, head_tree=head_tree,
                     base_tree=base_tree,
                     asset_bases={str(entry["name"]): entry.get("base") for entry in assets})


def refresh(root: Path, selection: Selection) -> None:
    """Read where the selection's flake proofs stand again: SDScheduler records every pass and sign-off, and a
    failure deletes the passes of its keys."""

    if selection.base is None or not selection.proofs:
        return
    document = flake_plan_document(root, selection.base)
    if document.get("head") != selection.head:
        raise FlakeGateError("The checkout changed while the Flake Gate ran; commit, then run make flake-gate again.")
    entries = entries_by_key(document)
    missing = [proof.key for proof in selection.proofs if proof.key not in entries]
    if missing:
        raise FlakeGateError("SDScheduler no longer names a flake proof this Flake Gate planned; the host "
                             "environment its keys cover changed. Run make flake-gate again.")
    selection.entries = entries
    selection.lint_plan = document.get("lint_plan")




@dataclass(frozen=True)
class Standing:
    """Where one flake proof stands, as the panel and the refusal read it."""

    document: dict
    passed: int

    @property
    def established(self) -> bool:
        return self.document["standing"] == "repeated"

    @property
    def failed(self) -> bool:
        return self.document["standing"] == "failed"


def standing(selection: Selection, proof: FlakeProof, failures: Mapping[str, dict] | None = None) -> Standing:
    """Where one flake proof stands: as SDScheduler counts its passing runs, or failed where a run of it failed
    in this Flake Gate (`failures`, by proof identity) and SDScheduler holds no proof of it since."""

    entry = selection.entries.get(proof.key) or {}
    document = entry.get("standing") if isinstance(entry.get("standing"), dict) else {"standing": "outstanding"}
    passed = int(entry.get("passed") or 0)
    failure = (failures or {}).get(proof.identity)
    if failure is not None and document.get("standing") != "repeated":
        return Standing(dict(failure), passed)
    return Standing(dict(document), passed)


def failure_document(run: int, passed: int, log_path: Path | None) -> dict:

    detail = f"The failed run's log is {log_path}." if log_path is not None else "The failed run left no log."
    return {"standing": "failed", "attempted": run, "passed": passed, "detail": detail}


def describe_standing(proof: FlakeProof, state: Standing) -> str:

    subject = f"{proof.job.id} for {proof.path}"
    document = state.document
    kind = document["standing"]
    if kind == "repeated":
        return f"{subject}: repeated {REQUIRED_RUNS} times"
    if kind == "failed":
        return (f"{subject}: failed on run {document['attempted']} of {REQUIRED_RUNS}; the runs start "
                f"again. {document.get('detail', '')}").rstrip()
    if state.passed:
        return f"{subject}: {state.passed} of {REQUIRED_RUNS} runs passed so far"
    return f"{subject}: not run yet"


def outstanding_lines(selection: Selection, remaining: list[tuple[FlakeProof, Standing]]) -> list[str]:

    lines = [f"  {describe_standing(proof, state)}" for proof, state in remaining[:MAX_LISTED]]
    if len(remaining) > MAX_LISTED:
        lines.append(f"  ... and {len(remaining) - MAX_LISTED} more; make flake-gate-info lists every one.")
    return lines




def write_document(path: Path, value: dict) -> None:

    path.parent.mkdir(parents=True, exist_ok=True)
    payload = (json.dumps(value, sort_keys=True) + "\n").encode("utf-8")
    if len(payload) > MAX_RECORD_BYTES:
        raise FlakeGateError("the Flake Gate record exceeds its size bound")
    descriptor, temporary = tempfile.mkstemp(prefix=f".{path.name}.", suffix=".tmp", dir=path.parent)
    try:
        with os.fdopen(descriptor, "wb") as stream:
            stream.write(payload)
        os.replace(temporary, path)
    except BaseException:
        try:
            os.unlink(temporary)
        except FileNotFoundError:
            pass
        raise


def projection(selection: Selection, states: list[Standing], *, operation: str, attempt: str,
               running: dict | None) -> dict:
    """Builds the Mutator Flake Gate panel projection (flagged file, job, flake-key fingerprint)
    with SeedDesk and asset bases so Mutator detects moved bases and re-queries SDScheduler.
    """

    rows = []
    for proof, state in zip(selection.proofs, states):
        rows.append({
            "identity": proof.identity,
            "name": proof.path,
            "tier": f"{proof.job.kind}-job",
            "container": proof.job.id,
            "fingerprint": proof.key,
            "standing": state.document,
            "passed_runs": state.passed,
            "job": proof.job.id,
            "path": proof.path,
        })
    # Unfinished work first, the row being run before everything, so a bound
    # hides only settled rows where it can.
    current = (running or {}).get("check")
    rows.sort(key=lambda row: (row["identity"] != current,
                               row["standing"]["standing"] == "repeated"))
    hidden = rows[MAX_PROJECTED:]
    omitted = sum(row["standing"]["standing"] != "repeated" for row in hidden)
    return {
        "schema": SCHEMA,
        "head": selection.head,
        "base": selection.base,
        "asset_bases": dict(selection.asset_bases),
        "operation": operation,
        "attempt": attempt,
        "required_repetitions": REQUIRED_RUNS,
        "checks": rows[:MAX_PROJECTED],
        "omitted": omitted,
        "established_omitted": len(hidden) - omitted,
        "running": running,
    }


def publish(root: Path, document: dict) -> None:
    write_document(root / DIRECTORY / STATE_FILE, document)


#: When the attempt began, in Unix milliseconds, as the Mutator or Merge Manager that launched it measured it.
ATTEMPT_STARTED_ENV = "SEEDDESK_GATE_ATTEMPT_STARTED_UNIX_MS"


@contextmanager
def record_lock(root: Path) -> Iterator[None]:

    directory = root / DIRECTORY
    directory.mkdir(parents=True, exist_ok=True)
    path = directory / LOCK_FILE
    with path.open("a+b") as stream:
        purpose = lock_context.LockPurpose.FLAKE_GATE_RECORD
        with lock_context.held_flock(stream, lock_context.LockMode.EXCLUSIVE,
                                     blocking=False, purpose=purpose) as held:
            if not held:
                raise FlakeGateError(
                    "A Flake Gate operation is already running for this checkout. "
                    f"Requested {purpose.value}; {lock_context.describe_lock(path)}")
            lock_context.publish_exclusive_context(stream.fileno(), purpose)
            yield




def _source(root: Path, revision: str, path: str) -> str:
    try:
        return git(root, "show", f"{revision}:{path}").decode("utf-8", "replace")
    except ModelError:
        return ""


def _budgets(path: str, source: str) -> dict[str, tuple[tuple[str, float], ...]]:

    name = PurePosixPath(path).name
    if path.endswith(".rs"):
        checks = check_identity.rust_checks(path, source, package="flagged", tier=check_identity.TIER_ROOT,
                                            container="flagged")
        return {check.selector: check.budgets for check in checks}
    if name.startswith("test_") and name.endswith(".py"):
        return {check.selector: check.budgets for check in check_identity.harness_checks(path, source)}
    if name.endswith(".py"):
        return check_identity.python_file_budgets(source)
    return {}


def widened_budgets(root: Path, selection: Selection) -> list[str]:

    if selection.base is None:
        return []

    def source(revision: str, tree: Tree | None, path: str) -> str:
        # The hunt's caller supplies revisions alone. A gate keeps the
        # composed trees, including each asset repository's own commits.
        if tree is None:
            return _source(root, revision, path)
        return tree.read(path).decode("utf-8", "replace") if path in tree.files() else ""

    lines = []
    for path in selection.changed:
        before = _budgets(path, source(selection.base, getattr(selection, "base_tree", None), path))
        after = _budgets(path, source(selection.head, getattr(selection, "head_tree", None), path))
        widened: dict[tuple[str, float, float], list[str]] = {}
        for name, budgets in after.items():
            if name not in before:
                continue
            for change in check_identity.widened_budgets(before[name], budgets):
                widened.setdefault((change.name, change.before, change.after), []).append(name)
        for (budget, old, new), names in widened.items():
            where = names[0] + (f" and {count(len(names) - 1, 'other check')}" if len(names) > 1 else "")
            lines.append(f"{path}: {where} states {budget} as {new:g}, which this candidate widened from {old:g}.")
    return lines


def report_widened_budgets(root: Path, selection: Selection, say: Callable[[str], None]) -> None:
    lines = widened_budgets(root, selection)
    if not lines:
        return
    say("This candidate made these budgets of its changed tests larger. A widened deadline can buy passing "
        "runs; believe the runs only once the old budget was shown to be too tight:")
    for line in lines[:MAX_LISTED]:
        say(f"  {line}")
    if len(lines) > MAX_LISTED:
        say(f"  ... and {len(lines) - MAX_LISTED} more.")




#: The variable a Rust test run takes its lock contention seed from
#: (`rust_test_runtime.CONTENTION_SEED_ENV`).
CONTENTION_SEED_ENV = "SEEDDESK_LOCK_CONTENTION_SEED"
#: What every pass's seed is counted from: random for each Flake Gate, so its
#: passes meet other schedules than an earlier attempt's did.
CONTENTION_SEED_BASE = secrets.randbits(64)


def pass_seed(run: int, base: int | None = None) -> int:

    return ((CONTENTION_SEED_BASE if base is None else base) + run) % (1 << 64)


@dataclass
class FlakeRun(GateJob):

    proofs: tuple[FlakeProof, ...] = ()
    run: int = 0
    wall_started: float = 0.0
    recording: bool = False

    def __post_init__(self) -> None:
        self.environment = {**self.environment, CONTENTION_SEED_ENV: str(pass_seed(self.run))}

    @property
    def contention_seed(self) -> str:
        return self.environment[CONTENTION_SEED_ENV]

    @property
    def execution_id(self) -> str:
        return self.occurrence or f"{self.job.id}-run-{self.run}-{(self.key or 'unkeyed')[:16]}"

    def candidate_identity(self) -> tuple[str, str]:
        return (self.job.id, self.job.kind)


@dataclass
class SmoothedFinish:
    """The monotonic instant a gate's estimates of its remaining time name."""

    finish: float | None = None
    updated: float = 0.0

    def update(self, now: float, remaining: float | None) -> float | None:
        if remaining is None:
            self.finish = None
        else:
            target = now + remaining
            if self.finish is not None:
                weight = 1 - math.exp(-max(0.0, now - self.updated) / FINISH_SMOOTHING_SECONDS)
                target = self.finish + weight * (target - self.finish)
            self.finish = max(now + 1, target)
        self.updated = now
        return self.finish


def digest(value: object) -> str:
    """The SHA-256 of a value's canonical JSON: the identity of a group of runs, never a proof key."""

    return hashlib.sha256(json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=True,
                                     allow_nan=False).encode("ascii")).hexdigest()


def unit_key(proofs: tuple[FlakeProof, ...]) -> str:
    return digest({"flake-keys": sorted(proof.key for proof in proofs)})


def _run_settled(selection: Selection, proofs: tuple[FlakeProof, ...], run_number: int) -> bool:

    for proof in proofs:
        entry = selection.entries.get(proof.key)
        if entry is None:
            return False
        if not entry.get("established") and run_number in (entry.get("unsettled_runs") or ()):
            return False
    return True


def needed_runs(selection: Selection, proofs: list[FlakeProof]) -> set[int]:

    needed = set()
    for proof in proofs:
        entry = selection.entries.get(proof.key) or {}
        needed.update(int(run) for run in entry.get("unsettled_runs", range(1, REQUIRED_RUNS + 1)))
    return needed


def occurrence_identity(selection, job, proofs, run):
    """Run identity omits failure state (measurement alias stays canonical job): SDScheduler deletes
    passes on failure and renumbers runs, so a post-failure run reuses the number and counts once it
    passes.
    """
    del selection
    return f"{job.id}-run-{run}-{digest(sorted(proof.key for proof in proofs))[:20]}"


TEST_ATTRIBUTE = re.compile(r"#\[test\]")
TEST_FUNCTION = re.compile(r"#\[test\]\s*(?:#\[[^\]]*\]\s*)*(?:pub(?:\([^)]*\))?\s+)?(?:async\s+)?"
                           r"(?:unsafe\s+)?fn\s+([A-Za-z_][A-Za-z0-9_]*)\b")


def defined_test_functions(source: str) -> tuple[str, ...] | None:
    """The `#[test]` functions a Rust file defines, or None where reading the
    file cannot name every test it defines: one a macro generates, or an
    attribute this reading does not follow."""

    if "macro_rules!" in source:
        return None
    names = TEST_FUNCTION.findall(source)
    if len(names) != len(TEST_ATTRIBUTE.findall(source)):
        return None
    return tuple(dict.fromkeys(names))


def file_focus(path: str, files: Mapping[str, str], source: bytes | None = None) -> tuple[str, ...] | None:
    """Computes test_job_runner.FOCUS_ENVIRONMENT filters, or None for shared helpers/roots/targets
    (runs whole job). Rust uses module path plus ::<fn> (handles include!/#[path]; extra matches
    only repeat more, empty matches still run full job).
    """

    file = PurePosixPath(path)
    if file.suffix == ".py":
        return (file.stem,) if file.stem.startswith("test_") else None
    if file.suffix != ".rs":
        return None
    parts = file.parts
    for index in range(len(parts) - 1, -1, -1):
        if parts[index] == "src" and "/".join((*parts[:index], "Cargo.toml")) in files:
            module = list(parts[index + 1:])
            break
    else:
        return None
    if not module or module[0] == "bin":
        return None
    module[-1] = PurePosixPath(module[-1]).stem
    if module[-1] == "mod":
        module.pop()
    if not module or module in (["lib"], ["main"]):
        return None
    functions = defined_test_functions(source.decode("utf-8", "replace")) if source is not None else None
    return ("::".join(module), *(f"::{name}" for name in functions or ()))

def run_focus(selection: Selection, proofs: tuple[FlakeProof, ...] | list[FlakeProof]) -> tuple[str, ...]:
    """Collects focus filters across all proofs' files; returns empty (runs whole job) if any file
    is not an isolated test module.
    """

    files = dict(selection.head_tree.files()) if selection.head_tree is not None else {}
    names: list[str] = []
    for proof in proofs:
        source = None
        if selection.head_tree is not None and proof.path.endswith(".rs"):
            try:
                source = selection.head_tree.read(proof.path)
            except (OSError, KeyError, ValueError, subprocess.SubprocessError):
                source = None
        focus = file_focus(proof.path, files, source)
        if focus is None:
            return ()
        names.extend(name for name in focus if name not in names)
    return tuple(names)


def plan_runs(selection: Selection) -> list[GateJob]:
    """The build jobs the runs need, then every run still needed, all at once,
    pass by pass: the gate starts ready jobs in this order, so every job's
    first run comes before any job's second."""

    units: dict[str, list[FlakeProof]] = {}
    for proof in selection.proofs:
        state = standing(selection, proof)
        if not state.established:
            units.setdefault(proof.job.id, []).append(proof)
    if not units:
        return []
    definitions = selection.definitions
    builds: list[str] = []
    for identifier in units:
        builds.extend(job.id for job in build_dependencies(definitions, identifier) if job.id not in builds)
    jobs: list[GateJob] = [
        GateJob(job, None, ("a build the runs need",))
        for job in definitions.jobs if job.id in builds
    ]
    runs: list[FlakeRun] = []
    for identifier, proofs in units.items():
        job = definitions.by_id[identifier]
        key = unit_key(tuple(proofs))
        reason = f"{count(len(proofs), 'changed test file')} {'names' if len(proofs) == 1 else 'name'} it"
        focus = run_focus(selection, proofs)
        runs.extend(FlakeRun(job, key, (reason,), name=f"{job.id} run {run}", proofs=tuple(proofs), run=run,
                             occurrence=occurrence_identity(selection, job, proofs, run), focus=focus)
                    for run in sorted(needed_runs(selection, proofs)))
    # Stable: within one pass the jobs keep the order the definitions give them.
    runs.sort(key=lambda run: run.run)
    return jobs + runs




def plan_lints(root: Path, selection: Selection) -> Plan | None:
    """Only the pending lint jobs changed flagged files name, with their pending dependencies, as SDScheduler
    planned them. Keys and proofs are the ordinary gate's own."""

    if not selection.lint_plan or not selection.lint_plan.get("pending") or selection.head_tree is None:
        return None
    snapshot = read_snapshot(selection.head_tree)
    fingerprints = capture_source_fingerprints(root)
    failed = previous_failures()
    try:
        pending = pending_plan(selection.lint_plan, snapshot)
        store = proof_store_directory()
    except PendingError as error:
        raise FlakeGateError(str(error)) from error
    jobs = [GateJob(item.job, None if store is None else item.key,
                    tuple(reason.describe() for reason in item.reasons),
                    documents=tuple(reason.document() for reason in item.reasons), failed_before=item.job.id in failed)
            for item in pending.pending]
    return Plan(selection.head, selection.base, pending.definitions, jobs, (), True,
                "Lint checks before Flake Gate repetitions.", keys=pending.keys,
                repositories=gated_repositories(pending.snapshot), fingerprints=fingerprints,
                host_conditions=pending.host_conditions)


def _emit_flake_failure_log(
    root: Path,
    job_label: str,
    occ_id: str,
    *,
    req_id: int,
    entry: Mapping[str, object] | None,
    log_tail_text: str | None,
    say: Callable[[str], None],
    name_log_only: bool = False,
) -> tuple[Path | None, list[str]]:
    """Materializes a failed job's log, FailureLog diagnostics, and VM/failure artifacts;
    name_log_only avoids repeating full log output on subsequent failed runs of the same job.
    """
    result = sds.read_failed_log_text(
        root, occ_id, req_id=req_id, entry=entry, log_tail_text=log_tail_text
    )
    log_path, text = result
    kept = getattr(result, "kept", None)
    host_lines: list[str] = []
    tail_lines: list[str] = []
    if log_path is not None and log_path.is_file():
        tail_lines, host_lines = log_tail(log_path)
    elif text:
        lines = text.splitlines()
        tail_lines = lines[-200:]
        host_lines = [line for line in lines if line.startswith(HOST_UNAVAILABLE_PREFIX)]
    if host_lines:
        return log_path, host_lines
    if log_path is not None:
        say(sds.format_kept_log_line(job_label, log_path, kept))
    if not name_log_only:
        _say_failure(log_path, text, tail_lines, job_label, occ_id, say)
    if entry and entry.get("vm_artifacts"):
        safe = "".join(ch if (ch.isalnum() or ch in "._-") else "_" for ch in occ_id) or "job"
        dest = root / ".artifacts" / "test-jobs" / "runs" / safe / "vm-artifacts"
        if not dest.exists():
            try:
                fetched = sds.fetch_artifacts(
                    req_id, occ_id, dest=dest, max_bytes=sds.EVIDENCE_FETCH_MAX_BYTES, root=root
                )
                say(f"Fetched failure artifacts of {job_label} to {fetched.get('path', dest)}.")
                left = sds.omitted_artifacts_line(fetched, entry.get("runner"))
                if left is not None:
                    say(left)
            except sds.SchedulerError as error:
                say(f"Could not fetch the kept VM artifacts of {job_label}: {error}")
    return log_path, []


def _say_failure(log_path: Path | None, text: str | None, tail_lines: list[str], job_label: str, occ_id: str,
                 say: Callable[[str], None]) -> None:

    from test_failure_diagnostics import FailureLog

    for line in tail_lines[-60:]:
        say(f"    {line}")
    if log_path is not None and log_path.is_file():
        diagnostics = FailureLog(log_path)
        diagnostics.read(final=True)
        for block in diagnostics.blocks(job_label):
            say(block)
    elif text:
        diagnostics = FailureLog.from_text(text, Path(f"{occ_id}.log"))
        for block in diagnostics.blocks(job_label):
            say(block)


def failed_run_names(failed: list[GateJob]) -> str:

    names: list[str] = []
    for job_id in dict.fromkeys(job.job.id for job in failed):
        runs = sorted(job.run for job in failed if job.job.id == job_id and isinstance(job, FlakeRun))
        if not runs:
            names.append(job_id)
        else:
            names.append(f"{job_id} run{'' if len(runs) == 1 else 's'} {_listed(runs)}")
    return ", ".join(names)


def _listed(numbers: list[int]) -> str:
    texts = [str(number) for number in numbers]
    return texts[0] if len(texts) == 1 else f"{', '.join(texts[:-1])} and {texts[-1]}"


def mixed_result_lines(failed: list[GateJob], passed: Mapping[str, set[int]]) -> list[str]:

    lines = []
    for job_id in dict.fromkeys(job.job.id for job in failed if isinstance(job, FlakeRun)):
        runs = sorted(job.run for job in failed if job.job.id == job_id and isinstance(job, FlakeRun))
        kept = sorted(passed.get(job_id, set()) - set(runs))
        if kept:
            lines.append(f"{job_id}: run{'' if len(runs) == 1 else 's'} {_listed(runs)} failed and "
                         f"run{'' if len(kept) == 1 else 's'} {_listed(kept)} passed on this same commit.")
    return lines


def run_lints(operation: Operation, plan: Plan, *, keep_going: bool = False,
              rerun: str = "make flake-gate") -> int:
    """Fail before any repetition; passing lints keep ordinary job proofs."""

    operation.say("Before any Flake Gate repetition, run pending lint checks and their dependencies: "
                  + ", ".join(job.id for job in plan.jobs) + ".")
    operation.publish({"queued": False, "phase": "lint_prepass", "check": None, "repetition": None, "profile": None})
    plan_by_id = {job.job.id: job for job in plan.jobs}
    emitted_failures: set[str] = set()
    lint_host_unusable: list[str] = []
    try:
        reply = sds.submit(
            operation.root,
            base=plan.base or "",
            jobs=[job.job.id for job in plan.jobs],
            dirty=False,
            ignore_proofs=False,
            record_proofs=True,
            keep_going=keep_going,
            assets=sds.asset_entries(operation.root),
            replaceable=False,
            root=operation.root,
        )
        req_id = int(reply["id"])
        lint_queued = reply.get("state") == "waiting"
        operation.publish({
            "queued": lint_queued,
            "phase": "lint_prepass",
            "request_id": req_id,
            "check": None,
            "repetition": None,
            "profile": None,
        })

        def _lint_line(line: str) -> None:
            nonlocal lint_queued
            operation.say(line)
            if lint_queued and (line.startswith("Starting ") or "is active:" in line):
                lint_queued = False
                operation.publish({
                    "queued": False,
                    "phase": "lint_prepass",
                    "request_id": req_id,
                    "check": None,
                    "repetition": None,
                    "profile": None,
                })

        def _record_lint_failure(job_id: str, entry: Mapping[str, object]) -> None:
            if job_id in emitted_failures:
                return
            emitted_failures.add(job_id)
            plan_job = plan_by_id.get(job_id)
            label = plan_job.id if plan_job is not None else job_id
            log_path, host_lines = _emit_flake_failure_log(
                operation.root,
                label,
                job_id,
                req_id=req_id,
                entry=entry,
                log_tail_text=str(entry.get("log_tail") or "") or None,
                say=operation.say,
            )
            if host_lines:
                cond = host_lines[0].removeprefix(HOST_UNAVAILABLE_PREFIX)
                lint_host_unusable.append(cond)
                operation.say(f"{HOST_UNAVAILABLE_PREFIX}{cond}")
                if plan_job is not None:
                    plan_job.state = "host-unavailable"
                    plan_job.log_path = log_path
                return
            if plan_job is not None:
                plan_job.state = "failed"
                plan_job.message = f"{plan_job.id} failed"
                plan_job.log_path = log_path

        def _lint_event(msg: dict) -> None:
            if msg.get("extra"):
                return
            if msg.get("event") == "job_finished" and msg.get("state") == "failed":
                job_id = str(msg.get("job") or "")
                if job_id:
                    _record_lint_failure(job_id, msg)

        outcome = sds.follow_wait(req_id, on_line=_lint_line, on_event=_lint_event, root=operation.root)
    except sds.SchedulerError as error:
        raise FlakeGateError(f"cannot run lint checks through SDScheduler: {error}") from error

    # Reconcile and emit logs for any failed jobs (including SDScheduler-expanded
    # dependencies outside plan.jobs and jobs that already failed before cancel/signal).
    if outcome.state != "passed":
        try:
            final_status = sds.status(req_id, root=operation.root, auto_start=False)
        except sds.SchedulerError:
            final_status = {}
        for entry in final_status.get("jobs") or ():
            if entry.get("state") == "failed":
                eid = str(entry.get("id") or "")
                if eid:
                    _record_lint_failure(eid, entry)

    if outcome.signal_number is not None:
        operation.say("The Flake Gate lint checks were interrupted. No test repetitions started; "
                      f"run {rerun} again to continue.")
        return 128 + outcome.signal_number
    if outcome.state == "passed":
        return 0
    if outcome.state == "cancelled":
        operation.say("The Flake Gate lint checks were interrupted. No test repetitions started; "
                      f"run {rerun} again to continue.")
        return 130

    failed_count = sum(1 for job in plan.jobs if job.state == "failed")
    if keep_going or failed_count > 1:
        report_failed_jobs(plan.jobs, operation.say)
    operation.say("The Flake Gate lint checks did not pass. No test repetitions started; "
                  f"repair the failure, then run {rerun} again.")
    if lint_host_unusable or HOST_UNAVAILABLE_STATUS in outcome.failed_exits.values():
        return HOST_UNAVAILABLE_STATUS
    return ERROR_EXIT


class Operation:

    def __init__(self, root: Path, operation: str, say: Callable[[str], None]):
        self.root = root
        self.operation = operation
        self.say = say
        # The attempt its requests carry and its record names, which is the one it reports to SDScheduler.
        self.attempt = sds.default_attempt_id() or os.environ.get(ATTEMPT_ENV, "")
        self.started = time.monotonic()
        self.selection = select(root)
        #: The standing of each flake proof a run of failed in this operation, by proof identity: SDScheduler
        #: deletes the failed content's passes and keeps no record of the failure itself.
        self.failures: dict[str, dict] = {}
        #: This run's attempt in SDScheduler, opened by its first running publication: a `check` never opens one.
        self.reporter: sds.AttemptReporter | None = None
        #: Whether a gate runs these runs before its jobs (`ensure`), so the attempt goes on after them.
        self.before_gate = False

    def refresh(self) -> None:
        refresh(self.root, self.selection)

    def states(self) -> list[Standing]:
        return [standing(self.selection, proof, self.failures) for proof in self.selection.proofs]

    def note_failure(self, run: "FlakeRun") -> None:

        for proof in run.proofs:
            # A run that started before the first failure may fail after it; the first stays shown.
            if proof.identity in self.failures:
                continue
            entry = self.selection.entries.get(proof.key) or {}
            self.failures[proof.identity] = failure_document(run.run, int(entry.get("passed") or 0), run.log_path)

    def publish(self, running: dict | None = None) -> list[Standing]:
        states = self.states()
        if running is not None:
            running = dict(running)
            running.update(
                elapsed_millis=int((time.monotonic() - self.started) * 1000),
                tests_total=len(states),
                tests_done=sum(state.established for state in states),
                failures=sum(state.failed for state in states),
            )
        publish(self.root, projection(self.selection, states, operation=self.operation, attempt=self.attempt,
                                      running=running))
        self.report_attempt(running)
        return states

    def report_attempt(self, running: dict | None) -> None:
        """Tell SDScheduler where this run stands: its phase, the request it follows, its own finish estimate
        and how many repetitions it makes. SDScheduler counts the runs and the repetition running itself."""

        if self.reporter is None:
            attempt = sds.default_attempt_id()
            if running is None or not attempt:
                return
            try:
                started = int(os.environ.get(ATTEMPT_STARTED_ENV, ""))
            except ValueError:
                started = None
            self.reporter = sds.AttemptReporter(
                attempt,
                root=self.root,
                request_kind=sds.default_request_kind() or "flake_gate",
                chat_id=sds.default_chat_id(),
                worktree=os.fspath(self.root),
                started_unix_ms=started,
            )
        if running is None:
            if self.operation == IN_GATE_OPERATION or self.before_gate:
                # The authoritative gate whose attempt this is goes on with its jobs and reports it from there.
                self.reporter.close()
                self.reporter = None
                return
            self.reporter.report(phase="finished", repetitions=REQUIRED_RUNS, outcome="finished")
            return
        request_id = running.get("request_id")
        finish = running.get("finish_unix_ms")
        self.reporter.report(
            phase=str(running.get("phase") or "running"),
            request_id=request_id if isinstance(request_id, int) else None,
            eta_unix_ms=finish if isinstance(finish, int) else None,
            repetitions=REQUIRED_RUNS,
        )

    def outstanding(self, states: list[Standing]) -> list[tuple[FlakeProof, Standing]]:
        return [(proof, state) for proof, state in zip(self.selection.proofs, states) if not state.established]

    def describe_store(self) -> str:
        return ("SDScheduler records every passing run of these flake proofs in its proofs_flake.txt; this gate "
                "reads them from it.")


def check(root: Path, say: Callable[[str], None], *, after_gate: bool = False, after_merge: bool = False) -> int:
    """Refuses gate while any flake proof is outstanding. after_gate re-verifies after jobs pass
    (concurrent failures elsewhere may delete shared-content passes); after_merge checks Mutator's
    mid-gate merge restart before its jobs start.
    """

    operation = Operation(root, "check", say)
    states = operation.publish()
    remaining = operation.outstanding(states)
    if not remaining:
        return 0
    say(f"Flake Gate required: {count(len(remaining), 'flake proof')} "
        f"{'is' if len(remaining) == 1 else 'are'} still outstanding.")
    for line in outstanding_lines(operation.selection, remaining):
        say(line)
    if after_gate:
        say("This gate's jobs passed, but it accepts nothing while a flake proof of its commit is outstanding; "
            "run make check again, which makes those runs first.")
    elif after_merge:
        say("The merged commit's jobs have not started. Run make flake-gate, then run make check again.")
    else:
        say("The authoritative gate has not started. Run make flake-gate, then run make check again.")
    return REQUIRED_EXIT


def ensure(root: Path, say: Callable[[str], None], host: object = None, *,
           keep_going: bool = False, accepts: str | None = None) -> int:
    """Runs outstanding flake proofs before gate jobs (tree check just ran). accepts refuses any
    uncommitted edit or HEAD move upfront (edits undone before closing checks would be invisible);
    plain make test-all on dirty trees reads/writes no proofs.
    """

    if accepts is not None:
        try:
            head = head_commit(root)
        except PendingError as error:
            raise FlakeGateError(str(error)) from error
        if head != accepts or not checkout_is_clean(root):
            now = f"stands at {head[:12]}" if head != accepts else "has uncommitted changes"
            raise FlakeGateError(
                f"the checkout changed after make check started: make check gates the clean commit {accepts[:12]}, "
                f"and the checkout {now} now. Commit, then run make check again.")
    elif not checkout_is_clean(root):
        say("This checkout has uncommitted changes, so its gate runs every job without reading or writing a "
            "proof and accepts nothing; no Flake Gate runs are owed for it.")
        return 0
    operation = Operation(root, "check", say)
    remaining = operation.outstanding(operation.publish())
    if not remaining:
        return 0
    say(f"{count(len(remaining), 'flake proof')} {'is' if len(remaining) == 1 else 'are'} still outstanding, so "
        "this linked worktree's gate runs the Flake Gate first and its jobs after it.")
    return run(root, say, host, keep_going=keep_going, gate_command="make check" if accepts else "make test-all")


def ensure_after_merge(root: Path, say: Callable[[str], None], host: object = None, *, merged_from: str,
                       keep_going: bool = False) -> int:
    """Runs flake proofs made owed by Mutator's mid-gate merge (scripts/test-all.sh) before its
    jobs. Refuses like check if the merge is unconfirmed or an outstanding proof's flagged file
    wasn't changed by the merge (chat debt or lost passes elsewhere).
    """

    try:
        head = head_commit(root)
    except PendingError as error:
        raise FlakeGateError(str(error)) from error
    if not checkout_is_clean(root):
        raise FlakeGateError(f"the checkout changed after Mutator's merge at {head[:12]}; commit, then run "
                             "make check again.")
    operation = Operation(root, "check", say)
    remaining = operation.outstanding(operation.states())
    if not remaining:
        operation.publish()
        return 0
    unconfirmed = why_not_the_merge_gone_on_with(root, canonical_refresh_path(), merged_from, head)
    if unconfirmed is not None:
        say(f"This gate restarted on {head[:12]}, but it cannot confirm that Mutator merged that commit into "
            f"this gate: {unconfirmed}. It makes no Flake Gate runs itself.")
        return check(root, say, after_merge=True)
    try:
        before = with_repositories(root, CommitTree(root, merged_from)).files()
    except ModelError as error:
        raise FlakeGateError(str(error)) from error
    own = [(proof, state) for proof, state in remaining if before.get(proof.path) == proof.blob]
    if own:
        files = sorted({proof.path for proof, _ in own})
        say(f"{count(len(own), 'outstanding flake proof')} {'is' if len(own) == 1 else 'are'} for flagged "
            f"content Mutator's merge into this gate left as it was on {merged_from[:12]} "
            f"({', '.join(files[:4])}" + (f" and {len(files) - 4} more" if len(files) > 4 else "")
            + "): the merge did not make it owed, so this gate makes no Flake Gate runs itself.")
        return check(root, say, after_merge=True)
    files = sorted({proof.path for proof, _ in remaining})
    say(f"Mutator's merge into this gate ({merged_from[:12]} to {head[:12]}) changed "
        f"{count(len(files), 'flagged test file')} this chat also changes, so "
        f"{count(len(remaining), 'flake proof')} {'is' if len(remaining) == 1 else 'are'} owed for the merged "
        f"content: {', '.join(files[:4])}" + (f" and {len(files) - 4} more" if len(files) > 4 else "")
        + f". This gate makes those runs now, {REQUIRED_RUNS} passing runs each as make flake-gate makes them, "
        "and goes on with its jobs once they passed.")
    return run(root, say, host, keep_going=keep_going, gate_command="make check", operation=IN_GATE_OPERATION)


def status(root: Path, say: Callable[[str], None]) -> int:

    operation = Operation(root, "status", say)
    selection = operation.selection
    states = operation.publish()
    if selection.base is None:
        say(f"Flake Gate for {selection.comparison()}: without a base no test file counts as changed, so "
            "nothing needs runs here.")
        return 0
    if not checkout_is_clean(root):
        say("This checkout has uncommitted changes. Only committed content is selected and repeated; commit "
            "before running make flake-gate.")
    files = len({proof.path for proof in selection.proofs})
    say(f"Flake Gate for {selection.comparison()}: {count(len(selection.changed), 'changed test file')}"
        + (" written by the merge manager's own repairs" if selection.repairs else "")
        + (f"; {files} of them {'names' if files == 1 else 'name'} "
           f"{count(len({proof.job.id for proof in selection.proofs}), 'test job')}"
           if selection.proofs else "; none names a test job") + ".")
    for line in selection.composition:
        say(line)
    if not selection.proofs:
        report_widened_budgets(root, selection, say)
        return 0
    say(operation.describe_store())
    remaining = operation.outstanding(states)
    established = [(proof, state) for proof, state in zip(selection.proofs, states) if state.established]
    say(f"{count(len(selection.proofs), 'flake proof')}: {len(established)} established, "
        f"{len(remaining)} outstanding. Each takes {REQUIRED_RUNS} passing runs of its job.")
    if remaining:
        say("Outstanding:")
        for line in outstanding_lines(selection, remaining):
            say(line)
    if established:
        say("Established:")
        for proof, state in established[:MAX_LISTED]:
            say(f"  {describe_standing(proof, state)}")
        if len(established) > MAX_LISTED:
            say(f"  ... and {len(established) - MAX_LISTED} more.")
    report_widened_budgets(root, selection, say)
    if remaining:
        lints = plan_lints(root, selection)
        if lints is not None and lints.jobs:
            say("Before repetitions, pending lint checks and their dependencies: "
                + ", ".join(job.id for job in lints.jobs) + ".")
        say("Run make flake-gate to repeat what is outstanding; make check refuses to start until it is established.")
    return 0


def _estimate_finish_ms(root: Path, remaining_runs: list[FlakeRun], definitions: Definitions,
                        smoother: SmoothedFinish) -> int | None:
    now = time.monotonic()
    try:
        measured = sds.read_measurements(root)
        cpus, target = sds.local_worker_capacity(root)
        remaining = estimate_remaining(remaining_runs, measured, definitions, cpus=cpus, target=target, now=now)
    except Exception:  # noqa: BLE001
        remaining = None
    finish = smoother.update(now, remaining)
    return None if finish is None else round(time.time() + finish - now) * 1000


def run(root: Path, say: Callable[[str], None], host: object = None, *, keep_going: bool = False,
        gate_command: str | None = None, operation: str = "run") -> int:
    """Make the runs every outstanding flake proof still needs via SDScheduler. `operation` is what the
    projection names: `run` for make flake-gate and a linked worktree's own gate, `gate` for runs a chat's
    make check makes after Mutator's mid-gate merge."""
    del host
    next_step = ("This gate goes on with its jobs." if gate_command
                 else "Run make check to validate this commit.")
    rerun = gate_command or "make flake-gate"

    if not checkout_is_clean(root):
        raise FlakeGateError("Commit the intended changes before running the Flake Gate.")
    pin_asset_repository_clones(root, say)
    import test_jobs

    say("Running the tree check before planning Flake Gate runs.")
    tree_cache = os.environ.get("SEEDDESK_TREE_CHECK_CACHE")
    kept = ["--kept", tree_cache, "--take-only"] if tree_cache else []
    tree_status = test_jobs.main(["--root", os.fspath(root), "check", *kept])
    if tree_status != 0:
        if tree_status == test_jobs.CLONE_PROBLEMS_STATUS:
            say("The tree check above failed in asset repositories this chat did not open; "
                "follow the repair it names. No Flake Gate build or repetition started. "
                "make tree-check repeats the check.")
        else:
            say("The tree check above failed. Repair the reported tree problems and commit "
                f"the correction before running {rerun} again. No Flake Gate build or "
                "repetition started. make tree-check repeats the check.")
        return ERROR_EXIT

    operation = Operation(root, operation, say)
    # A gate's own `ensure` makes these runs before its jobs, in the attempt it goes on with.
    operation.before_gate = gate_command is not None
    selection = operation.selection
    jobs = plan_runs(selection)
    operation.publish({"queued": False, "phase": "planning", "check": None, "repetition": None, "profile": None})
    if selection.base is None:
        say(f"The Flake Gate for {selection.comparison()} has nothing to repeat: without a base no test file "
            "counts as changed.")
        operation.publish()
        return 0
    say(f"Flake Gate for {selection.comparison()}.")
    if selection.proofs:
        say(operation.describe_store())
    runs = [job for job in jobs if isinstance(job, FlakeRun)]
    if not runs:
        operation.publish()
        say("Flake Gate capability skip summary: no test executions were needed.")
        say("Every flake proof this commit needs is established"
            + (f" ({count(len(selection.proofs), 'flake proof')})" if selection.proofs else
               ": no changed test file names a test job") + ". " + next_step)
        report_widened_budgets(root, selection, say)
        return 0
    units = {job.job.id for job in runs}
    say(f"{count(len(runs), 'run')} of {count(len(units), 'job')} {'is' if len(runs) == 1 else 'are'} needed"
        + (f", after {count(len(jobs) - len(runs), 'build')}" if len(jobs) > len(runs) else "")
        + f"; each job needs {REQUIRED_RUNS} passing runs per changed test file that names it, made pass by pass.")
    for identifier in sorted(units):
        files = sorted({proof.path for job in runs if job.job.id == identifier for proof in job.proofs})
        numbers = [str(job.run) for job in runs if job.job.id == identifier]
        say(f"  {identifier}: runs {', '.join(numbers)} for {', '.join(files[:4])}"
            + (f" and {len(files) - 4} more" if len(files) > 4 else ""))
    say("Each pass meets lock contention on a seed of its own ("
        + ", ".join(f"pass {run_num}: {pass_seed(run_num)}" for run_num in sorted({job.run for job in runs}))
        + f"); {CONTENTION_SEED_ENV}=<seed> make job ID=<job> reproduces a pass's schedule.")
    if keep_going:
        say("KEEP_GOING=1: independent runs continue after failures; any failed run fails the Flake Gate. "
            "Passing runs stay recorded.")

    lints = plan_lints(root, selection)
    if selection.head_tree is not None:
        repositories = gated_repositories(read_snapshot(selection.head_tree))
        reached = [item.job.id for item in jobs]
        if lints is not None:
            reached.extend(item.job.id for item in lints.jobs)
        findings = clone_compatibility(root, selection.head, repositories, reached, proof_store_directory())
        for finding in findings.values():
            say(finding.line())

    if lints is not None and lints.jobs:
        status_code = run_lints(operation, lints, keep_going=keep_going, rerun=rerun)
        if status_code:
            operation.publish()
            return status_code
        refreshed = select(root)
        if refreshed.head != selection.head or not checkout_is_clean(root):
            raise FlakeGateError(f"The checkout changed during lint checks; commit, then run {rerun} again.")
        operation.selection = selection = refreshed
        jobs = plan_runs(selection)
        runs = [job for job in jobs if isinstance(job, FlakeRun)]

    assets = sds.asset_entries(root, include_base=False)
    smoother = SmoothedFinish()
    failed_proofs: set[str] = set()
    failed_runs: list[FlakeRun] = []
    started_runs: set[tuple[str, int]] = set()
    passed_runs: dict[str, set[int]] = {}
    host_unavailable: str | None = None
    interrupted_status: int | None = None
    all_runs = list(runs)

    while True:
        if interrupted_status is not None or (failed_runs and not keep_going) or host_unavailable is not None:
            break
        if head_commit(root) != selection.head or not checkout_is_clean(root):
            raise FlakeGateError(f"The checkout changed while the Flake Gate ran; commit, then run {rerun} again.")

        operation.refresh()
        planned_now = [j for j in plan_runs(selection) if isinstance(j, FlakeRun)]
        active_now = [r for r in planned_now if not any(p.identity in failed_proofs for p in r.proofs)]
        batch_runs: list[FlakeRun] = []
        for item in active_now:
            if _run_settled(selection, item.proofs, item.run):
                item.state = "proven"
                say(f"{item.id} is no longer needed: another gate or a person settled what it would have run for.")
                continue
            batch_runs.append(item)
        if not batch_runs:
            break

        # Gates runs 2..5 behind run 1 so deterministic failures stop after one run and passing run
        # 1s fan 2..5 out across machines; SDScheduler runs them alongside run 1 when idle.
        first_occ_by_job: dict[str, str] = {}
        for item in batch_runs:
            if item.run == 1 and item.job.id not in first_occ_by_job:
                first_occ_by_job[item.job.id] = f"{item.job.id}#run-{item.run}"

        items_by_occ: dict[str, FlakeRun] = {}
        job_specs: list[dict[str, object]] = []
        for item in batch_runs:
            occ_id = f"{item.job.id}#run-{item.run}"
            items_by_occ[occ_id] = item
            spec: dict[str, object] = {
                "job": item.job.id,
                "occurrence": occ_id,
                "focus": list(item.focus),
                "contention_seed": pass_seed(item.run),
                "pass": item.run,
                "flake_targets": [
                    {
                        "path": p.path,
                        "run": item.run,
                        "seed": str(pass_seed(item.run)),
                    }
                    for p in item.proofs
                ],
            }
            first_occ = first_occ_by_job.get(item.job.id)
            if first_occ is not None and item.run > 1:
                spec["after_occurrences"] = [first_occ]
            job_specs.append(spec)

        batch_submitted_wall = time.time()
        try:
            reply = sds.submit(
                root,
                job_specs=job_specs,
                dirty=False,
                ignore_proofs=True,
                record_proofs=False,
                assets=assets,
                replaceable=False,
                keep_going=keep_going,
                stop_on_failure=not keep_going,
                stop_siblings_on_failure=keep_going,
                early_occurrences_over=sds.EARLY_OCCURRENCES_FLOOR,
                root=root,
            )
        except sds.SchedulerError as error:
            raise FlakeGateError(f"cannot submit Flake Gate runs to SDScheduler: {error}") from error
        req_id = int(reply["id"])
        operation.publish({
            "queued": reply.get("state") == "waiting",
            "phase": "queued" if reply.get("state") == "waiting" else "running",
            "request_id": req_id,
            "check": batch_runs[0].proofs[0].identity if batch_runs and batch_runs[0].proofs else None,
            "repetition": batch_runs[0].run if batch_runs else None,
            "profile": None,
            "finish_unix_ms": _estimate_finish_ms(root, batch_runs, selection.definitions, smoother),
        })

        mono_started: dict[str, float] = {}
        deferred_error: list[BaseException] = []
        settled_sent: set[str] = set()
        closure_cache: dict[str, frozenset[str]] = {}
        batch_recorded = 0
        batch_settled = 0

        def _publish_for(item: FlakeRun) -> int | None:
            remaining_runs = [r for r in batch_runs if r.state in ("waiting", "running")]
            shown = item if item.state == "running" else next(
                (r for r in batch_runs if r.state == "running"),
                next((r for r in batch_runs if r.state == "waiting"), item),
            )
            finish_ms = _estimate_finish_ms(root, remaining_runs, selection.definitions, smoother)
            operation.publish({
                "queued": False,
                "phase": "running",
                "request_id": req_id,
                "check": shown.proofs[0].identity if shown.proofs else None,
                "repetition": shown.run,
                "profile": None,
                "finish_unix_ms": finish_ms,
            })
            return finish_ms

        seen_failed_prereqs: set[str] = set()

        def _on_event(msg: dict) -> None:
            nonlocal host_unavailable, batch_recorded, batch_settled
            if deferred_error:
                return
            kind = msg.get("event")
            occ_id = str(msg.get("job", ""))
            if msg.get("extra"):
                return
            item = items_by_occ.get(occ_id)

            if kind == "job_started":
                if item is None:
                    return
                item.wall_started = time.time()
                started_mono = time.monotonic()
                mono_started[occ_id] = started_mono
                started_runs.add((item.job.id, item.run))
                item.started = started_mono
                item.state = "running"
                _publish_for(item)
                return

            if kind != "job_finished":
                return

            state = str(msg.get("state", ""))
            exit_code = int(msg.get("exit", 0 if state == "passed" else 1))
            runner = str(msg.get("runner", "local"))
            log_entry = {
                "log": msg.get("log") or "",
                "local_log": msg.get("local_log") or "",
                "runner": runner,
                "log_tail": msg.get("log_tail") or "",
                "vm_artifacts": msg.get("vm_artifacts") or "",
            }

            # Handle failure of a shared build prerequisite before any test occurrence runs.
            if item is None:
                if state != "passed":
                    if occ_id in seen_failed_prereqs:
                        return
                    seen_failed_prereqs.add(occ_id)
                    if exit_code == HOST_UNAVAILABLE_STATUS:
                        host_unavailable = f"{occ_id} reported host unusable (exit {HOST_UNAVAILABLE_STATUS})"
                        say(f"{HOST_UNAVAILABLE_PREFIX}{host_unavailable}")
                        try:
                            sds.stop_jobs(req_id, [], stop_admission=True, root=root)
                        except sds.SchedulerError:
                            pass
                    else:
                        dep_log, dep_host_lines = _emit_flake_failure_log(
                            root,
                            occ_id,
                            occ_id,
                            req_id=req_id,
                            entry=log_entry,
                            log_tail_text=str(msg.get("log_tail") or "") or None,
                            say=say,
                        )
                        if dep_host_lines:
                            host_unavailable = dep_host_lines[0].removeprefix(HOST_UNAVAILABLE_PREFIX)
                            say(f"{HOST_UNAVAILABLE_PREFIX}{host_unavailable}")
                            try:
                                sds.stop_jobs(req_id, [], stop_admission=True, root=root)
                            except sds.SchedulerError:
                                pass
                            return
                        dep_job = selection.definitions.by_id.get(occ_id)
                        dep_item = GateJob(dep_job, None, ("a build the runs need",)) if dep_job else None
                        if dep_item is not None:
                            dep_item.state = "failed"
                            dep_item.message = f"{occ_id} failed"
                            if dep_log is not None:
                                dep_item.log_path = dep_log
                            failed_runs.append(dep_item)  # type: ignore[arg-type]
                        for candidate in batch_runs:
                            cid = candidate.job.id
                            closure = closure_cache.get(cid)
                            if closure is None:
                                closure = frozenset(selection.definitions.dependency_closure(cid))
                                closure_cache[cid] = closure
                            if occ_id in closure:
                                failed_proofs.update(p.identity for p in candidate.proofs)
                return

            started_runs.add((item.job.id, item.run))
            if state == "passed":
                passed_runs.setdefault(item.job.id, set()).add(item.run)
                log_raw = msg.get("local_log") or (msg.get("log") if runner == "local" else "")
                if log_raw:
                    item.log_path = Path(str(log_raw))

            if state == "passed":
                if head_commit(root) != selection.head or not checkout_is_clean(root):
                    deferred_error.append(
                        FlakeGateError(f"The checkout changed while {item.id} ran; commit, then run {rerun} again.")
                    )
                    try:
                        sds.cancel(req_id, root=root, timeout=5.0)
                    except sds.SchedulerError:
                        pass
                    return
                if item.wall_started <= 0.0:
                    item.wall_started = batch_submitted_wall
                elapsed = float(msg.get("seconds", max(0.0, time.monotonic() - mono_started.get(occ_id, time.monotonic()))))
                item.state = "passed"
                # SDScheduler recorded the pass itself, under the environment it ran in; read where it stands now.
                try:
                    operation.refresh()
                except FlakeGateError as error:
                    deferred_error.append(error)
                    return
                established = 0
                recorded_any = bool(msg.get("flake_recorded"))
                for proof in item.proofs:
                    entry = selection.entries.get(proof.key) or {}
                    if entry.get("established") or item.run not in (entry.get("unsettled_runs") or ()):
                        recorded_any = True
                    established += bool(entry.get("established"))
                if recorded_any:
                    batch_recorded += 1
                if not recorded_any and any(proof.identity in failed_proofs for proof in item.proofs):
                    say(f"{item.id} passed in {describe_seconds(elapsed)}; it started before another run of the "
                        "same content failed, so it does not count.")
                elif established:
                    say(f"{item.id} passed in {describe_seconds(elapsed)}; "
                        f"{count(established, 'flake proof')} of {len(item.proofs)} now established.")
                else:
                    say(f"{item.id} passed in {describe_seconds(elapsed)}; "
                        f"recorded for {count(len(item.proofs), 'changed test file')}.")
                _publish_for(item)
                # Drop any still-queued occurrences that were settled externally (e.g. pass sign-off).
                newly_settled = [
                    other_occ for other_occ, other_item in items_by_occ.items()
                    if other_item.state == "waiting" and other_occ not in settled_sent
                    and _run_settled(selection, other_item.proofs, other_item.run)
                ]
                if newly_settled:
                    settled_sent.update(newly_settled)
                    batch_settled += len(newly_settled)
                    for other_occ in newly_settled:
                        items_by_occ[other_occ].state = "proven"
                    try:
                        sds.stop_jobs(req_id, newly_settled, stop_admission=False, kill_running=False, root=root)
                    except sds.SchedulerError:
                        pass
                return

            if exit_code == HOST_UNAVAILABLE_STATUS:
                item.state = "host-unavailable"
                host_unavailable = f"{item.id} reported host unusable (exit {HOST_UNAVAILABLE_STATUS})"
                say(f"{HOST_UNAVAILABLE_PREFIX}{host_unavailable}")
                try:
                    sds.stop_jobs(req_id, [], stop_admission=True, root=root)
                except sds.SchedulerError:
                    pass
                return

            item.log_path, item_host_lines = _emit_flake_failure_log(
                root,
                item.id,
                occ_id,
                req_id=req_id,
                entry=log_entry,
                log_tail_text=str(msg.get("log_tail") or "") or None,
                say=say,
                name_log_only=any(failed.job.id == item.job.id for failed in failed_runs),
            )
            if item_host_lines:
                item.state = "host-unavailable"
                host_unavailable = item_host_lines[0].removeprefix(HOST_UNAVAILABLE_PREFIX)
                say(f"{HOST_UNAVAILABLE_PREFIX}{host_unavailable}")
                try:
                    sds.stop_jobs(req_id, [], stop_admission=True, root=root)
                except sds.SchedulerError:
                    pass
                return

            item.state = "failed"
            item.message = f"{item.id} failed"
            further = any(failed.job.id == item.job.id for failed in failed_runs)
            failed_runs.append(item)
            failed_proofs.update(proof.identity for proof in item.proofs)
            # SDScheduler deletes the failed content's passes itself; the projection names the failed run and log.
            operation.note_failure(item)
            if further:
                say(f"{item.id} failed too.")
            elif keep_going:
                say("Independent runs continue; the remaining runs of its flake proofs stay pending.")
            else:
                say("No further job starts after this failure.")
            _publish_for(item)

        try:
            outcome = sds.follow_wait(req_id, on_line=say, on_event=_on_event, root=root)
        except sds.SchedulerError as error:
            raise FlakeGateError(f"lost connection to SDScheduler during Flake Gate: {error}") from error

        # Reconcile any occurrence or shared build prerequisite whose terminal event was
        # missed on the wait stream (including failures that finished before cancellation).
        if not deferred_error and (
            outcome.state != "passed"
            or any(item.state in ("waiting", "running") for item in items_by_occ.values())
        ):
            try:
                final_status = sds.status(req_id, root=root, auto_start=False)
            except sds.SchedulerError:
                final_status = {}
            for entry in final_status.get("jobs") or ():
                eid = str(entry.get("id") or "")
                estate = str(entry.get("state") or "")
                item = items_by_occ.get(eid)
                should_reconcile = (
                    (item is not None and item.state in ("waiting", "running") and estate in ("passed", "failed"))
                    or (item is None and estate == "failed" and eid not in seen_failed_prereqs)
                )
                if should_reconcile:
                    _on_event({
                        "event": "job_finished",
                        "job": eid,
                        "state": estate,
                        "exit": entry.get("exit", 0 if estate == "passed" else 1),
                        "runner": entry.get("runner") or "local",
                        "log": entry.get("log") or "",
                        "local_log": entry.get("local_log") or "",
                        "log_tail": entry.get("log_tail") or "",
                        "vm_artifacts": entry.get("vm_artifacts") or "",
                    })

        if deferred_error:
            raise deferred_error[0]

        if outcome.signal_number is not None:
            interrupted_status = 128 + outcome.signal_number
            break
        if outcome.state == "cancelled":
            interrupted_status = 130
            break
        if host_unavailable is not None:
            break
        if outcome.state == "failed" and not failed_runs and HOST_UNAVAILABLE_STATUS in outcome.failed_exits.values():
            host_unavailable = f"Flake Gate request {req_id} reported host unusable (exit {HOST_UNAVAILABLE_STATUS})"
            say(f"{HOST_UNAVAILABLE_PREFIX}{host_unavailable}")
            break
        if outcome.state == "failed" and not failed_runs:
            raise FlakeGateError(
                f"Flake Gate request {req_id} failed in SDScheduler: {outcome.verdict.get('reason', 'unknown error')}"
            )
        if outcome.state == "passed" and batch_runs and batch_recorded == 0 and batch_settled == 0:
            break

    say("Flake Gate capability skip summary: 0 skipped test executions.")
    operation.refresh()
    states = operation.publish()
    remaining = operation.outstanding(states)
    if interrupted_status is not None:
        say(f"The Flake Gate was interrupted. Every run that passed is kept; run {rerun} again to continue.")
        return interrupted_status
    if host_unavailable is not None:
        say(f"The Flake Gate did not finish, and no run failed: {host_unavailable}. "
            f"Runs that passed are kept; run {rerun} again once that is resolved.")
        return HOST_UNAVAILABLE_STATUS
    if failed_runs:
        not_run_count = sum(1 for job in plan_runs(selection)
                            if isinstance(job, FlakeRun) and (job.job.id, job.run) not in started_runs)
        pending = (f"{count(not_run_count, 'job')} did not start and {'stays' if not_run_count == 1 else 'stay'} pending"
                   if not_run_count else "")
        for line in mixed_result_lines(failed_runs, passed_runs):
            say(line)
        say(f"The Flake Gate failed: {failed_run_names(failed_runs)} failed" + (f"; {pending}" if pending else "")
            + ". Runs that passed are kept, and a failed run starts its flake proofs' runs again once it is repaired.")
        if keep_going or len(failed_runs) > 1:
            # A job's further failed runs named their logs as they failed.
            report_failed_jobs(list({job.job.id: job for job in reversed(failed_runs)}.values())[::-1], say)
        return ERROR_EXIT
    if remaining:
        say(f"The Flake Gate ended with {count(len(remaining), 'flake proof')} still outstanding:")
        for line in outstanding_lines(selection, remaining):
            say(line)
        say(f"Run {rerun} again.")
        return ERROR_EXIT
    report_widened_budgets(root, selection, say)
    say("Flake Gate satisfied. " + next_step)
    return 0


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--root", type=Path, default=SCRIPTS.parent)
    parser.add_argument("operation", choices=("run", "check", "ensure", "status"))
    parser.add_argument("--keep-going", action="store_true",
                        help="run, ensure: continue independent runs after a failure; any failure still fails the "
                             "gate")
    parser.add_argument("--accepts-commit",
                        help="ensure inside a linked worktree's make check: the clean commit make check started "
                             "on; a checkout that changed since is refused")
    parser.add_argument("--after-gate", action="store_true",
                        help="check after a linked worktree's make check ran its jobs")
    parser.add_argument("--merged-from",
                        help="ensure inside a chat's make check restarted on Mutator's mid-gate merge: the commit "
                             "the gate went on from; only the runs that merge made owed are made")
    arguments = parser.parse_args(argv)
    if arguments.keep_going and arguments.operation not in ("run", "ensure"):
        parser.error("--keep-going applies only to run and ensure")
    if arguments.accepts_commit is not None and arguments.operation != "ensure":
        parser.error("--accepts-commit applies only to ensure")
    if arguments.merged_from is not None:
        if arguments.operation != "ensure" or arguments.accepts_commit is not None:
            parser.error("--merged-from applies only to ensure, without --accepts-commit")
        if not re.fullmatch(r"[0-9a-f]{40}|[0-9a-f]{64}", arguments.merged_from):
            parser.error("--merged-from names a full commit id")
    if arguments.after_gate and arguments.operation != "check":
        parser.error("--after-gate applies only to check")
    root = arguments.root.resolve()
    say = (lambda text: print(text, file=sys.stderr, flush=True)) if arguments.operation == "check" \
        else (lambda text: print(text, flush=True))
    try:
        with record_lock(root):
            if arguments.operation == "run":
                return run(root, say, keep_going=arguments.keep_going)
            if arguments.operation == "ensure" and arguments.merged_from is not None:
                return ensure_after_merge(root, say, keep_going=arguments.keep_going,
                                          merged_from=arguments.merged_from)
            if arguments.operation == "ensure":
                return ensure(root, say, keep_going=arguments.keep_going, accepts=arguments.accepts_commit)
            if arguments.operation == "check":
                return check(root, say, after_gate=arguments.after_gate)
            return status(root, say)
    except FlakeGateHostUnavailable as error:
        print(f"SeedDesk host unusable: {error}", file=sys.stderr)
        return HOST_UNAVAILABLE_STATUS
    except (FlakeGateError, GateError, PendingError, ModelError, OSError) as error:
        print(f"Flake Gate: {error}", file=sys.stderr)
        return ERROR_EXIT


if __name__ == "__main__":
    raise SystemExit(command_main(main))
