#!/usr/bin/env python3
"""Test Jobs from the command line.

    test_jobs.py [--root ROOT] check [--all] [--under PATH ...] [--kept STORE [--kept-by WORDS | --take-only]]
                                                  make tree-check (a gate adds --kept)
    test_jobs.py [--root ROOT] pending [--format human|json] [--extend-stdin]
                                                  the pending jobs make gate-info adds
    test_jobs.py [--root ROOT] job JOB [--repeat N] [--only NAME ...]
                                                  make job ID=JOB [REPEAT=N] [ONLY=NAMES]
    test_jobs.py [--root ROOT] build-job JOB      whether JOB is a build job (exit 0), else 2
                                                  and why: how a build job's own pool request
                                                  is told from other focused lines

The host's comparison of the jobs with the newest clean full-route gate is
`python3 scripts/check_history.py --job-coverage`: the check history's one
reader, beside its other reports for people.

`pending` also counts the pending jobs by kind and estimates how long they
take, from each job's measured duration in the Test Worker Pool, as a gate
would once the pool has room, and how many bytes they write to the drives,
from what each job's own cgroup wrote in its last passing run. Either
estimate is unknown while any pending job has no such measurement. It says
which asset repositories it composed with SeedDesk, in the gate's own words, or
that it saw SeedDesk alone, and names every worktree the chat's workspace
holds in an asset repository the host's list leaves out. Of a clone the chat did
not open whose files a pending job reaches, it also says, as the gate's opening
does, when the proof store records its commit as first built against a SeedDesk
commit HEAD lacks and canonical changed an app-facing package since, naming
the commit to merge (`scripts/repository_compatibility.py`). `job` waits for
the Test Worker Pool like any other work outside a gate.

`check` validates the working tree, tracked and untracked files alike, so
mappings can be checked before they are committed, and holds the jobs to what
the tree declares (`scripts/test_job_coverage.py`). It also holds the Rust
files the checkout changes against its base to Clippy's commonest refusals
(`scripts/clippy_early.py`), so a gate meets them before anything compiles,
to the theme ratchet (`scripts/theme_ratchet.py`), so a rise in interface
literals fails before the theme-ratchet job, and, when the change reaches a
Desktop package or its test lists, holds those lists to the tests the sources
declare (`scripts/desktop_test_sources.py`), so an unregistered or stale test
fails before a Desktop test build compiles; a checkout without a base leaves
all three to their jobs. `job` reads the Desktop lists the same way, over the
whole tree, before queueing a job whose closure builds Desktop tests. It holds the human documentation to its reading budget
(`scripts/human_docs_budget.py`). It lists the first
problems; `--all` lists every one, and `--under PATH` only those that lie at
or below PATH, so one area of the tree can be checked while others are still
being mapped. A problem inside the clone of an asset repository a chat did not
open is not that chat's to repair: the check says what the proof store knows of
the SeedDesk that clone's commit was built against, and exits with status 3
instead of 1 when every problem it lists lies in such clones. With `--kept
STORE`, the shared proof store every gate names, a pass kept there for
exactly this tree, interpreter and base is taken and said instead of a scan,
and a scan's pass is kept (`scripts/tree_check_memo.py`), unless `--take-only`
says the caller only takes (the Flake Gate); `make tree-check` names none and
always scans. `pending`
compares the committed HEAD with its base exactly as a gate does, reading the
proof store only when `SEEDDESK_PROOF_STORE` names one; with `--extend-stdin`
it prints the JSON object it reads on standard input
with the pending jobs added as its `test_jobs` member, which is how
`make gate-info GATE_INFO_FORMAT=json` prints one document. `job` runs one job
with its build dependencies from the working tree's definitions and never
writes a proof. `--repeat N` runs the job itself N times, each run admitted by
the Test Worker Pool on its own, until one fails; `--only NAME` narrows a tests
job to the tests at or below NAME (a Rust test path such as
`frontend::tests::hosted`, or a Python module, class or test id). That is the
way to repeat one test or module: never start a test executable, or several,
beside the pool.
"""

from __future__ import annotations

import argparse
import contextlib
import functools
import json
import os
from pathlib import Path, PurePosixPath
import sys
import tomllib
from types import EllipsisType

if __name__ == "__main__" and __spec__ is None:
    # The tree check runs only code compiled from the checkout's sources, and knows which (scripts/tree_check_memo.py,
    # "the code it ran"): every module is compiled from its source into a private bytecode directory that starts
    # empty and goes as the program ends, by a loader that records the digest of the source it compiled, and this
    # program then runs as such a module itself. The directory is made first: nothing the check's key reads may have
    # changed since (`tree_check_memo._changed_since_start`). `scripts/flake_gate.py` begins the same way.
    import atexit
    import hashlib
    from importlib import machinery
    import runpy
    import shutil
    import tempfile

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
    # What the check reads, lists or runs from here on, in this process and its scan workers, is noted: a check
    # that reached outside what its key holds keeps no pass (`tree_check_memo.guard`).
    import tree_check_memo
    tree_check_memo.guard()
    runpy.run_module("test_jobs", run_name="__main__", alter_sys=True)
    raise SystemExit(0)
SCRIPTS = Path(__file__).resolve().parent
if os.fspath(SCRIPTS) not in sys.path:
    sys.path.insert(0, os.fspath(SCRIPTS))
import answer_timeout_check  # noqa: E402
import atomic_writes_check  # noqa: E402
import bypassed_constructor_check  # noqa: E402
import cargo_home_name_check  # noqa: E402
import dated_comment_check  # noqa: E402
import desktop_test_sources  # noqa: E402
import durable_download_check  # noqa: E402
import forbidden_text_check  # noqa: E402
import host_git_check  # noqa: E402
import stand_in_wait_check  # noqa: E402
import clippy_early  # noqa: E402
import command_line_check  # noqa: E402
import compiled_input_check  # noqa: E402
import cross_package_path_check  # noqa: E402
import counted_wait_check  # noqa: E402
import descriptor_path_check  # noqa: E402
import gate_output_check  # noqa: E402
import stage_name_check  # noqa: E402
import fixture_admission_check  # noqa: E402
import wall_deadline_check  # noqa: E402
import socket_table_text_check  # noqa: E402
import not_run_check  # noqa: E402
import hang_guard_check  # noqa: E402
import login_bound_check  # noqa: E402
import parents_mode_check  # noqa: E402
import scratch_hidden_check  # noqa: E402
import loop_thread_check  # noqa: E402
import widget_pick_check  # noqa: E402
import idle_clock_check  # noqa: E402
import desktop_neighbour_check  # noqa: E402
import test_clock_check  # noqa: E402
import kept_pass_checker_check  # noqa: E402
import process_sample_check  # noqa: E402
import launch_focus_check  # noqa: E402
import worker_answer_check  # noqa: E402
import guest_wait_bound_check  # noqa: E402
import guest_bound_check  # noqa: E402
import vm_slot_lock_check  # noqa: E402
import machine_name_check  # noqa: E402
import pidfd_pin_check  # noqa: E402
import unanswered_guard_check  # noqa: E402
import diverted_sleep_check  # noqa: E402
import footage_answer_check  # noqa: E402
import process_count_check  # noqa: E402
import human_docs_budget  # noqa: E402
import sleep_check  # noqa: E402
import unused_dependencies  # noqa: E402
import test_capabilities  # noqa: E402
import theme_ratchet  # noqa: E402
import root_boundary  # noqa: E402
import tree_check_memo  # noqa: E402
import tree_check_shadow  # noqa: E402
import tree_scan  # noqa: E402
from process_scope import command_main  # noqa: E402
from test_job_coverage import inventory_problems, rust_packages  # noqa: E402
from test_job_model import (  # noqa: E402
    APP_MANIFEST,
    DEFINITIONS_FILE,
    ModelError,
    Problem,
    Snapshot,
    Tree,
    WorkingTree,
    is_definitions,
    lies_under,
    read_snapshot,
    validate,
    with_repositories,
)
from gate_plan import (  # noqa: E402
    STORE_ENVIRONMENT,
    ComposedBase,
    PendingError,
    committed_snapshot,
    composed_base,
    head_commit,
    proof_store_directory,
    resolve_base,
    scheduler_plan,
)


MAX_REPORTED_PROBLEMS = 200
MAX_REPORTED_REASONS = 6
#: `check`'s status when every problem it lists lies in the clone of an app
#: repository the chat did not open (`scripts/test-all.sh` reads it).
CLONE_PROBLEMS_STATUS = 3
# The gate assessment `make gate-info` hands `pending --extend-stdin`.
MAX_ASSESSMENT_BYTES = 4 * 1024 * 1024
APP_BUILD_PREFIX = "build-app-"
#: What a Desktop test build job runs after compiling to check its tests' registration.
DESKTOP_REGISTRATION = "scripts/desktop_test_registration.py"
NO_JOBS_AT_HEAD = (f"HEAD defines no Test Jobs: {DEFINITIONS_FILE} is not committed or declares "
                   "no job, so no job is pending.")


def area_of(prefix: str) -> str:
    """A repository path as `--under` takes it: `./apps/x/` is `apps/x`, `.` the whole tree."""

    normalized = PurePosixPath(prefix).as_posix().lstrip("/")
    return "" if normalized == "." else normalized


def atomic_write_problems(tree: Tree) -> list[Problem]:
    """Refuses in-place file-publishing writes in Python and Rust (scripts/atomic_writes_check.py);
    repo-wide rule enforced by every gate regardless of pending jobs.
    """

    contents = tree.read_many(atomic_writes_check.scanned(tree.files()))
    return [Problem(path, f"{finding} — {rule}")
            for path, finding, rule in atomic_writes_check.tree_findings(contents)]


def sleep_problems(tree: Tree) -> list[Problem]:
    """Every pause in the tree that waits for nothing (scripts/sleep_check.py):
    a rule of the repository, not of one job, so every gate refuses one here,
    whatever its change makes pending."""

    contents = tree.read_many(sleep_check.scanned(tree.files()))
    return [Problem(path, f"{finding} — {rule}")
            for path, finding, rule in sleep_check.tree_findings(contents)]


def counted_wait_problems(tree: Tree) -> list[Problem]:
    """Every Python test loop that waits by counting how often it looked
    (scripts/counted_wait_check.py): a rule of the repository, not of one job,
    so every gate refuses one here, whatever its change makes pending."""

    contents = tree.read_many(counted_wait_check.scanned(tree.files()))
    return [Problem(path, f"{finding} — {rule}")
            for path, finding, rule in counted_wait_check.tree_findings(contents)]


def compiled_input_problems(tree: Tree) -> list[Problem]:
    """Refuses compile-time file includes via env vars whose files a checked test record cannot
    compare by identity (scripts/compiled_input_check.py); repo-wide rule enforced by every gate
    regardless of pending jobs.
    """

    contents = tree.read_many(compiled_input_check.scanned(tree.files()))
    return [Problem(path, f"{finding} — {rule}")
            for path, finding, rule in compiled_input_check.tree_findings(contents)]


def cross_package_path_problems(tree: Tree) -> list[Problem]:
    """Refuses module path attributes or include! compiling a file from another Cargo package
    (scripts/cross_package_path_check.py); repo-wide rule enforced by every gate regardless of
    pending jobs.
    """

    contents = tree.read_many(cross_package_path_check.scanned(tree.files()))
    return [Problem(path, f"{finding} — {rule}")
            for path, finding, rule in cross_package_path_check.tree_findings(contents)]


def stage_name_problems(tree: Tree) -> list[Problem]:
    """Refuses patterns matching atomic_file stage names without explaining why no live writer's
    stage is matched (scripts/stage_name_check.py); repo-wide rule enforced by every gate regardless
    of pending jobs.
    """

    contents = tree.read_many(stage_name_check.scanned(tree.files()))
    return [Problem(path, f"{finding} — {rule}")
            for path, finding, rule in stage_name_check.tree_findings(contents)]


def hang_guard_problems(tree: Tree) -> list[Problem]:
    """Refuses asyncio waits in Python tests whose wall-clock bound decides outcome without stating
    it only ends a hang (scripts/hang_guard_check.py); repo-wide rule enforced by every gate
    regardless of pending jobs.
    """

    contents = tree.read_many(hang_guard_check.scanned(tree.files()))
    return [Problem(path, f"{finding} — {rule}")
            for path, finding, rule in hang_guard_check.tree_findings(contents)]


def login_bound_problems(tree: Tree) -> list[Problem]:
    """Refuses wall-clock bounds that can end login startup (or Type=notify units) without
    explaining why they decide none (scripts/login_bound_check.py); repo-wide rule enforced by every
    gate regardless of pending jobs.
    """

    contents = tree.read_many(login_bound_check.scanned(tree.files()))
    return [Problem(path, f"{finding} — {rule}")
            for path, finding, rule in login_bound_check.tree_findings(contents)]


def test_clock_problems(tree: Tree) -> list[Problem]:
    """Refuses unauthorized references to the test clock's kernel word/dir, env reads by readers, or
    harness clock env reads outside test features (scripts/test_clock_check.py); repo-wide rule
    enforced by every gate regardless of pending jobs.
    """

    contents = tree.read_many(test_clock_check.scanned(tree.files()))
    return [Problem(path, f"{finding} — {rule}")
            for path, finding, rule in test_clock_check.tree_findings(contents)]


def kept_pass_checker_problems(tree: Tree) -> list[Problem]:
    """Every Python test that reaches a tree check's kept pass without the shared private checker, or that names a
    checker program or a tree to check built from the job's own checkout (scripts/kept_pass_checker_check.py): a
    rule of the repository, not of one job, so every gate refuses one here, whatever its change makes pending."""

    contents = tree.read_many(kept_pass_checker_check.scanned(tree.files()))
    return [Problem(path, f"{finding} — {rule}")
            for path, finding, rule in kept_pass_checker_check.tree_findings(contents)]


def machine_name_problems(tree: Tree) -> list[Problem]:
    """Refuses Python tests using fixed machine-wide transfer/socket names without explaining why
    nothing binds them beyond per-file limits, and counts below baseline
    (scripts/machine_name_check.py); repo-wide rule enforced by every gate.
    """

    contents = tree.read_many(machine_name_check.scanned(tree.files()))
    return [Problem(path, f"{finding} — {rule}")
            for path, finding, rule in machine_name_check.tree_findings(contents)]


def vm_slot_lock_problems(tree: Tree) -> list[Problem]:
    """Every test that builds a VM plan without a forwarding-port lock of its
    own (scripts/vm_slot_lock_check.py): a rule of the repository, not of one
    job, so every gate refuses one here, whatever its change makes pending."""

    contents = tree.read_many(vm_slot_lock_check.scanned(tree.files()))
    return [Problem(path, f"{finding} — {rule}")
            for path, finding, rule in vm_slot_lock_check.tree_findings(contents)]


def cargo_home_name_problems(tree: Tree) -> list[Problem]:
    """Refuses Cargo wrappers whose private Cargo home is unrecognized by the compiler-input witness
    (scripts/cargo_home_name_check.py); repo-wide rule enforced by every gate regardless of pending
    jobs.
    """

    contents = tree.read_many(cargo_home_name_check.scanned(tree.files()))
    return [Problem(path, f"{finding} — {rule}")
            for path, finding, rule in cargo_home_name_check.tree_findings(contents)]


def forbidden_text_problems(tree: Tree) -> list[Problem]:
    """Refuses real-shaped credentials and retired queue or Priority class names
    (scripts/forbidden_text_check.py); repo-wide rule enforced by every gate regardless of pending
    jobs.
    """

    contents = tree.read_many(forbidden_text_check.scanned(tree.files()))
    return [Problem(path, f"{finding} — {rule}")
            for path, finding, rule in forbidden_text_check.tree_findings(contents)]


def dated_comment_problems(tree: Tree) -> list[Problem]:
    """Every comment and document line that dates its text
    (scripts/dated_comment_check.py): a rule of the repository, not of one
    job, so every gate refuses one here, whatever its change makes pending."""

    contents = tree.read_many(dated_comment_check.scanned(tree.files()))
    return [Problem(path, f"{finding} — {rule}")
            for path, finding, rule in dated_comment_check.tree_findings(contents)]


def durable_download_problems(tree: Tree) -> list[Problem]:
    """Refuses guest recipe/tool downloads pinned from sources not declared to retain files
    (scripts/durable_download_check.py); repo-wide rule enforced by every gate regardless of pending
    jobs.
    """

    contents = tree.read_many(durable_download_check.scanned(tree.files()))
    return [Problem(path, f"{finding} — {rule}")
            for path, finding, rule in durable_download_check.tree_findings(contents)]


def pidfd_pin_problems(tree: Tree) -> list[Problem]:
    """Refuses pidfd_open failure inspection outside process_scope.pin_process and listed counts
    below baseline (scripts/pidfd_pin_check.py); repo-wide rule enforced by every gate regardless of
    pending jobs.
    """

    contents = tree.read_many(pidfd_pin_check.scanned(tree.files()))
    return [Problem(path, f"{finding} — {rule}")
            for path, finding, rule in pidfd_pin_check.tree_findings(contents)]


def unanswered_guard_problems(tree: Tree) -> list[Problem]:
    """Refuses condition kinds named by the VM executor's silent-provider guard check
    (scripts/unanswered_guard_check.py); repo-wide rule enforced by every gate regardless of pending
    jobs.
    """

    contents = tree.read_many(unanswered_guard_check.scanned(tree.files()))
    return [Problem(path, f"{finding} — {rule}")
            for path, finding, rule in unanswered_guard_check.tree_findings(contents)]


def diverted_sleep_problems(tree: Tree) -> list[Problem]:
    """Refuses stand-in clocks in Python tests whose sleep ends on an event for whichever task
    sleeps on it (scripts/diverted_sleep_check.py); repo-wide rule enforced by every gate regardless
    of pending jobs.
    """

    contents = tree.read_many(diverted_sleep_check.scanned(tree.files()))
    return [Problem(path, f"{finding} — {rule}")
            for path, finding, rule in diverted_sleep_check.tree_findings(contents)]


def footage_answer_problems(tree: Tree) -> list[Problem]:
    """Refuses time notifications to footage recorder apps without a subsequent wait for their
    answer (scripts/footage_answer_check.py); repo-wide rule enforced by every gate regardless of
    pending jobs.
    """

    contents = tree.read_many(footage_answer_check.scanned(tree.files()))
    return [Problem(path, f"{finding} — {rule}")
            for path, finding, rule in footage_answer_check.tree_findings(contents)]


def process_count_problems(tree: Tree) -> list[Problem]:
    """Refuses Python tests reading whole-process counts (allocated blocks, frozen objects, GC
    generations) without explaining why no other thread moves them (scripts/process_count_check.py);
    repo-wide rule enforced by every gate.
    """

    contents = tree.read_many(process_count_check.scanned(tree.files()))
    return [Problem(path, f"{finding} — {rule}")
            for path, finding, rule in process_count_check.tree_findings(contents)]


def bypassed_constructor_problems(tree: Tree) -> list[Problem]:
    """Refuses Python tests constructing product objects via __new__ beyond per-file limits, and
    counts below baseline (scripts/bypassed_constructor_check.py); repo-wide rule enforced by every
    gate regardless of pending jobs.
    """

    contents = tree.read_many(bypassed_constructor_check.scanned(tree.files()))
    return [Problem(path, f"{finding} — {rule}")
            for path, finding, rule in bypassed_constructor_check.tree_findings(contents)]


def host_git_problems(tree: Tree) -> list[Problem]:
    """Refuses raw Git calls on agent-writable folders beyond per-file limits, and counts below
    baseline (scripts/host_git_check.py); repo-wide rule enforced by every gate regardless of
    pending jobs.
    """

    contents = tree.read_many(host_git_check.scanned(tree.files()))
    return [Problem(path, f"{finding} — {rule}")
            for path, finding, rule in host_git_check.tree_findings(contents)]


def stand_in_wait_problems(tree: Tree) -> list[Problem]:
    """Refuses Python tests waiting on a stand-in call without explaining why it must happen beyond
    per-file limits, and counts below baseline (scripts/stand_in_wait_check.py); repo-wide rule
    enforced by every gate.
    """

    contents = tree.read_many(stand_in_wait_check.scanned(tree.files()))
    return [Problem(path, f"{finding} — {rule}")
            for path, finding, rule in stand_in_wait_check.tree_findings(contents)]


def command_line_problems(tree: Tree) -> list[Problem]:
    """Refuses programs reading process command lines without explaining how they handle a process
    inside execve (scripts/command_line_check.py); repo-wide rule enforced by every gate regardless
    of pending jobs.
    """

    contents = tree.read_many(command_line_check.scanned(tree.files()))
    return [Problem(path, f"{finding} — {rule}")
            for path, finding, rule in command_line_check.tree_findings(contents)]


def answer_timeout_problems(tree: Tree) -> list[Problem]:
    """Refuses programs bounding a peer's answer with a short wall-clock timeout without explanation
    (scripts/answer_timeout_check.py); repo-wide rule enforced by every gate regardless of pending
    jobs.
    """

    contents = tree.read_many(answer_timeout_check.scanned(tree.files()))
    return [Problem(path, f"{finding} — {rule}")
            for path, finding, rule in answer_timeout_check.tree_findings(contents)]


def descriptor_path_problems(tree: Tree) -> list[Problem]:
    """Every descriptor path built outside the spawner for a launched child
    (scripts/descriptor_path_check.py): a rule of the repository, not of one
    job, so every gate refuses one here, whatever its change makes pending."""

    contents = tree.read_many(descriptor_path_check.scanned(tree.files()))
    return [Problem(path, f"{finding} — {rule}")
            for path, finding, rule in descriptor_path_check.tree_findings(contents)]


def gate_output_problems(tree: Tree) -> list[Problem]:
    """Refuses hardcoded gate output names in non-test host Rust (scripts/gate_output_check.py):
    hosts must read them only via seeddesk_workflow::gate_outputs; enforced by every gate regardless
    of pending jobs.
    """

    contents = tree.read_many(gate_output_check.scanned(tree.files()))
    return [Problem(path, f"{finding} — {rule}")
            for path, finding, rule in gate_output_check.tree_findings(contents)]


def app_build_job_problems(snapshot: Snapshot) -> list[Problem]:
    """A job named as an app's payload build must be one. The scheduler, the
    gate and the store read that name as `runtime_components.is_component`
    does, and only an app of the catalog has a component behind it."""

    manifests = {path.rsplit("/", 2)[-2] for path in snapshot.tree.files() if path.endswith(f"/{APP_MANIFEST}")}
    return [Problem(DEFINITIONS_FILE, f"{DEFINITIONS_FILE}: job {job.id!r} is named as the payload build of app "
                                      f"{job.id.removeprefix(APP_BUILD_PREFIX)!r}, which no {APP_MANIFEST} declares; "
                                      "a build beside an app's payload needs a name without that prefix and its own output route")
            for job in snapshot.definitions.jobs
            if job.id.startswith(APP_BUILD_PREFIX) and job.id.removeprefix(APP_BUILD_PREFIX) not in manifests]


def human_docs_budget_problems(tree: Tree) -> list[Problem]:
    """The human documentation past its reading budget
    (scripts/human_docs_budget.py): a rule of the repository, not of one job,
    so every gate refuses it here, whatever its change makes pending."""

    contents = tree.read_many(human_docs_budget.scanned(tree.files()))
    return [Problem(path, f"{finding} — {rule}")
            for path, finding, rule in human_docs_budget.tree_findings(contents)]


def unused_dependency_problems(tree: Tree, unchanged: frozenset[str] | None = None) -> list[Problem]:
    """Refuses declared but unused Rust dependencies (scripts/unused_dependencies.py) repo-wide;
    unreadable manifests are left to inventory rules. Unchanged asset repos (read once by check for
    its key) add nothing.
    """

    try:
        packages, _problems = rust_packages(tree)
    except ModelError:
        return []
    found = unused_dependencies.gated_findings(tree, [package.manifest for package in packages], unchanged)
    return [Problem(path, f"{finding} — {rule}") for path, finding, rule in found]


class BaseChanges:
    """Working tree files vs checkout base, read once for change-scoped checks; canonical, flake
    hunt, or refused bases have none, deferring to mandatory gate jobs. Reuses check's composed_base
    read so kept-pass keys stay consistent.
    """

    def __init__(self, root: Path, snapshot: Snapshot, base: ComposedBase | None | EllipsisType = ...):
        self.root = root
        self.snapshot = snapshot
        composed = composed_base(root) if base is ... else base
        self.base: Tree | None = None if composed is None else composed.tree
        self.base_files: dict[str, str] = {} if composed is None else dict(composed.files)
        self.contents: dict[str, bytes] = {}

    def changed(self, paths: list[str]) -> list[str]:
        """The `paths` whose content differs from the base's, an app
        repository's only where the base has that repository."""
        if self.base is None:
            return []
        wanted = [path for path in paths if path not in self.contents]
        self.contents.update(self.snapshot.tree.read_many(wanted))
        based = {"/".join(path.split("/")[:2]) for path in self.base_files if path.startswith("app-repositories/")}
        return [path for path in paths if path in self.contents
                and (not path.startswith("app-repositories/") or "/".join(path.split("/")[:2]) in based)
                and self.base_files.get(path) != clippy_early.blob_id(self.contents[path])]


def early_clippy_problems(root: Path, snapshot: Snapshot, changes: BaseChanges | None = None) -> list[Problem]:
    """Clippy's commonest refusals in the Rust files the working tree changes
    against the checkout's base (scripts/clippy_early.py), found before any
    job compiles. Without a base they are left to Clippy (`BaseChanges`)."""

    changes = changes or BaseChanges(root, snapshot)
    tree = snapshot.tree
    files = tree.files()
    rust = clippy_early.scanned(files)
    changed = changes.changed(rust)
    contents = changes.contents
    if not changed:
        return []
    try:
        packages, _problems = rust_packages(tree)
    except ModelError:
        return []
    manifests = {}
    for path, data in tree.read_many(package.manifest for package in packages).items():
        try:
            manifests[path] = tomllib.loads(data.decode("utf-8"))
        except (UnicodeDecodeError, tomllib.TOMLDecodeError):
            continue
    families = {package.manifest: package.family for package in packages}
    commands = [job.command for job in snapshot.definitions.jobs if job.id.startswith("clippy")]

    def read(path: str) -> bytes | None:
        if path in contents:
            return contents[path]
        return tree.read_many([path]).get(path)

    found = clippy_early.tree_findings(changed, files, read, clippy_early.packages_of(manifests, families, commands))
    return [Problem(path, f"{finding} — {rule}") for path, finding, rule in found]


def early_desktop_registration_problems(root: Path, snapshot: Snapshot,
                                        changes: BaseChanges | None = None) -> list[Problem]:
    """Enforces Desktop test lists match source declarations (scripts/desktop_test_sources.py) early
    when a Desktop package, list, or family changes vs base, failing before compilation. Without a
    base, left to Desktop test build jobs.
    """

    changes = changes or BaseChanges(root, snapshot)
    if changes.base is None:
        return []
    tree = snapshot.tree
    files = tree.files()
    try:
        packages, _problems = rust_packages(tree)
    except ModelError:
        return []
    manifests = {package.name: package.manifest for package in packages if package.family == "root"}
    directories = desktop_test_sources.directories(
        manifests, lambda path: tree.read_many([path]).get(path) if path in files else None)
    changed = changes.changed([path for path in files if desktop_test_sources.watched(path, directories)])
    removed = [path for path in changes.base_files
               if path not in files and desktop_test_sources.watched(path, directories)]
    if not changed and not removed:
        return []
    return desktop_registration_problems(tree, changes.contents, manifests)


def desktop_registration_problems(tree: Tree, contents: dict[str, bytes] | None = None,
                                  manifests: dict[str, str] | None = None) -> list[Problem]:
    """Enforces Desktop test lists match whole-tree source declarations
    (scripts/desktop_test_sources.py). Reuses and populates contents cache and accepts pre-read root
    manifests.
    """

    files = tree.files()
    if manifests is None:
        try:
            packages, _problems = rust_packages(tree)
        except ModelError:
            return []
        manifests = {package.name: package.manifest for package in packages if package.family == "root"}
    contents = {} if contents is None else contents

    def read(path: str) -> bytes | None:
        if path not in files:
            return None
        if path not in contents:
            contents.update(tree.read_many([path]))
        return contents.get(path)

    return [Problem(path, problem) for path, problem in desktop_test_sources.tree_problems(manifests, files, read)]


def early_theme_problems(root: Path, snapshot: Snapshot, changes: BaseChanges | None = None) -> list[Problem]:
    """Runs theme ratchet (scripts/theme_ratchet.py) against base changes when adding interface
    literals or touching manifests/baseline, catching rises before the ratchet job. Without a base,
    left to that job.
    """

    changes = changes or BaseChanges(root, snapshot)
    if changes.base is None:
        return []
    files = snapshot.tree.files()
    changed = changes.changed([path for path in files if theme_ratchet.watched(path)])
    removed = [path for path in changes.base_files if theme_ratchet.watched(path) and path not in files]
    if not changed and not removed:
        return []
    before = changes.base.read_many([path for path in changed + removed if path in changes.base_files])
    touched = {path: (before.get(path), changes.contents.get(path)) for path in changed + removed}
    try:
        found = theme_ratchet.changed_problems(root, files, touched)
    except theme_ratchet.RatchetError as error:
        return [Problem(theme_ratchet.BASELINE.as_posix(), f"theme ratchet: {error}")]
    return [Problem(theme_ratchet.BASELINE.as_posix(), f"theme ratchet: {problem}") for problem in found]


#: Per-file rules run by check in report order via findings(path, content) and scanned(paths). Rules
#: with shrinking exemption lists run stale_findings(contents) after file findings; cross-file rules
#: precompute kwargs via settle(contents).
WHOLE_FILE_RULES = (atomic_writes_check, sleep_check, counted_wait_check, diverted_sleep_check,
                    process_count_check, bypassed_constructor_check, host_git_check,
                    stand_in_wait_check, command_line_check, answer_timeout_check,
                    descriptor_path_check, gate_output_check, stage_name_check,
                    vm_slot_lock_check, compiled_input_check, cross_package_path_check, machine_name_check,
                    cargo_home_name_check, dated_comment_check, durable_download_check, pidfd_pin_check,
                    hang_guard_check, footage_answer_check,
                    fixture_admission_check, wall_deadline_check,
                    unanswered_guard_check,
                    launch_focus_check, guest_wait_bound_check, guest_bound_check,
                    login_bound_check, socket_table_text_check,
                    parents_mode_check, not_run_check, scratch_hidden_check, loop_thread_check,
                    widget_pick_check, idle_clock_check, desktop_neighbour_check,
                    test_clock_check, kept_pass_checker_check, process_sample_check, worker_answer_check)


def _settled(function, *arguments) -> tree_scan.Outcome:
    """What `function(*arguments)` returned or raised, for `check` to take
    where it reports it."""
    try:
        return tree_scan.Outcome(function(*arguments))
    except Exception as error:
        return tree_scan.Outcome(error=error)


def one_rule_after_another(root: Path, snapshot: Snapshot, unchanged: frozenset[str] | None = None) -> list[Problem]:
    """What `tree_problems` reports, each step reading the tree itself in turn."""

    tree = snapshot.tree
    problems = validate(snapshot)
    if not any(is_definitions(problem.path) for problem in snapshot.problems):
        problems.extend(inventory_problems(root, snapshot))
    problems.extend(atomic_write_problems(tree))
    problems.extend(sleep_problems(tree))
    problems.extend(counted_wait_problems(tree))
    problems.extend(diverted_sleep_problems(tree))
    problems.extend(process_count_problems(tree))
    problems.extend(bypassed_constructor_problems(tree))
    problems.extend(host_git_problems(tree))
    problems.extend(stand_in_wait_problems(tree))
    problems.extend(command_line_problems(tree))
    problems.extend(answer_timeout_problems(tree))
    problems.extend(descriptor_path_problems(tree))
    problems.extend(gate_output_problems(tree))
    problems.extend(stage_name_problems(tree))
    problems.extend(hang_guard_problems(tree))
    problems.extend(login_bound_problems(tree))
    problems.extend(test_clock_problems(tree))
    problems.extend(footage_answer_problems(tree))
    problems.extend(compiled_input_problems(tree))
    problems.extend(cross_package_path_problems(tree))
    problems.extend(vm_slot_lock_problems(tree))
    problems.extend(cargo_home_name_problems(tree))
    problems.extend(machine_name_problems(tree))
    problems.extend(dated_comment_problems(tree))
    problems.extend(durable_download_problems(tree))
    problems.extend(pidfd_pin_problems(tree))
    problems.extend(unanswered_guard_problems(tree))
    problems.extend(kept_pass_checker_problems(tree))
    problems.extend(forbidden_text_problems(tree))
    problems.extend(human_docs_budget_problems(tree))
    problems.extend(app_build_job_problems(snapshot))
    problems.extend(unused_dependency_problems(tree, unchanged))
    problems.extend(test_capabilities.checker_problems(tree))
    problems.extend(Problem(path, f"{path}: {message}") for path, message in root_boundary.problems(tree, root))
    return problems


def tree_problems(root: Path, snapshot: Snapshot, *, processes: int | None = None,
                  unchanged: frozenset[str] | None = None,
                  shadow: tree_check_shadow.Shadow | None = None) -> list[Problem]:
    """All check problems in deterministic order matching one_rule_after_another
    (definitions/mappings, then repo rules), reading each file once and fanning per-file scans
    across processes via tree_scan. Reuses unchanged for unused_dependency_problems and shadow pair
    cache (scripts/tree_check_shadow.py) for matching code/context/digest.
    """

    tree = snapshot.tree
    files = tree.files()
    capabilities = _settled(test_capabilities.TreeCapabilities, tree)
    rules = {module.__name__: tree_scan.Rule(module.scanned(files), module.findings) for module in WHOLE_FILE_RULES}
    if capabilities.error is None:
        rules["capabilities"] = tree_scan.Rule(capabilities.result.source_paths(), capabilities.result.read)
    if "root/Cargo.toml" in files:
        boundary = root_boundary.context(files)
        rules["root_boundary"] = tree_scan.Rule(
            root_boundary.selected_sources(files), lambda path, data: root_boundary.file_facts(path, data, boundary))
    try:
        contents = tree.read_many(dict.fromkeys(path for rule in rules.values() for path in rule.paths))
    except ModelError:
        # A file that cannot be read is reported as the step that meets it first reports it.
        return one_rule_after_another(root, snapshot, unchanged)
    settled = {module.__name__: {} for module in WHOLE_FILE_RULES}
    for module in WHOLE_FILE_RULES:
        if hasattr(module, "settle"):
            own = {path: contents[path] for path in rules[module.__name__].paths}
            settled[module.__name__] = module.settle(own)
            rules[module.__name__] = tree_scan.Rule(rules[module.__name__].paths,
                                                    functools.partial(module.findings, **settled[module.__name__]))
    pair_state = None
    scan_rules = rules
    if shadow is not None:
        try:
            pair_state = shadow.prepare(contents, settled, rules)
            scan_rules = pair_state[1]
        except Exception:  # noqa: BLE001 - cache faults fall back cleanly to a full fresh scan
            pair_state = None
            scan_rules = rules
            print(tree_check_shadow.FAULT_WORDS, file=sys.stderr, flush=True)
    with tree_scan.Scan(contents, scan_rules, count=processes) as scan:
        problems = validate(snapshot)
        # The inventory rules read the jobs; until the definitions read cleanly
        # they would only repeat that as coverage lost.
        if not any(is_definitions(problem.path) for problem in snapshot.problems):
            problems.extend(inventory_problems(root, snapshot))
        human_docs = _settled(human_docs_budget_problems, tree)
        forbidden_text = _settled(forbidden_text_problems, tree)
        app_builds = _settled(app_build_job_problems, snapshot)
        unused = _settled(unused_dependency_problems, tree, unchanged)
        # What a rule judges of its files together reads their contents alone, never what the scan finds: it is
        # judged here, beside the scan, and reported after the rule's own findings, as alone.
        stale = {module.__name__: _settled(module.stale_findings,
                                           {path: contents[path] for path in module.scanned(files)})
                 for module in WHOLE_FILE_RULES if hasattr(module, "stale_findings")}
        found = scan.results()
    if pair_state is not None:
        reused_map, _remaining, contexts, content_digests, kept_entries, reused_count = pair_state
        for rule_name, rule_reused in reused_map.items():
            found.setdefault(rule_name, {}).update(rule_reused)
        try:
            record = shadow.finish(contents, settled, found, contexts, content_digests, kept_entries, reused_count)
            print(tree_check_shadow.REUSE_WORDS.format(**record), file=sys.stderr, flush=True)
        except Exception:  # noqa: BLE001 - a record only: the verdict stands whatever happens here
            print(tree_check_shadow.FAULT_WORDS, file=sys.stderr, flush=True)
    for module in WHOLE_FILE_RULES:
        outcomes = found[module.__name__]
        problems.extend(Problem(path, f"{finding} — {rule}")
                        for path in sorted(outcomes) for finding, rule in outcomes[path].value)
        if module.__name__ in stale:
            problems.extend(Problem(path, f"{finding} — {rule}")
                            for path, finding, rule in stale[module.__name__].value)
    problems.extend(forbidden_text.value)
    problems.extend(human_docs.value)
    problems.extend(app_builds.value)
    problems.extend(unused.value)
    reads = {path: outcome.value for path, outcome in found.get("capabilities", {}).items()}
    capabilities.value.check_selectors(reads)
    problems.extend(capabilities.value.problems(reads))
    facts = {path: outcome.value for path, outcome in found.get("root_boundary", {}).items()}
    problems.extend(Problem(path, f"{path}: {message}")
                    for path, message in root_boundary.problems(tree, root, contents=contents, facts=facts))
    return problems


def check(root: Path, *, every: bool = False, under: tuple[str, ...] = (), processes: int | None = None,
          kept: tree_check_memo.KeptPasses | None = None) -> int:
    """Implements make tree-check and the first step of every gate. Uses --kept
    (scripts/tree_check_memo.py) to reuse an exact-tree pass and save full scans unless caller only
    takes; scans unconditionally otherwise.
    """
    tree = with_repositories(root, WorkingTree(root), side="working")
    # What git answers is read once, and the key holds the very answer the check then decides by: the base it
    # compares the working tree with, and which composed repositories are left as their bases had them, which no
    # working file shows. A change of either after this, undone or not, changes neither the verdict nor the key.
    base = composed_base(root)
    unchanged = unused_dependencies.unchanged_repositories(tree)
    # The key is read before anything else of the tree is: what the check then reads, the definitions and every
    # `tjm.json` included, either is what the key read or makes its second reading, after the scan, differ.
    before = None if kept is None else kept.key(root, tree, base=base, unchanged=unchanged)
    if kept is not None and before is None and kept.refused:
        # A check that only takes keeps nothing in any case: what the refusal cost it is the take.
        words = tree_check_memo.NOT_TAKEN_WORDS if kept.takes else tree_check_memo.REFUSED_WORDS
        print(words.format(reason=kept.refused), file=sys.stderr, flush=True)
    snapshot = read_snapshot(tree)
    if before is not None and kept.passed(before):
        print(tree_check_memo.KEPT_WORDS.format(short=before.short), flush=True)
        problems = []
    else:
        with kept.scan_slot() if kept is not None else contextlib.nullcontext():
            if before is not None and kept.passed(before):
                print(tree_check_memo.KEPT_WORDS.format(short=before.short), flush=True)
                problems = []
            else:
                # A gate's scan reuses verified `(rule, file)` results kept for the same code, settled context and
                # file content digest, scanning only changed or uncached files fresh (`scripts/tree_check_shadow.py`).
                # A check that only takes (the Flake Gate's, whose program reads what no key holds) uses no pair cache.
                shadow = None
                if before is not None and not kept.takes:
                    interpreter = json.dumps(before.document["interpreter"], sort_keys=True)
                    code = tree_check_shadow.code_key(before.observed, tree_check_memo.SCRIPTS.parent, interpreter)
                    shadow = tree_check_shadow.Shadow(kept.directory.parent, code=code)
                    kept.places.append(shadow.directory)  # its own, which its guard is to take as no input
                problems = tree_problems(root, snapshot, processes=processes, unchanged=unchanged,
                                          shadow=shadow)
                changes = BaseChanges(root, snapshot, base)
                problems.extend(early_clippy_problems(root, snapshot, changes))
                problems.extend(early_theme_problems(root, snapshot, changes))
                problems.extend(early_desktop_registration_problems(root, snapshot, changes))
                if before is not None and not problems and not kept.takes:
                    counts = {"jobs": len(snapshot.definitions.jobs), "entries": len(snapshot.entries)}
                    if not kept.keep(before, root, base=base, unchanged=unchanged, **counts) and kept.refused:
                        print(tree_check_memo.REFUSED_WORDS.format(reason=kept.refused), file=sys.stderr, flush=True)

    prefixes = tuple(dict.fromkeys(area_of(prefix) for prefix in under))
    files = snapshot.tree.files()
    for prefix in prefixes:
        if prefix and not any(lies_under(path, prefix) for path in files):
            print(f"Tree check: {prefix} is no file or directory of the working tree.", file=sys.stderr)
            return 2
    area = ", ".join(prefix or "the whole tree" for prefix in prefixes)
    shown = [problem for problem in problems
             if not prefixes or any(lies_under(problem.path, prefix) for prefix in prefixes)]
    elsewhere = len(problems) - len(shown)
    if not shown:
        if not prefixes:
            print(
                f"Tree check: {len(snapshot.definitions.jobs)} jobs and the entries of {len(snapshot.entries)} "
                "files are complete and consistent, and the jobs cover every test the tree declares."
            )
        elif elsewhere:
            print(f"Tree check: no problem under {area}; {elsewhere} problem(s) lie elsewhere in the working tree.")
        else:
            print(f"Tree check: no problem under {area}, and none anywhere else in the working tree.")
        return 0
    if prefixes:
        print(f"Tree check: {len(shown)} problem(s) under {area}, of {len(problems)} in the working tree:")
    else:
        print(f"Tree check: {len(problems)} problem(s) in the working tree:")
    listed = shown if every else shown[:MAX_REPORTED_PROBLEMS]
    for problem in listed:
        print(f"  - {problem}")
    if len(listed) < len(shown):
        print(f"  - ... and {len(shown) - len(listed)} more; scripts/test_jobs.py check --all lists every one")
    lines, only_clones = clone_problem_lines(root, shown)
    for line in lines:
        print(line)
    return CLONE_PROBLEMS_STATUS if only_clones else 1


def clone_problem_lines(root: Path, problems: list[Problem]) -> tuple[list[str], bool]:
    """Formats diagnostics for problems in unopened app repo clones (where chats cannot edit:
    compatibility against this SeedDesk or proof store showing newer SeedDesk via
    scripts/repository_compatibility.py). Applies only in chat workspaces.
    """

    import app_location
    import repository_compatibility
    from test_job_gate import WORKSPACE_ENVIRONMENT, opened_repository_worktrees
    from test_job_model import repository_head

    if not os.path.isabs(os.environ.get(WORKSPACE_ENVIRONMENT, "")) or not problems:
        return [], False
    try:
        named = {repository.name: repository.checkout for repository in app_location.host_repositories()}
    except app_location.HostInputError:
        return [], False
    opened = {os.path.realpath(path) for _name, path in opened_repository_worktrees(root)}
    prefix = f"{app_location.REPOSITORIES_DIRECTORY}/"

    def clone_of(problem: Problem) -> str | None:
        name = problem.path[len(prefix):].split("/", 1)[0] if problem.path.startswith(prefix) else ""
        return name if name in named and os.path.realpath(named[name]) not in opened else None

    clones = {name: named[name] for name in map(clone_of, problems) if name is not None}
    if not clones:
        return [], False
    only_clones = all(clone_of(problem) is not None for problem in problems)
    try:
        head = head_commit(root)
        commits = {name: repository_head(checkout) for name, checkout in clones.items()}
    except (ModelError, PendingError, OSError):
        return [], only_clones
    findings = repository_compatibility.assess_repositories(root, head, commits)
    lines = [finding.failure_line() for _name, finding in sorted(findings.items())]
    if not only_clones:
        return lines, False
    one = len(clones) == 1
    where = "the clone of the asset repository" if one else "the clones of the asset repositories"
    lines.append(f"Every problem above lies in {where} {', '.join(sorted(clones))}, which this chat did not open "
                 "and cannot change: no entry of its own repairs them.")
    if not findings:
        try:
            tip = repository_compatibility.canonical_tip(root)
            moved = tip is not None and tip not in repository_compatibility.contained(root, head, [tip])
        except ModelError:
            tip, moved = None, False
        if moved:
            lines.append(f"Canonical has moved since this commit's base, and {'that clone' if one else 'those clones'} "
                         "may stand at a commit made for the newer SeedDesk: merge canonical "
                         f"(git merge {tip}) and run the check again. If the problems remain, the repository itself "
                         "needs repairing, in a chat that opens it.")
        elif tip is not None:
            lines.append("This commit already contains canonical, so the repository itself needs repairing, in a "
                         "chat that opens it.")
    return lines, only_clones


def pending_counts(plan) -> dict[str, int]:

    counts: dict[str, int] = {}
    for item in plan.pending:
        counts[item.job.kind] = counts.get(item.job.kind, 0) + 1
    return dict(sorted(counts.items()))


def pending_estimate(plan, root: Path | None = None) -> tuple[float | None, list[str], int | None, list[str]]:
    """Estimated runtime (if SDScheduler has room) and expected written bytes for pending jobs, plus
    lists of unmeasured jobs. Either estimate is None while any pending job lacks measurements.
    """

    import sdscheduler_client as sds
    import test_job_gate

    measured = sds.read_measurements(root)
    cpus, target = sds.local_worker_capacity(root)
    unknown = [item.job.id for item in plan.pending
               if not isinstance((measured.get(item.job.id) or {}).get("seconds"), (int, float))]
    jobs = [test_job_gate.GateJob(item.job, None) for item in plan.pending]
    seconds = test_job_gate.estimate_remaining(
        jobs, measured, plan.definitions, cpus=cpus, target=target,
        now=0.0)
    written, unwritten = pending_writes(plan, measured)
    return seconds, unknown, written, unwritten


def pending_writes(plan, measured: dict[str, dict]) -> tuple[int | None, list[str]]:
    """The bytes the pending jobs wrote in their last measured passing runs,
    summed, and the jobs whose writes were never measured."""

    total, unknown = 0, []
    for item in plan.pending:
        written = (measured.get(item.job.id) or {}).get("written_bytes")
        if isinstance(written, int) and not isinstance(written, bool) and written >= 0:
            total += written
        else:
            unknown.append(item.job.id)
    return (None if unknown else total), unknown


def describe_bytes(count: int) -> str:
    value = float(count)
    for unit in ("bytes", "KB", "MB", "GB"):
        if value < 1000 or unit == "GB":
            return f"{int(value)} {unit}" if unit == "bytes" else f"{value:.1f} {unit}"
        value /= 1000
    return f"{value:.1f} TB"


def pending_document(root: Path) -> tuple[dict[str, object], int]:

    try:
        head = head_commit(root)
        base = resolve_base(root)
        store = proof_store_directory()
        snapshot = committed_snapshot(root, head)
        if not snapshot.definitions.jobs:
            return {"schema": 1, "head": head, "base": base, "pending": [], "note": NO_JOBS_AT_HEAD}, 0
        plan = scheduler_plan(root, head, base, snapshot=snapshot, ignore_proofs=store is None)
    except (PendingError, ModelError) as error:
        return {"schema": 1, "pending": None, "error": str(error)[:4096]}, 1
    try:
        estimate, unmeasured, written, unwritten = pending_estimate(plan, root=root)
    except Exception:  # noqa: BLE001 - an estimate is advice; the pending jobs stand without it
        estimate, unmeasured, written, unwritten = None, [], None, []
    from test_job_gate import composition_lines

    return {
        "schema": 1,
        "head": plan.head,
        "base": plan.base,
        "app_repositories": composition_lines(root, snapshot.tree),
        "app_repository_compatibility": [finding.document() for finding in clone_findings(root, plan, store)],
        "proof_store": None if store is None else os.fspath(store),
        "jobs": len(plan.definitions.jobs),
        "counts": pending_counts(plan),
        "estimate_seconds": None if estimate is None else round(estimate, 1),
        "unmeasured": unmeasured,
        "estimate_written_bytes": written,
        "unmeasured_writes": unwritten,
        "pending": [
            {"id": item.job.id, "kind": item.job.kind, "key": item.key,
             **({"host_condition": item.host_condition} if item.host_condition else {}),
             "reasons": [reason.document() for reason in item.reasons]}
            for item in plan.pending
        ],
        "proven_changed": list(plan.proven),
        "problems": len(plan.problems),
    }, 0


def clone_findings(root: Path, plan, store: Path | None) -> list:
    """What the gate's opening would say about the clones the pending jobs
    reach (`test_job_gate.clone_compatibility`), including source-only changes
    in an app-facing package."""

    from test_job_gate import clone_compatibility, gated_repositories

    findings = clone_compatibility(root, plan.head, gated_repositories(plan.snapshot),
                                   [item.job.id for item in plan.pending], store)
    return [finding for _name, finding in sorted(findings.items()) if finding.before_gate]


def pending_json(root: Path, *, extend_stdin: bool) -> int:
    document, status = pending_document(root)
    if not extend_stdin:
        print(json.dumps(document, sort_keys=True, separators=(",", ":")))
        return status
    # One document for make gate-info: the readiness assessment's own object,
    # every member unchanged, with the Test Jobs document as one more member.
    assessment = None
    data = sys.stdin.buffer.read(MAX_ASSESSMENT_BYTES + 1)
    if len(data) <= MAX_ASSESSMENT_BYTES:
        try:
            assessment = json.loads(data.decode("utf-8"))
        except (UnicodeDecodeError, ValueError):
            assessment = None
    if not isinstance(assessment, dict) or "test_jobs" in assessment:
        print("make gate-info: the gate assessment printed no JSON object; only the Test Jobs "
              "section follows.", file=sys.stderr)
        print(json.dumps({"test_jobs": document}, ensure_ascii=False, sort_keys=True, separators=(",", ":")))
        return 1
    assessment["test_jobs"] = document
    print(json.dumps(assessment, ensure_ascii=False, sort_keys=True, separators=(",", ":")))
    return status


def pending(root: Path, output_format: str, *, extend_stdin: bool = False) -> int:
    if output_format == "json":
        return pending_json(root, extend_stdin=extend_stdin)
    try:
        head = head_commit(root)
        base = resolve_base(root)
        store = proof_store_directory()
        snapshot = committed_snapshot(root, head)
        if not snapshot.definitions.jobs:
            print("Test Jobs")
            print(NO_JOBS_AT_HEAD)
            return 0
        plan = scheduler_plan(root, head, base, snapshot=snapshot, ignore_proofs=store is None)
    except (PendingError, ModelError) as error:
        print("Test Jobs")
        print(f"Pending jobs: unavailable: {error}")
        return 1
    print("Test Jobs")
    if plan.base is None:
        print(f"Comparison: canonical checkout at {plan.head[:12]}; there is no base, "
              "so every job without a proof is pending")
    else:
        print(f"Comparison: {plan.base[:12]}..{plan.head[:12]}")
    from test_job_gate import composition_lines

    for line in composition_lines(root, snapshot.tree):
        print(line)
    for finding in clone_findings(root, plan, store):
        print(finding.line())
    if store is None:
        print(f"Proof store: none; {STORE_ENVIRONMENT} is not set, so no job counts as proven")
    else:
        print(f"Proof store: {store}")
    if plan.problems:
        print(f"HEAD's jobs and mappings have {len(plan.problems)} problem(s); make tree-check lists them.")
    print(f"Pending jobs: {len(plan.pending)} of {len(plan.definitions.jobs)}"
          + (f"; {len(plan.proven)} changed jobs were proven by earlier gates" if plan.proven else ""))
    counts = pending_counts(plan)
    if counts:
        print("By kind: " + ", ".join(f"{count} {kind}" for kind, count in counts.items()))
        try:
            estimate, unmeasured, written, unwritten = pending_estimate(plan, root=root)
        except Exception:  # noqa: BLE001 - an estimate is advice; the pending jobs stand without it
            estimate, unmeasured, written, unwritten = None, [], None, []
        if estimate is not None:
            from test_job_gate import describe_seconds

            print(f"Estimated time, if the Test Worker Pool has room: about {describe_seconds(estimate)}")
        elif unmeasured:
            print(f"Estimated time: unknown until {len(unmeasured)} job(s) that never ran have been measured")
        if written is not None:
            print(f"Estimated disk writes: about {describe_bytes(written)}")
        elif unwritten:
            print(f"Estimated disk writes: unknown until {len(unwritten)} job(s) have had their writes measured")
    for position, item in enumerate(plan.pending, 1):
        print(f"  {position}. {item.job.id} [{item.job.kind}]")
        condition = item.host_condition
        if condition:
            if condition.startswith('guest unavailable: '):
                print('       Guest planning: ' + condition.removeprefix('guest unavailable: ')
                      + '; make check prepares the recipe prerequisites before retrying planning')
            else:
                print('       SeedDesk host unusable: ' + condition + '; other jobs can run')
        for reason in item.reasons[:MAX_REPORTED_REASONS]:
            print(f"       {reason.describe()}")
        if len(item.reasons) > MAX_REPORTED_REASONS:
            print(f"       ... and {len(item.reasons) - MAX_REPORTED_REASONS} more")
    return 0


def _job_export_paths(identifier: str) -> tuple[str, ...]:
    """Workspace artifact paths exported back into the checkout for build jobs."""
    if identifier in ("build-runtime-fault", "build-runtime-fault-mutator"):
        return ("target/release", ".artifacts/fault-target/release")
    if (identifier in ("build-runtime", "build-xserver", "build-sdscheduler")
            or identifier.startswith(("build-runtime-", "build-app-"))):
        return ("target/release",)
    return ()


def sources_are_clean(root: Path) -> bool:
    """Whether the checkout and every asset repository the host names hold no
    uncommitted change: only then does SDScheduler let a build keep its
    outputs for other checkouts, and record a proof of `make job`."""

    import app_location
    from test_job_gate import checkout_is_clean
    from test_job_model import repository_is_clean

    if not checkout_is_clean(root):
        return False
    try:
        return all(repository_is_clean(repository.checkout) for repository in app_location.host_repositories())
    except (app_location.HostInputError, ModelError):
        return False


def build_job_refusal(root: Path, identifier: str) -> str | None:
    """Why `make job ID=<identifier>` is no build job of this checkout's
    definitions, or None. Reads only the definitions file, so a caller that
    routes build jobs alone can ask before anything is queued."""

    try:
        document = json.loads((root / DEFINITIONS_FILE).read_text(encoding="utf-8"))
        kinds = {job["id"]: job["kind"] for job in document["jobs"]}
    except (OSError, ValueError, KeyError, TypeError) as error:
        return f"the job definitions cannot be read: {error}"
    if identifier not in kinds:
        return f"no job {identifier!r} is defined in {DEFINITIONS_FILE}"
    if kinds[identifier] != "build":
        return f"{identifier} is a {kinds[identifier]} job, not a build job"
    return None


def job(root: Path, identifier: str, *, repeat: int = 1, only: tuple[str, ...] = (), local_only: bool = False) -> int:
    """Runs one job and prerequisites for make job as its own pool request. local_only runs on this
    machine so its outputs land in the local store for callers like scripts/footage.py that must
    restore here.
    """

    import sdscheduler_client as sds
    from checked_test_reuse import RESTORE_MISSED_STATUS
    from test_job_runner import RunnerError, run_for_diagnosis, validate_repetitions

    snapshot = read_snapshot(with_repositories(root, WorkingTree(root), side="working"))
    definition_problems = [problem for problem in snapshot.problems if is_definitions(problem.path)]
    if definition_problems:
        for problem in definition_problems[:MAX_REPORTED_PROBLEMS]:
            print(f"  - {problem}", file=sys.stderr)
        return 2
    if identifier not in snapshot.definitions.by_id:
        print(f"make job: no job {identifier!r} is defined in {DEFINITIONS_FILE}", file=sys.stderr)
        return 2
    kind = snapshot.definitions.by_id[identifier].kind
    try:
        validate_repetitions(repeat)
    except RunnerError as error:
        print(f"make job: {error}", file=sys.stderr)
        return error.status
    if only and kind != "tests":
        print(f"make job: ONLY narrows a tests job to some of its tests; {identifier} is a {kind} job",
              file=sys.stderr)
        return 2
    # A Desktop test build refuses a test the lists do not register, and a
    # registration it did not compile, only after compiling: the sources say
    # the same before this queues anything (scripts/desktop_test_sources.py).
    if any(DESKTOP_REGISTRATION in snapshot.definitions.by_id[job].command
           for job in (identifier, *snapshot.definitions.dependency_closure(identifier))):
        found = desktop_registration_problems(snapshot.tree)
        if found:
            print(f"make job: {identifier} builds Desktop tests whose registration does not match their sources; "
                  "nothing was queued:", file=sys.stderr)
            for problem in found:
                print(f"  - {problem}", file=sys.stderr)
            return 2

    if sds.inside_scheduler_job():
        try:
            results = run_for_diagnosis(
                root, snapshot.definitions, identifier,
                echo=lambda text: print(text, end="", flush=True),
                announce=lambda text: print(text, flush=True),
                requester=None,
                repeat=repeat,
                only=only,
            )
        except RunnerError as error:
            print(f"make job: {error}", file=sys.stderr)
            return error.status
        host_conditions = [result for result in results if result.exit_status == 78]
        if host_conditions:
            for result in host_conditions:
                print(f"SeedDesk host unusable: {result.job}: {result.message}", file=sys.stderr)
            return 78
        # A build admitted only to restore (SEEDDESK_CHECKED_TEST_ADMISSION,
        # which a footage recording sets) found nothing to restore: its caller
        # learns that, rather than an ordinary failure, and may compile.
        if any(result.exit_status == RESTORE_MISSED_STATUS for result in results if not result.passed):
            return RESTORE_MISSED_STATUS
        runs = [result for result in results if result.job == identifier]
        scope = f" (only {', '.join(only)})" if only else ""
        if len(runs) == repeat and all(result.passed for result in results):
            times = f" {repeat} times out of {repeat}" if repeat > 1 else ""
            print(f"{identifier}{scope} passed{times}. This was a diagnosis: it wrote no proof and accepts nothing.")
            return 0
        if runs and not runs[-1].passed and repeat > 1:
            print(f"{identifier}{scope} failed in run {len(runs)} of {repeat}, after {len(runs) - 1} passing "
                  "runs; its log is named above.")
        return 1

    clean = sources_are_clean(root)
    record_proofs = clean and not only and repeat == 1
    seed_raw = os.environ.get("SEEDDESK_LOCK_CONTENTION_SEED", "").strip()
    contention_seed: int | None = None
    if seed_raw:
        try:
            contention_seed = int(seed_raw)
            if contention_seed < 0:
                raise ValueError("negative")
        except ValueError:
            print(f"make job: invalid SEEDDESK_LOCK_CONTENTION_SEED {seed_raw!r}", file=sys.stderr)
            return 2
    export_paths = _job_export_paths(identifier)
    try:
        reply = sds.submit(
            root,
            jobs=[identifier],
            dirty=not clean,
            ignore_proofs=True,
            record_proofs=record_proofs,
            keep_going=False,
            only=only,
            repeat=repeat,
            contention_seed=contention_seed,
            assets=sds.asset_entries(root, include_base=False),
            replaceable=False,
            export_paths=export_paths,
            export_dir=root if export_paths else None,
            local_only=local_only,
            root=root,
        )
        req_id = int(reply["id"])
        outcome = sds.follow_wait(
            req_id,
            on_line=lambda text: print(text, flush=True),
            root=root,
        )
    except sds.SchedulerError as error:
        print(f"make job: {error}", file=sys.stderr)
        return 2

    if outcome.signal_number is not None:
        return 128 + outcome.signal_number
    if outcome.state == "cancelled":
        return 130

    scope = f" (only {', '.join(only)})" if only else ""
    if outcome.state == "passed":
        times = f" {repeat} times out of {repeat}" if repeat > 1 else ""
        proof_note = (
            "Its proof was recorded; it accepts nothing on its own."
            if record_proofs else
            "This was a diagnosis: it wrote no proof and accepts nothing."
        )
        print(f"{identifier}{scope} passed{times}. {proof_note}")
        return 0

    try:
        req_status = sds.status(req_id, root=root, auto_start=False)
        for entry in req_status.get("jobs", ()):
            if entry.get("state") == "failed":
                jid = str(entry.get("id") or identifier)
                result = sds.read_failed_log_text(root, jid, req_id=req_id, entry=entry)
                log_path, text = result
                kept = getattr(result, "kept", None)
                if log_path is not None:
                    print(sds.format_kept_log_line(jid, log_path, kept), flush=True)
                if text:
                    for line in text.splitlines()[-120:]:
                        print(f"    {line}", flush=True)
        sds.fetch_failed_vm_artifacts(
            req_id, req_status, root / ".artifacts" / "vm-failures", bounded=True, root=root
        )
    except sds.SchedulerError:
        pass
    if any(code == 78 for code in outcome.failed_exits.values()):
        return 78
    return 1


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("--root", type=Path, default=Path.cwd())
    commands = parser.add_subparsers(dest="command", required=True)
    check_parser = commands.add_parser("check")
    check_parser.add_argument("--all", action="store_true", dest="every",
                              help=f"list every problem, not only the first {MAX_REPORTED_PROBLEMS}")
    check_parser.add_argument("--under", action="append", default=[], metavar="PATH",
                              help="list only the problems that lie at or below this repository path; "
                                   "repeat it for several areas")
    check_parser.add_argument("--kept", type=Path, metavar="STORE",
                              help="the shared proof store a gate names: take a pass kept there for exactly this "
                                   "tree, and keep this check's pass (scripts/tree_check_memo.py)")
    check_parser.add_argument("--kept-by", default="a gate", metavar="WORDS",
                              help="who keeps the pass, recorded beside it as information")
    check_parser.add_argument("--take-only", action="store_true",
                              help="with --kept: take a pass kept there, keep none (the Flake Gate, whose program "
                                   "reads what no key holds before its check)")
    pending_parser = commands.add_parser("pending")
    pending_parser.add_argument("--format", choices=("human", "json"), default="human")
    pending_parser.add_argument("--extend-stdin", action="store_true",
                                help="with --format json: print the JSON object read on standard input "
                                     "with the pending jobs added as its test_jobs member")
    job_parser = commands.add_parser("job")
    job_parser.add_argument("id")
    job_parser.add_argument("--repeat", type=int, default=1,
                            help="run the job itself this many times, each admitted by the pool, "
                                 "until one fails")
    job_parser.add_argument("--only", action="append", default=[], metavar="NAME",
                            help="narrow a tests job to the tests at or below NAME; repeat it for several")
    job_parser.add_argument("--local-only", action="store_true",
                            help="run on this machine, never on a gate runner server")
    build_job_parser = commands.add_parser(
        "build-job", help="exit 0 when ID is a build job of this checkout's definitions, else 2 with the reason")
    build_job_parser.add_argument("id")
    arguments = parser.parse_args(argv)
    root = arguments.root.resolve()
    if arguments.command == "pending" and arguments.extend_stdin and arguments.format != "json":
        parser.error("--extend-stdin extends a JSON object; use it with --format json")
    try:
        if arguments.command == "check":
            if arguments.kept is not None and not arguments.kept.is_absolute():
                parser.error("--kept names the proof store by an absolute path")
            if arguments.take_only and arguments.kept is None:
                parser.error("--take-only takes from the store --kept names")
            kept = (None if arguments.kept is None
                    else tree_check_memo.KeptPasses(arguments.kept, by=arguments.kept_by, takes=arguments.take_only))
            status = check(root, every=arguments.every, under=tuple(arguments.under), kept=kept)
        elif arguments.command == "pending":
            status = pending(root, arguments.format, extend_stdin=arguments.extend_stdin)
        elif arguments.command == "build-job":
            refusal = build_job_refusal(root, arguments.id)
            if refusal is not None:
                print(f"make job: {refusal}", file=sys.stderr)
            status = 0 if refusal is None else 2
        else:
            status = job(root, arguments.id, repeat=arguments.repeat, only=tuple(arguments.only),
                         local_only=arguments.local_only)
        # Small reports can remain buffered until interpreter shutdown. Flush
        # inside this boundary so a closed reader still gets the quiet 141.
        sys.stdout.flush()
        return status
    except ModelError as error:
        print(f"Test Jobs: {error}", file=sys.stderr)
        return 2
    except BrokenPipeError:
        # The reader, say `head`, stopped reading: end quietly, with the
        # status the shell reports for any writer whose reader went away.
        # Shutdown will flush again; send that buffered data to a harmless sink.
        descriptor = os.open(os.devnull, os.O_WRONLY)
        try:
            os.dup2(descriptor, sys.stdout.fileno())
        finally:
            os.close(descriptor)
        return 141


if __name__ == "__main__":
    raise SystemExit(command_main(main))
