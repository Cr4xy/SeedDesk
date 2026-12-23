"""Fixture gates run shell-command jobs through real scripts/test_job_runner.py run-one with a
fast-clock stand-in host (load-independent pacing). Jobs append their name to a file so tests
distinguish executed jobs from proof hits.
"""

from __future__ import annotations

from contextlib import ExitStack, contextmanager, nullcontext, redirect_stderr, redirect_stdout
import io
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import signal
import shlex
import subprocess
import sys
import tempfile
import textwrap
import threading
import time
from types import SimpleNamespace
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
SCRIPTS = ROOT / "scripts"
if os.fspath(SCRIPTS) not in sys.path:
    sys.path.insert(0, os.fspath(SCRIPTS))
if os.fspath(ROOT / "tests" / "vm") not in sys.path:
    sys.path.insert(0, os.fspath(ROOT / "tests" / "vm"))
import app_catalog  # noqa: E402
import app_location  # noqa: E402
import asset_repository_pins  # noqa: E402
import component_store  # noqa: E402
import gate_history  # noqa: E402
import runtime_components  # noqa: E402
import rust_toolchain  # noqa: E402
import sdscheduler_client as sds  # noqa: E402
from process_scope import cancellation_scope, descendant_scope, pin_process, subreaper  # noqa: E402
import test_job_gate  # noqa: E402
from test_failure_diagnostics import FailureLog, SUMMARY_BYTES  # noqa: E402
import test_job_model  # noqa: E402
from gate_plan import STORE_ENVIRONMENT  # noqa: E402
import test_job_runner  # noqa: E402
from pool_host_stand_in import (  # noqa: E402
    PROVEN_JOBS,
    REQUESTER_REACHED,
    OfflineSDScheduler,
    StandInSDScheduler,
    fixture_host_requirements,
    fixture_run,
    held_jobs,
    note_proven_job,
    requester_tripwire,
    sdscheduler_program,
)
import atomic_file
import directory_watch
from gate_script_fixture import copy_gate_scripts
from repo_test_support import (  # noqa: E402
    FixtureRepo,
    PlaceholderHost,
    clean_environ,
    commit_all,
    enter_clean_environ,
    git as _git,
    init_bare_repo,
    init_git_repo,
    job_def,
    patch_attrs,
    read_json,
    temp_dir,
    write_asset_repo,
    write_file,
    write_files,
    write_host_repositories,
    write_job_definitions,
    write_json,
    write_script,
)

# The client's own submit, which resolves standing; each GateTestCase replaces it with the stand-in's.
REAL_SUBMIT = sds.submit
# Variables of an enclosing gate or job that no fixture gate may inherit.
OUTER = (
    "SEEDDESK_MUTATOR_BRANCH",
    STORE_ENVIRONMENT, component_store.STORE_ENVIRONMENT, "SEEDDESK_GATE_PROGRESS_DIRECTORY", "SEEDDESK_GATE_PROGRESS_PARENT",
    "SEEDDESK_GATE_BASE_OID", "SEEDDESK_MUTATOR_WORKTREE", "SEEDDESK_MUTATOR_BASE_OID",
    "SEEDDESK_MUTATOR_BASE_BRANCH", gate_history.ENVIRONMENT_ENV, gate_history.FILE_ENV,
    test_job_gate.WORKSPACE_ENVIRONMENT,
    "SEEDDESK_VALIDATION_GATE_LOCK", "SEEDDESK_GATE_SHARED_STATE", "SEEDDESK_TEST_WORKER_CPUS",
    "SEEDDESK_TEST_WORKER_LEASE", "SEEDDESK_TEST_WORKER_SINCE", "SEEDDESK_JOB_ID",
    "SDSCHEDULER_SOCKET", "SDSCHEDULER_STATE_DIR", "SEEDDESK_SDSCHEDULER_PLACED",
    "SEEDDESK_GATE_LANDING",
    test_job_gate.CANONICAL_COLLISION_ENVIRONMENT, test_job_gate.CANONICAL_REFRESH_ENVIRONMENT,
    "SEEDDESK_BACKGROUND_WORK_SOCKET", "SEEDDESK_TEST_WORKER_CGROUP",
    # The asset repositories of the enclosing gate and the key SDScheduler handed the enclosing job: a fixture
    # checkout names its own repositories, if any, and its gate's jobs get keys of their own.
    app_location.HOST_REPOSITORIES_ENVIRONMENT, "SEEDDESK_JOB_KEY", "SEEDDESK_JOB_ENVIRONMENT",
)

FastHost = PlaceholderHost


def git(root: Path, *arguments: str) -> str:
    return _git(root, *arguments)


def job(identifier: str, command: str, *, kind: str = "check", **fields) -> dict:
    return job_def(identifier, command, kind=kind, **fields)


class Checkout:

    def __init__(self, directory: Path, jobs: list[dict], names: dict[str, list[str]]):
        self.root = directory / "checkout"
        init_git_repo(self.root, user_name="Job Gate")
        self.write_definitions(jobs)
        # SDScheduler keys no job of a tree without host requirements.
        mapping = {".gitignore": {"jobs": []}, **{name: {"jobs": jobs_named} for name, jobs_named in names.items()}}
        write_files(self.root, {
            ".gitignore": "/.artifacts/\n/target/\n",
            "config/host-requirements.json": fixture_host_requirements(),
            "config/tjm.json": {"host-requirements.json": {"jobs": []}},
            **{name: f"{name}\n" for name in names},
            "tjm.json": mapping,
        })
        self.base = self.commit("base")

    @property
    def head(self) -> str:
        return git(self.root, "rev-parse", "HEAD")

    def write_definitions(self, jobs: list[dict]) -> None:
        write_job_definitions(self.root, jobs)

    def commit(self, message: str) -> str:
        return commit_all(self.root, message)

    def change(self, *names: str) -> str:
        for name in names:
            target = self.root / name
            atomic_file.write_text(target, target.read_text() + "changed\n")
        return self.commit("change " + " ".join(names))


class GateTestCase(unittest.TestCase):
    def setUp(self) -> None:
        self.directory = temp_dir(self)
        stack = ExitStack()
        self.addCleanup(stack.close)
        stack.enter_context(subreaper())
        stack.enter_context(descendant_scope())
        self.marks = self.directory / "marks"
        self.marks.mkdir()
        self.store_directory = self.directory / "store"
        self.history = self.directory / "gate-failures.jsonl"
        environment = clean_environ(drop_names=OUTER, extra={
            "MARKS": os.fspath(self.marks),
            "SDSCHEDULER_STATE_DIR": os.fspath(self.directory / "sdscheduler-state"),
        })
        stack.enter_context(mock.patch.dict(os.environ, environment, clear=True))
        # Fixture checkouts have no guest recipes. Tests of preparation supply
        # their own recipe outcome without fetching real VM inputs.
        self.preparation = stack.enter_context(mock.patch.object(
            test_job_gate, "prepare_guest_planning_inputs", return_value=False))
        self.scheduler = StandInSDScheduler()
        stack.enter_context(self.scheduler.install())
        self.addCleanup(self.scheduler.shutdown)
        # Every gate of a test reports to this test's stand-in, never to a reporter an earlier test opened.
        stack.enter_context(mock.patch.object(test_job_gate, "_ATTEMPT_REPORTER", None))
        stack.enter_context(mock.patch.object(test_job_gate, "_GATE_REQUEST", None))

    def checkout(self, jobs: list[dict], names: dict[str, list[str]], *, change: tuple[str, ...] = ()) -> Checkout:
        checkout = Checkout(self.directory, jobs, names)
        if change:
            checkout.change(*change)
        return checkout

    def expect_gate(self, checkout: Checkout, expected: int = 0, **kwargs) -> list[str]:
        status, lines = self.gate(checkout, **kwargs)
        self.assertEqual(status, expected, lines)
        return lines

    def gate_ok(self, checkout: Checkout, **kwargs) -> list[str]:
        return self.expect_gate(checkout, 0, **kwargs)

    def make_trace(self, name: str = "trace") -> Path:
        trace = self.directory / name
        write_file(trace / "events.jsonl", "")
        return trace

    @staticmethod
    def read_trace(trace: Path) -> list[dict]:
        return [json.loads(line) for line in (trace / "events.jsonl").read_text().splitlines()]

    def clear_ran(self) -> None:
        (self.marks / "ran").unlink(missing_ok=True)

    def gate(self, checkout: Checkout, *, store: bool = True, base: str | None = None,
             hand_over: str | None = None, full_repository: bool = False,
             environment: str | None = None, repository_apps: tuple[str, ...] = (),
             keep_going: bool = False, records_directory: Path | None = None, vm_keep_going: bool = False,
             defer_runtime: bool = False, hand_over_result: Path | None = None,
             record_proofs: bool = False, mutator_branch: str | None = None,
             app_builds: bool = False) -> tuple[int, list[str]]:
        lines: list[str] = []
        # A Merge Manager validation names its exact base; a Mutator chat
        # names its worktree, recorded base and base branch, and is compared
        # with that branch as it stands.
        variables = ({"SEEDDESK_GATE_BASE_OID": base or checkout.base} if mutator_branch is None else
                     {"SEEDDESK_MUTATOR_WORKTREE": os.fspath(checkout.root),
                      "SEEDDESK_MUTATOR_BASE_OID": base or checkout.base,
                      "SEEDDESK_MUTATOR_BASE_BRANCH": mutator_branch})
        if store:
            variables[STORE_ENVIRONMENT] = os.fspath(self.store_directory)
        if environment is not None:
            variables[gate_history.ENVIRONMENT_ENV] = environment
            variables[gate_history.FILE_ENV] = os.fspath(self.history)
        # The order the gate started its jobs, as it tells its observer. The
        # order jobs append to a file is only that while starts are paced.
        self.started: list[str] = []
        observe = test_job_gate.observe
        def watch(event: str, **fields: object) -> None:
            if event == "job_started":
                self.started.append(str(fields["job"]))
            observe(event, **fields)
        def say(line: str) -> None:
            lines.append(line)
            # A fixture job can wait for the gate to have reported a failure, or a job it could not judge.
            if line.startswith(("FAILED: ", "NOT JUDGED: ")):
                self.marks.mkdir(parents=True, exist_ok=True)
                (self.marks / "failure-reported").touch()

        with mock.patch.dict(os.environ, variables), cancellation_scope(), \
                mock.patch.object(test_job_gate, "observe", side_effect=watch):
            status = test_job_gate.run(checkout.root, hand_over=hand_over, full_repository=full_repository,
                                       say=say, host=FastHost(), repository_apps=repository_apps,
                                       keep_going=keep_going, records_directory=records_directory, vm_keep_going=vm_keep_going,
                                       defer_runtime=defer_runtime, hand_over_result=hand_over_result,
                                       record_proofs=record_proofs, app_builds=app_builds)
        return status, lines

    def ran(self) -> list[str]:
        path = self.marks / "ran"
        return path.read_text().split() if path.exists() else []

    def proofs(self) -> list[str]:

        return held_jobs(self.store_directory)

    def prove(self, checkout: "Checkout", identifier: str, commit: str) -> str:
        planned = self.scheduler.plan(checkout.root, ignore_proofs=True, key_jobs=[identifier])
        key = planned["named_keys"][identifier]
        del commit
        OfflineSDScheduler(self.store_directory).run("proofs", "record-job", document={"key": key})
        note_proven_job(self.store_directory, key, identifier)
        return key


def record(name: str) -> str:
    return f'echo {name} >> "$MARKS/ran"'  # atomic-write: exempt appended by every run; ran() reads it after the gate returned


def _build_job(identifier: str, command: str | None = None, **fields) -> dict:
    return job(identifier, record(identifier) if command is None else command, kind="build", skip_hashing=True, **fields)


# A stand-in for the X server's build: one unstamped runtime component output,
# published whole where the runtime expects it.
X_SERVER_BUILD = ('mkdir -p target/release && printf "#!/bin/sh\\nexit 0\\n" > target/release/.x && '  # atomic-write: exempt staged sibling; mv publishes it whole
                  "chmod 755 target/release/.x && mv target/release/.x target/release/Xwayland")


class CapabilityGateTests(GateTestCase):
    """What the gate does with the host facts SDScheduler plans with: the capability context each key covers and
    the conditions under which this host cannot judge a job. SDScheduler's keying of them is its own tests'."""

    def test_a_recorded_vm_skip_is_reported_by_the_run_that_made_it(self):
        declaration = {"runner": "vm", "mode": "desktop", "case": "printing", "check": "page-sequence",
                       "capability": "pdf-copies", "reason": "needs hardware copies"}
        absent = {"pdf-copies": {"available": False, "reason": "filter expands copies"}}
        document = {"schema": 1, "capabilities": {"pdf-copies": "hardware copies"}, "skips": [declaration]}
        script = f"""import sys
sys.path[:0] = [{str(SCRIPTS)!r}, {str(ROOT / 'tests/vm')!r}]
import job_trace, test_capabilities as caps
from vm_acceptance.scenario_graph import VmCase, VmCheck
caps.initialize_reports()
def assertion():
 raise RuntimeError('this real check is unsupported by the fixture filter')
case = VmCase('printing', lambda guest: None, checks=(VmCheck('page-sequence', assertion),))
node = job_trace.start('printing', kind='vm', check='vm:desktop/printing')
with caps.vm_check_scope('desktop', case, {absent!r}, policy=caps.parse({json.dumps(document)!r})):
 assert caps.vm_check('page-sequence') is False
job_trace.finish(node, True, 'passed')
"""
        checkout = self.checkout([job("vm-print", sys.executable + " -c " + shlex.quote(script), kind="vm")],
                                 {"a.txt": ["vm-print"]}, change=("a.txt",))
        context = {"declaration": [declaration], "guest_absent": {"pdf-copies": "filter expands copies"},
                   "job_declarations": {"vm-print": [declaration]}}
        self.scheduler.with_host_facts(capabilities={"vm-print": context})
        lines = self.gate_ok(checkout)
        self.assertEqual(self.started, ["vm-print"])
        reported = [line for line in lines if line.startswith("Skipped vm:desktop/printing:check:page-sequence:")]
        self.assertEqual(len(reported), 1, lines)
        self.assertIn("filter expands copies", reported[0])
        self.assertEqual(self.proofs(), ["vm-print"])

    def test_cold_vm_gate_prepares_once_then_plans_again(self):
        program = (f"import sys; sys.path.insert(0, {str(SCRIPTS)!r}); import job_trace; "
                   "node=job_trace.start('case', kind='vm', check='vm:vkms:fixture'); "
                   "job_trace.finish(node, True, 'passed')")
        checkout = self.checkout([job("vm", "python3 -B -c " + shlex.quote(program), kind="vm")],
                                 {"a.txt": ["vm"]}, change=("a.txt",))
        self.scheduler.with_host_facts(conditions={"vm": "guest unavailable: VM job keys are unknown until preparation"})
        with mock.patch.object(test_job_gate, "plan_gate", wraps=test_job_gate.plan_gate) as plan:
            def prepare(root, say):
                self.assertEqual(root, checkout.root)
                self.scheduler.adjust_plan = None
                return True
            self.preparation.side_effect = prepare
            self.gate_ok(checkout)
        self.preparation.assert_called_once()
        self.assertEqual(plan.call_count, 2)
        self.assertEqual(self.started, ["vm"])
        self.assertEqual(self.proofs(), ["vm"])

    def test_no_pending_vm_job_needs_no_planning_preparation(self):
        checkout = self.checkout([job("vm", "exit 92", kind="vm"), job("other", record("other"))],
                                 {"vm.txt": ["vm"], "other.txt": ["other"]}, change=("other.txt",))
        self.scheduler.with_host_facts(conditions={"vm": "guest unavailable: cold fixture cache"})
        self.gate_ok(checkout)
        self.preparation.assert_not_called()
        self.assertEqual(self.ran(), ["other"])

    def test_failed_planning_preparation_runs_no_jobs(self):
        checkout = self.checkout([job("vm", "exit 92", kind="vm")], {"a.txt": ["vm"]}, change=("a.txt",))
        self.scheduler.with_host_facts(conditions={"vm": "guest unavailable: cold fixture cache"})
        self.preparation.side_effect = test_job_gate.GateError(
            "core database https://archive.fixture/core.db disagrees with its SHA-256 pin")
        with mock.patch.object(test_job_gate, "plan_gate", wraps=test_job_gate.plan_gate) as plan:
            lines = self.expect_gate(checkout, test_job_gate.ERROR_STATUS)
        self.preparation.assert_called_once()
        self.assertEqual(plan.call_count, 1)
        self.assertEqual(self.started, [])
        self.assertEqual(self.proofs(), [])
        self.assertTrue(any("https://archive.fixture/core.db" in line for line in lines), lines)
        self.assertFalse(any(line.startswith("SeedDesk host unusable:") for line in lines), lines)

    def test_a_recorded_skip_must_be_absent_in_the_key_before_a_pass_counts(self):
        declaration = {"runner": "python", "module": "fixture", "capability": "fixture-device", "reason": "needs a device"}
        script = (f"import sys; sys.path.insert(0, {str(SCRIPTS)!r}); import job_trace; "
                  "k=job_trace.start('fixture',kind='tests',check='harness:fixture.Case.test_passed'); "
                  "job_trace.finish(k,True,'passed'); import test_capabilities as caps; "
                  "caps.initialize_reports(); caps.report('harness:fixture.Case.test_skipped', "
                  + repr({"capability": "fixture-device", "reason": "absent", "requires": "needs a device"}) + ")")
        checkout = self.checkout([job("tests-a", sys.executable + " -c " + shlex.quote(script), kind="tests")],
                                 {"a.txt": ["tests-a"]}, change=("a.txt",))
        context = {"declaration": [declaration], "host_absent": {}, "job_declarations": {"tests-a": [declaration]}}
        self.scheduler.with_host_facts(capabilities={"tests-a": context})
        lines = self.expect_gate(checkout, 1, store=False)
        self.assertTrue(any("key does not list it as absent" in line for line in lines), lines)
        self.scheduler.with_host_facts(capabilities={"tests-a": {**context, "host_absent": {"fixture-device": "absent"}}})
        self.gate_ok(checkout, store=False)

    def test_broken_capabilities_and_unavailable_guests_refuse_only_their_jobs(self):
        checkout = self.checkout([job("tests-broken", "exit 91", kind="tests"),
                                  job("vm-unavailable", "exit 92", kind="vm"),
                                  job("other", record("other")),
                                  job("dependent", "exit 93", depends_on=["tests-broken"])],
                                 {"a.txt": ["tests-broken", "vm-unavailable", "other", "dependent"]}, change=("a.txt",))
        self.preparation.return_value = False
        self.scheduler.with_host_facts(conditions={
            "tests-broken": "capability fixture-device is broken: installed driver mismatch",
            "vm-unavailable": "guest unavailable: fixture metadata unavailable"})
        for full in (False, True):
            lines = self.expect_gate(checkout, 78, full_repository=full, keep_going=full,
                                     records_directory=self.directory / "records" if full else None)
            verdicts = [line for line in lines if line.startswith("SeedDesk host unusable:")]
            self.assertEqual(len(verdicts), 1, lines)
            self.assertIn("installed driver mismatch", verdicts[0])
            self.assertIn("fixture metadata unavailable", verdicts[0])
            self.assertNotIn("dependent", self.started)
        self.assertEqual(self.ran(), ["other", "other"])
        self.assertEqual(self.proofs(), ["other"])

    def test_a_local_host_condition_never_masks_an_independent_candidate_failure(self):
        checkout = self.checkout([job("tests-broken", "exit 91", kind="tests"), job("candidate", "exit 1")],
                                 {"a.txt": ["tests-broken", "candidate"]}, change=("a.txt",))
        self.scheduler.with_host_facts(conditions={"tests-broken": "capability fixture-device is broken: driver mismatch"})
        for full in (False, True):
            lines = self.expect_gate(checkout, 1, full_repository=full, keep_going=full,
                                     records_directory=self.directory / "mixed-records" if full else None)
            self.assertFalse(any(line.startswith('SeedDesk host unusable:') for line in lines), lines)
            self.assertTrue(any(line.startswith('FAILED: candidate') for line in lines), lines)
            self.assertIn('candidate', self.started)
        self.assertEqual(self.proofs(), [])


class SourceChangeTests(GateTestCase):
    def changed_during_gate(self, change: str, *, changed_checkout: Path | None = None,
                            repository: str | None = None, keep_going: bool = False) -> Checkout:
        # Synchronize the mid-gate edit with check-before: the stand-in scheduler starts check-edit
        # as soon as check-before exits, before the gate verifies check-before's sources; without
        # this FIFO barrier, host load can let the edit land first and invalidate check-before too.
        before_proved = self.marks / "before-proved.fifo"
        before_proved.unlink(missing_ok=True)
        os.mkfifo(before_proved)
        command = (f'if [ ! -e "$MARKS/edited" ]; then '
                   f'read -r _ < "$MARKS/before-proved.fifo"; '
                   f'{change}; touch "$MARKS/edited"; fi; '
                   + record("check-edit"))
        checkout = self.checkout(
            [job("check-before", record("check-before")),
             job("check-edit", command, depends_on=["check-before"])],
            {"a.txt": ["check-before"], "b.txt": ["check-edit"]})
        # The gate links the host's asset repositories here, as in a real
        # checkout. These generated links are ignored source inputs.
        atomic_file.write_text(checkout.root / ".gitignore", "/.artifacts/\n/target/\n/app-repositories/\n")
        checkout.change("a.txt", "b.txt")
        changed = changed_checkout or checkout.root
        planned = git(changed, "rev-parse", "HEAD")
        fifo_fd = os.open(before_proved, os.O_RDWR | os.O_CLOEXEC)
        signaled = threading.Event()

        def release_edit() -> None:
            if not signaled.is_set():
                signaled.set()
                os.write(fifo_fd, b"proved\n")

        real_observe = test_job_gate.observe

        def watch_before(event: str, **fields: object) -> None:
            # SDScheduler recorded check-before's proof before the gate saw it finish and checked its sources.
            real_observe(event, **fields)
            if event == "job_finished" and fields.get("job") == "check-before":
                release_edit()

        try:
            with mock.patch.object(test_job_gate, "observe", side_effect=watch_before):
                status, lines = self.gate(checkout, keep_going=keep_going)
        finally:
            release_edit()
            os.close(fifo_fd)
            before_proved.unlink(missing_ok=True)
        self.assertEqual(status, 1, lines)
        self.assertEqual(self.proofs(), ["check-before"], lines)
        self.assertTrue(any("check-edit passed, but its sources cannot be confirmed" in line for line in lines),
                        lines)
        found = git(changed, "rev-parse", "HEAD")
        subject = "it" if repository is None else f"asset repository {repository}"
        detail = (f"{subject} moved from {planned[:12]} to {found[:12]}" if found != planned
                  else f"{subject} changed beside its commit {planned[:12]}")
        self.assertTrue(any(f"checkout {changed} changed while the gate ran: {detail}" in line
                            for line in lines), lines)
        self.assertTrue(any("restore the clean committed revision, then run make check again" in line
                            for line in lines), lines)
        return checkout

    def test_a_pass_after_an_edit_keeps_no_proof_and_restoring_the_commit_runs_it_again(self) -> None:
        checkout = self.changed_during_gate("printf 'edited\\n' > b.txt")  # atomic-write: exempt deliberate mid-gate fixture edit
        git(checkout.root, "restore", "--source=HEAD", "--", "b.txt")
        self.gate_ok(checkout)
        self.assertEqual(self.ran(), ["check-before", "check-edit", "check-edit"])
        self.assertEqual(self.proofs(), ["check-before", "check-edit"])

    def test_a_pass_after_head_moved_keeps_no_proof_even_with_a_clean_tree(self) -> None:
        checkout = self.changed_during_gate("git commit -q --allow-empty -m moved")
        self.assertEqual(git(checkout.root, "status", "--porcelain"), "")

    def test_changed_sources_are_refused_even_with_keep_going(self) -> None:
        self.changed_during_gate("printf 'edited\\n' > b.txt", keep_going=True)  # atomic-write: exempt deliberate mid-gate fixture edit

    def test_a_new_untracked_source_keeps_no_proof(self) -> None:
        self.changed_during_gate("printf 'new source\\n' > new.txt")  # atomic-write: exempt deliberate mid-gate fixture edit

    def test_an_edit_while_the_gate_plans_keeps_no_proof(self) -> None:
        checkout = self.checkout([job("check-a", record("check-a"))], {"a.txt": ["check-a"]}, change=("a.txt",))
        planned = test_job_gate.plan_gate

        def plan(*args, **kwargs):
            found = planned(*args, **kwargs)
            atomic_file.write_text(checkout.root / "a.txt", "edited while the gate planned\n")
            return found

        with mock.patch.object(test_job_gate, "plan_gate", side_effect=plan):
            lines = self.expect_gate(checkout, 1)
        self.assertEqual(self.proofs(), [])
        self.assertTrue(any(f"checkout {checkout.root}" in line for line in lines), lines)

    def test_a_pass_after_an_opened_app_worktree_edit_keeps_no_proof(self) -> None:
        repository, base = write_asset_repo(self.directory / "repository", {"tjm.json": "{}"}, user_name="Test")
        workspace = self.directory / "workspace"
        workspace.mkdir()
        worktree = workspace / "fixture"
        repository.git("worktree", "add", "-q", "-b", "chat", os.fspath(worktree))
        host_input = write_host_repositories(self.directory / "repositories.json", [("fixture", worktree, base)])
        change = f"printf '{{ }}' > {shlex.quote(os.fspath(worktree / 'tjm.json'))}"  # atomic-write: exempt deliberate mid-gate fixture edit
        with mock.patch.dict(os.environ, {app_location.HOST_REPOSITORIES_ENVIRONMENT: os.fspath(host_input),
                                         test_job_gate.WORKSPACE_ENVIRONMENT: os.fspath(workspace)}):
            self.changed_during_gate(change, changed_checkout=worktree, repository="fixture")

    def test_the_source_guard_uses_the_fingerprints_generated_file_rules(self) -> None:
        checkout = self.checkout([job("check-a", record("check-a"))], {"a.txt": ["check-a"]})
        generated = checkout.root / "tool/generated.pyc"
        generated.parent.mkdir()
        atomic_file.write_text(generated, "before")
        before = test_job_gate.source_fingerprint(checkout.root)
        atomic_file.write_text(generated, "after")
        self.assertFalse(test_job_gate.checkout_is_clean(checkout.root))
        self.assertEqual(test_job_gate.source_fingerprint(checkout.root), before)
        atomic_file.write_text(checkout.root / "source.txt", "before")
        before = test_job_gate.source_fingerprint(checkout.root)
        atomic_file.write_text(checkout.root / "source.txt", "after")
        self.assertNotEqual(test_job_gate.source_fingerprint(checkout.root), before)


class AssetRepositoryPinTests(unittest.TestCase):
    """`asset_repository_pins`: a snapshot of exactly the commit a configured
    clone stands on, made without writing to that clone, kept per commit and
    read-only, and the host input naming it in the clone's place."""

    def setUp(self) -> None:
        self.directory = temp_dir(self)
        self.root = self.directory / "checkout"
        self.root.mkdir()
        self.clone_repo = FixtureRepo(self.directory / "clone", user_name="Repository")
        self.clone = self.clone_repo.root
        self.clone_repo.write_files({"lamp/data.txt": "base\n", "tool.sh": "#!/bin/sh\n"}, executable=("tool.sh",))
        (self.clone / "linked").symlink_to("lamp/data.txt")
        self.base = self.clone_repo.commit("base")

    def repository(self, base: str | None = None) -> app_location.HostRepository:
        return app_location.HostRepository("fixture", self.clone, base or self.base)

    def read_only_clone(self):
        """The clone as a chat's build is shown it: nothing in it writable."""

        modes = {}
        for current, directories, files in os.walk(self.clone):
            for name in [*directories, *files]:
                path = Path(current) / name
                if not path.is_symlink():
                    modes[path] = path.stat().st_mode
        modes[self.clone] = self.clone.stat().st_mode
        for path, mode in modes.items():
            path.chmod(mode & ~0o222)

        def restore() -> None:
            for path, mode in modes.items():
                path.chmod(mode)
        return restore

    def tree(self, directory: Path) -> dict[str, tuple[int, int]]:
        return {os.fspath(path.relative_to(directory)): (path.lstat().st_size, path.lstat().st_mtime_ns)
                for path in directory.rglob("*")}

    def pin(self, *repositories: app_location.HostRepository, owned=()) -> asset_repository_pins.Pinning:
        restore = self.read_only_clone()
        try:
            return asset_repository_pins.pin(self.root, repositories or (self.repository(),), owned=set(owned))
        finally:
            restore()

    def test_a_clean_clone_is_pinned_without_writing_to_it(self) -> None:
        before = self.tree(self.clone)
        pinning = self.pin()
        self.assertEqual(self.tree(self.clone), before, "the clone is read, never written")
        snapshot = self.root / asset_repository_pins.SNAPSHOT_DIRECTORY / "fixture" / self.base
        self.assertEqual(pinning.pins, (asset_repository_pins.Pin("fixture", self.clone, snapshot, self.base),))
        self.assertEqual(pinning.unpinned, ())
        self.assertEqual(git(snapshot, "rev-parse", "HEAD"), self.base)
        self.assertEqual((snapshot / "lamp/data.txt").read_text(), "base\n")
        self.assertTrue(os.access(snapshot / "tool.sh", os.X_OK))
        self.assertEqual(os.readlink(snapshot / "linked"), "lamp/data.txt")
        for path in (snapshot, snapshot / "lamp", snapshot / "lamp/data.txt"):
            self.assertFalse(path.stat().st_mode & 0o222, f"{path} must be read-only")
        self.assertEqual(git(snapshot, "status", "--porcelain"), "")
        self.assertEqual(app_location.parse_host_input(pinning.host_input.read_bytes()),
                         (app_location.HostRepository("fixture", snapshot, self.base),))
        self.assertEqual(pinning.repositories, (app_location.HostRepository("fixture", snapshot, self.base),))
        self.assertEqual(pinning.lines(), [
            "Pinned for this whole gate, which reads each from a snapshot of that commit rather than its clone, "
            f"so a landing in the clone while it runs changes nothing it gates: asset repository fixture at "
            f"{self.base[:12]}."])
        self.assertTrue(asset_repository_pins.is_snapshot(self.root, snapshot))
        self.assertFalse(asset_repository_pins.is_snapshot(self.root, self.clone))

    def test_a_later_gate_at_the_same_commit_reuses_the_snapshot_unmodified(self) -> None:
        first = self.pin().pins[0].snapshot
        before = self.tree(first)
        self.assertEqual(self.pin().pins[0].snapshot, first)
        self.assertEqual(self.tree(first), before, "an unmodified snapshot is taken as it stands")

    def test_a_modified_snapshot_is_made_again(self) -> None:
        snapshot = self.pin().pins[0].snapshot
        (snapshot / "lamp").chmod(0o755)
        atomic_file.write_text(snapshot / "lamp/data.txt", "edited\n")
        self.assertEqual(self.pin().pins[0].snapshot, snapshot)
        self.assertEqual((snapshot / "lamp/data.txt").read_text(), "base\n")
        self.assertFalse((snapshot / "lamp").stat().st_mode & 0o222)

    def test_a_moved_clone_is_pinned_at_its_new_commit_and_the_old_snapshot_retired(self) -> None:
        old = self.pin().pins[0].snapshot
        self.clone_repo.write("lamp/data.txt", "landed\n")
        landed = self.clone_repo.commit("landed", allow_empty=False)
        pinning = self.pin()
        self.assertEqual(pinning.pins[0].commit, landed)
        self.assertEqual((pinning.pins[0].snapshot / "lamp/data.txt").read_text(), "landed\n")
        self.assertFalse(old.exists(), "the earlier commit's snapshot is retired")
        self.assertEqual(pinning.repositories[0].base, self.base)

    def test_an_owned_worktree_is_read_where_the_host_named_it(self) -> None:
        pinning = self.pin(owned={os.path.realpath(self.clone)})
        self.assertEqual(pinning.pins, ())
        self.assertEqual(pinning.unpinned, ())
        self.assertIsNone(pinning.host_input)
        self.assertEqual(pinning.repositories, (self.repository(),))

    def test_a_clone_with_uncommitted_changes_is_read_live_and_says_why(self) -> None:
        atomic_file.write_text(self.clone / "lamp/data.txt", "uncommitted\n")
        pinning = self.pin()
        self.assertEqual(pinning.pins, ())
        self.assertEqual(pinning.repositories, (self.repository(),))
        self.assertEqual(pinning.lines(), [
            "The asset repository fixture is read from its clone, not pinned: it holds uncommitted changes, so the "
            "jobs it reaches run without proofs."])

    def test_a_commit_holding_a_submodule_is_read_live_and_says_why(self) -> None:
        # An unpopulated submodule: its directory stands empty in the clone.
        (self.clone / "nested").mkdir()
        git(self.clone, "update-index", "--add", "--cacheinfo", f"160000,{self.base},nested")
        git(self.clone, "commit", "-q", "-m", "submodule")
        commit = git(self.clone, "rev-parse", "HEAD")
        pinning = self.pin()
        self.assertEqual(pinning.pins, ())
        self.assertEqual(pinning.unpinned, (("fixture", f"its commit {commit[:12]} holds a submodule, which a "
                                                        "snapshot cannot hold"),))
        self.assertFalse((self.root / asset_repository_pins.SNAPSHOT_DIRECTORY / "fixture").exists())

    def test_a_repository_no_longer_pinned_loses_its_snapshot_and_host_input(self) -> None:
        pinning = self.pin()
        self.pin(owned={os.path.realpath(self.clone)})
        self.assertFalse(pinning.pins[0].snapshot.exists())
        self.assertFalse(pinning.host_input.exists())

    def test_the_gate_pins_only_inside_a_chat_workspace(self) -> None:
        host_input = self.directory / "repositories.json"
        asset_repository_pins.write_host_input(host_input, (self.repository(),))
        said: list[str] = []
        with mock.patch.dict(os.environ, {app_location.HOST_REPOSITORIES_ENVIRONMENT: os.fspath(host_input)}):
            os.environ.pop(test_job_gate.WORKSPACE_ENVIRONMENT, None)
            test_job_gate.pin_asset_repository_clones(self.root, said.append)
            self.assertEqual(os.environ[app_location.HOST_REPOSITORIES_ENVIRONMENT], os.fspath(host_input))
            self.assertEqual(said, [])
            os.environ[test_job_gate.WORKSPACE_ENVIRONMENT] = os.fspath(self.directory / "workspace")
            test_job_gate.pin_asset_repository_clones(self.root, said.append)
            pinned = self.root / asset_repository_pins.SNAPSHOT_DIRECTORY / asset_repository_pins.HOST_INPUT_NAME
            self.assertEqual(os.environ[app_location.HOST_REPOSITORIES_ENVIRONMENT], os.fspath(pinned))
            self.assertTrue(said and said[0].startswith("Pinned for this whole gate"), said)
            snapshot = self.root / asset_repository_pins.SNAPSHOT_DIRECTORY / "fixture" / self.base
            before = self.tree(snapshot)
            test_job_gate.pin_asset_repository_clones(self.root, said.append)
            self.assertEqual(self.tree(snapshot), before)
            self.assertEqual(app_location.host_repositories(),
                             (app_location.HostRepository("fixture", snapshot, self.base),))

    def test_sdscheduler_reads_a_pinned_repository_from_its_clone_at_the_pinned_commit(self) -> None:
        live_repo = FixtureRepo(self.directory / "live", user_name="Repository")
        live_repo.write_files({"lamp/data.txt": "live\n"})
        live_base = live_repo.commit("base")
        atomic_file.write_text(live_repo.root / "lamp/data.txt", "uncommitted\n")
        live = app_location.HostRepository("other", live_repo.root, live_base)
        host_input = self.directory / "repositories.json"
        asset_repository_pins.write_host_input(host_input, (self.repository(), live))
        environment = {app_location.HOST_REPOSITORIES_ENVIRONMENT: os.fspath(host_input),
                       test_job_gate.WORKSPACE_ENVIRONMENT: os.fspath(self.directory / "workspace")}
        with mock.patch.dict(os.environ, environment):
            os.environ.pop(asset_repository_pins.PINNED_CLONES_ENVIRONMENT, None)
            test_job_gate.pin_asset_repository_clones(self.root, lambda _line: None)
            snapshot = self.root / asset_repository_pins.SNAPSHOT_DIRECTORY / "fixture" / self.base
            self.assertTrue(snapshot.is_dir())
            with mock.patch.object(sds, "supports_feature", return_value=True) as asked:
                entries = sds.asset_entries(self.root)
            asked.assert_called_once_with(sds.PINNED_ASSET_COMMITS_FEATURE, root=self.root.resolve())
            self.assertEqual(entries, [
                {"name": "fixture", "checkout": os.fspath(self.clone.resolve()), "base": self.base,
                 "commit": self.base},
                {"name": "other", "checkout": os.fspath(live_repo.root.resolve()), "base": live_base},
            ])
            # Its commit stands for itself: the clone's working tree is not what the gate's jobs read.
            atomic_file.write_text(self.clone / "lamp/data.txt", "uncommitted\n")
            with mock.patch.object(test_job_gate, "checkout_is_clean", side_effect=lambda path: path == self.root):
                self.assertTrue(test_job_gate._all_inputs_clean(self.root, entries[:1]))
                self.assertFalse(test_job_gate._all_inputs_clean(self.root, entries[1:]))
            # An SDScheduler without the feature is sent the snapshot, as before.
            with mock.patch.object(sds, "supports_feature", return_value=False):
                self.assertEqual(sds.asset_entries(self.root, include_base=False), [
                    {"name": "fixture", "checkout": os.fspath(snapshot.resolve()), "base": None},
                    {"name": "other", "checkout": os.fspath(live_repo.root.resolve()), "base": None},
                ])
            # A gate restarted on a merge hands its new interpreter only the
            # snapshots; the record beside them still names the clone.
            os.environ.pop(asset_repository_pins.PINNED_CLONES_ENVIRONMENT, None)
            with mock.patch.object(sds, "supports_feature", return_value=True):
                self.assertEqual(sds.asset_entries(self.root)[0]["checkout"], os.fspath(self.clone.resolve()))
            # A snapshot whose clone nothing records is sent as it is.
            (self.root / asset_repository_pins.SNAPSHOT_DIRECTORY / asset_repository_pins.PINNED_CLONES_RECORD).unlink()
            with mock.patch.object(sds, "supports_feature", return_value=True):
                self.assertEqual(sds.asset_entries(self.root)[0]["checkout"], os.fspath(snapshot.resolve()))

    def test_snapshot_is_self_contained_without_alternates_and_survives_clone_removal(self) -> None:
        self.clone_repo.write("lamp/data.txt", "second\n")
        second = self.clone_repo.commit("second", allow_empty=False)

        pinning = self.pin(self.repository(base=self.base))
        snapshot = pinning.pins[0].snapshot
        self.assertFalse(os.path.lexists(snapshot / ".git/objects/info/alternates"),
                         "pinned snapshot must not borrow objects via alternates")
        self.assertTrue(list((snapshot / ".git/objects/pack").glob("*.pack")),
                        "pinned snapshot must hold packed objects in its own object store")

        # Deleting the original live clone proves the snapshot holds a complete,
        # immutable object store for both its pinned commit and its comparison base.
        shutil.rmtree(self.clone)
        self.assertEqual(git(snapshot, "rev-parse", "HEAD"), second)
        self.assertIn("lamp/data.txt", git(snapshot, "ls-tree", "-r", "--full-tree", second))
        self.assertEqual(git(snapshot, "show", f"{second}:lamp/data.txt"), "second")
        self.assertEqual(git(snapshot, "show", f"{self.base}:lamp/data.txt"), "base")
        self.assertEqual(git(snapshot, "status", "--porcelain"), "")

        # Remote gate runners push the pinned commit's reachable history from the snapshot.
        remote = init_bare_repo(self.directory / "remote.git")
        git(snapshot, "push", "--quiet", os.fspath(remote), f"+{second}:refs/heads/pushed")
        self.assertEqual(git(remote, "rev-parse", "refs/heads/pushed"), second)

    def test_legacy_alternates_snapshot_is_replaced_with_self_contained_pack(self) -> None:
        snapshot = self.pin().pins[0].snapshot
        pack_dir = snapshot / ".git/objects/pack"
        for item in list(pack_dir.iterdir()):
            item.unlink()
        atomic_file.write_text(snapshot / ".git/objects/info/alternates",
                               os.fspath(self.clone / ".git/objects") + "\n")
        self.assertFalse(asset_repository_pins._usable(snapshot, self.base))

        pinning = self.pin()
        self.assertEqual(pinning.pins[0].snapshot, snapshot)
        self.assertFalse(os.path.lexists(snapshot / ".git/objects/info/alternates"))
        self.assertTrue(list((snapshot / ".git/objects/pack").glob("*.pack")))
        shutil.rmtree(self.clone)
        self.assertEqual(git(snapshot, "show", f"{self.base}:lamp/data.txt"), "base")

    def test_retire_preserves_in_progress_dotted_staging_directories(self) -> None:
        pinning = self.pin()
        snapshot = pinning.pins[0].snapshot
        in_progress = snapshot.parent / f".{self.base[:12]}.staging"
        in_progress.mkdir()
        marker = in_progress / "staging-marker"
        atomic_file.write_text(marker, "building\n")

        asset_repository_pins.retire(self.root, pinning.pins)
        self.assertTrue(in_progress.is_dir())
        self.assertEqual(marker.read_text(), "building\n")


class ComponentOutputTests(GateTestCase):
    """A gate keeps the outputs of each runtime component job that passed, under
    that job's key, for every other checkout whose job has the same key."""

    def setUp(self) -> None:
        super().setUp()
        self.outputs = self.directory / "component-outputs"

    def components(self) -> Checkout:
        return self.checkout(
            [_build_job("build-xserver", f"{record('build-xserver')} && {X_SERVER_BUILD}"),
             _build_job("build-thing"),
             job("check-a", record("check-a"), depends_on=["build-xserver", "build-thing"])],
            {"recipe.txt": ["build-xserver", "build-thing"], "a.txt": ["check-a"]},
        )

    def key(self, checkout: Checkout, identifier: str) -> str:
        return self.scheduler.plan(checkout.root, assets=[], ignore_proofs=True,
                                   key_jobs=[identifier])["named_keys"][identifier]

    def gate_with_outputs(self, checkout: Checkout, expected: int = 0) -> list[str]:
        with mock.patch.dict(os.environ, {component_store.STORE_ENVIRONMENT: os.fspath(self.outputs)}):
            return self.expect_gate(checkout, expected)

    def test_a_passing_component_job_keeps_its_outputs_under_its_key(self) -> None:
        checkout = self.components()
        checkout.change("recipe.txt", "a.txt")
        lines = self.gate_with_outputs(checkout)
        key = self.key(checkout, "build-xserver")
        with component_store.leased(self.outputs, key) as entry:
            self.assertEqual(entry.job, "build-xserver")
            self.assertEqual(entry.read("production", "Xwayland"), b"#!/bin/sh\nexit 0\n")
        self.assertEqual(os.listdir(self.outputs / component_store.ENTRIES), [key],
                         "a job that builds no runtime component keeps nothing")
        self.assertTrue(any(line.startswith("build-xserver passed") and "kept for other checkouts" in line
                            for line in lines), lines)
        self.assertEqual(self.proofs(), ["build-thing", "build-xserver", "check-a"],
                         "a kept output is no proof: each build's own pass is, whether it keeps outputs or not")

    def test_a_gate_of_uncommitted_changes_keeps_nothing(self) -> None:
        checkout = self.components()
        atomic_file.write_text(checkout.root / "a.txt", "uncommitted\n")
        self.gate_with_outputs(checkout)
        self.assertIn("build-xserver", self.ran())
        self.assertFalse((self.outputs / component_store.ENTRIES).exists(),
                         "no commit's key describes what this build compiled")

    def test_a_component_that_passes_after_a_source_edit_keeps_no_output(self) -> None:
        checkout = self.checkout(
            [_build_job("build-xserver", f"{X_SERVER_BUILD} && printf 'edited\\n' > recipe.txt")],  # atomic-write: exempt deliberate mid-gate fixture edit
            {"recipe.txt": ["build-xserver"]}, change=("recipe.txt",))
        self.gate_with_outputs(checkout, expected=1)
        self.assertFalse((self.outputs / component_store.ENTRIES).exists())

    def test_keep_outputs_tells_the_store_when_the_run_reused_outputs(self) -> None:
        checkout = self.components()
        checkout.change("recipe.txt", "a.txt")
        with mock.patch.object(runtime_components, "reused", return_value=True), \
                mock.patch.object(runtime_components, "deposit", return_value="") as deposit:
            self.gate_with_outputs(checkout)
        self.assertEqual(deposit.call_args.kwargs, {"built": False})

    def test_outputs_that_cannot_be_kept_never_fail_the_gate(self) -> None:
        checkout = self.components()
        checkout.change("recipe.txt")
        self.outputs.mkdir()
        self.outputs.chmod(0o500)
        self.addCleanup(self.outputs.chmod, 0o700)
        lines = self.gate_with_outputs(checkout)
        self.assertTrue(any(line.startswith("build-xserver passed") and "could not be kept" in line
                            for line in lines), lines)


class PendingJobTests(GateTestCase):
    def test_coordinator_clone_warning_precedes_the_pool_and_names_the_pinned_input(self) -> None:
        checkout = self.checkout([job("check-a", record("check-a"))], {"a.txt": ["check-a"]})
        # Match SeedDesk's ignored namespace for the gate's repository links;
        # otherwise source confirmation treats the generated link as input.
        atomic_file.write_text(checkout.root / ".gitignore", "/.artifacts/\n/target/\n/app-repositories/\n")
        branch = "mutator/" + "a" * 32 + "/chat-1"
        git(checkout.root, "branch", branch, checkout.base)
        checkout.change("a.txt")
        clone_repo, selected = write_asset_repo(
            self.directory / "clones" / "our-apps",
            {"README.md": "clone\n", "tjm.json": {"README.md": {"jobs": []}}},
            commit_message="clone", user_name="Asset repository",
        )
        clone = clone_repo.root
        clone_repo.write("README.md", "coordinator repair\n")
        parent = clone_repo.commit("repair")
        clone_repo.branch(branch, parent)
        clone_repo.reset(selected)
        host_input = self.directory / "repositories.json"
        asset_repository_pins.write_host_input(host_input, (app_location.HostRepository("our-apps", clone, selected),))
        pin = asset_repository_pins.pin
        submit_order = []

        def landed_after_pinning(*args, **kwargs):
            pinning = pin(*args, **kwargs)
            git(clone, "reset", "--hard", parent)
            return pinning

        real_submit = self.scheduler.submit

        def submitted(*args, **kwargs):
            submit_order.append(len(self.scheduler.submissions))
            return real_submit(*args, **kwargs)

        with mock.patch.dict(os.environ, {
            test_job_gate.WORKSPACE_ENVIRONMENT: os.fspath(self.directory),
            app_location.HOST_REPOSITORIES_ENVIRONMENT: os.fspath(host_input),
        }), mock.patch.object(asset_repository_pins, "pin", side_effect=landed_after_pinning), \
                mock.patch.object(sds, "submit", side_effect=submitted):
            lines = self.gate_ok(checkout, mutator_branch=branch)
        # gate() restores its environment on return. Inspect the gate's
        # retained input, rather than the enclosing fixture's live clone list.
        pinned_input = checkout.root / asset_repository_pins.SNAPSHOT_DIRECTORY / asset_repository_pins.HOST_INPUT_NAME
        repositories = app_location.parse_host_input(pinned_input.read_bytes())
        warnings = [line for line in lines if line.startswith("Warning:")]
        self.assertEqual(len(warnings), 1, lines)
        self.assertIn(f"uses the clone at {selected}", warnings[0])
        self.assertIn(f"coordinator branch {branch} is at {parent}", warnings[0])
        self.assertIn('open_worktree(repository="our-apps")', warnings[0])
        self.assertEqual(len(submit_order), 1)
        self.assertLess(lines.index(warnings[0]), next(i for i, line in enumerate(lines) if line == test_job_gate.STARTING_LINE))
        self.assertEqual(self.ran(), ["check-a"], "the warning refuses and skips nothing")
        self.assertEqual(git(repositories[0].checkout, "rev-parse", "HEAD"), selected)
        self.assertEqual((repositories[0].checkout / "README.md").read_text(), "clone\n")
        self.assertEqual(git(clone, "rev-parse", "HEAD"), parent, "the simulated landing stays untouched")

    def test_capability_skips_are_reported_after_a_run_and_a_reused_proof_runs_nothing(self) -> None:
        record = {"test": "harness:fixture.Case.test_skipped", "capability": "private-test-audio-server",
                  "reason": "fixture has no private server", "requires": "test needs a private server"}
        decision = {key: value for key, value in record.items() if key != "test"}
        script = (f"import sys; sys.path.insert(0, {str(SCRIPTS)!r}); import job_trace; "
                  "import test_capabilities as caps; caps.initialize_reports(); "
                  f"caps.report({record['test']!r}, {decision!r}); "
                  "k=job_trace.start('fixture passed',kind='tests',check='harness:fixture.Case.test_passed'); "
                  "job_trace.finish(k,True,'passed')")
        checkout = self.checkout([job("tests-a", sys.executable + " -c " + shlex.quote(script), kind="tests")],
                                 {"a.txt": ["tests-a"]}, change=("a.txt",))
        declaration = {"runner": "python", "module": "fixture", "capability": record["capability"],
                       "reason": record["requires"]}
        self.scheduler.with_host_facts(capabilities={"tests-a": {
            "declaration": [declaration], "host_absent": {record["capability"]: record["reason"]},
            "job_declarations": {"tests-a": [declaration]}}})
        for repeated in (False, True):
            lines = self.gate_ok(checkout)
            reports = [line for line in lines if line.startswith("Skipped harness:fixture.Case.test_skipped:")]
            # A proof is a key alone: only the run that skipped reports the skip.
            self.assertEqual(len(reports), 0 if repeated else 1, lines)
            if not repeated:
                self.assertIn("missing capability private-test-audio-server", reports[0])
            self.assertEqual(self.started, [] if repeated else ["tests-a"])

    def test_a_range_with_nothing_pending_is_accepted_without_running_anything(self) -> None:
        checkout = self.checkout([job("check-a", record("check-a"))], {"a.txt": ["check-a"]})
        checkout.commit("nothing changed")
        lines = self.gate_ok(checkout)
        self.assertEqual(self.ran(), [])
        self.assertIn("0 of 1 jobs are pending.", lines)
        self.assertTrue(any(line.startswith("Nothing is pending") for line in lines), lines)

    def test_a_passing_job_writes_its_proof_and_the_next_gate_needs_nothing(self) -> None:
        checkout = self.checkout(
            [job("check-a", record("check-a")), job("check-b", record("check-b"))],
            {"a.txt": ["check-a"], "b.txt": ["check-b"]}, change=("a.txt",))
        lines = self.gate_ok(checkout)
        self.assertEqual(self.ran(), ["check-a"])
        self.assertEqual(self.proofs(), ["check-a"])
        self.assertRegex(
            "\n".join(lines),
            r"(?m)^check-a passed in (?:\d+ s|\d+ min|\d+ h \d{2} min); its proof is recorded\.$",
        )
        lines = self.gate_ok(checkout)
        self.assertEqual(self.ran(), ["check-a"], "a proven job never runs again")
        self.assertIn("0 of 2 jobs are pending; 1 changed job was proven by earlier gates.", lines)

    def test_without_a_store_every_pending_job_runs_and_no_proof_is_written(self) -> None:
        checkout = self.checkout([job("check-a", record("check-a"))], {"a.txt": ["check-a"]}, change=("a.txt",))
        for _ in range(2):
            lines = self.gate_ok(checkout, store=False)
        self.assertEqual(self.ran(), ["check-a", "check-a"])
        self.assertFalse(self.store_directory.exists())
        self.assertIn("No proof store was given to this gate: no job counts as proven, and no proof is written.",
                      lines)

    def test_a_dependency_runs_first_and_a_build_job_proves_its_own_key(self) -> None:
        checkout = self.checkout(
            [_build_job("build-thing"),
             job("check-thing", record("check-thing"), depends_on=["build-thing"])],
            {"thing.txt": ["check-thing"], "recipe.txt": ["build-thing"]}, change=("thing.txt",))
        self.gate_ok(checkout)
        self.assertEqual(self.ran(), ["build-thing", "check-thing"])
        self.assertEqual(self.proofs(), ["build-thing", "check-thing"])

    def test_uncommitted_changes_run_every_job_and_read_or_write_no_proof(self) -> None:
        checkout = self.checkout(
            [job("check-a", record("check-a")), job("check-b", record("check-b"))],
            {"a.txt": ["check-a"], "b.txt": ["check-b"]},
        )
        atomic_file.write_text(checkout.root / "a.txt", "uncommitted\n")
        with mock.patch.object(test_job_gate, "source_fingerprint") as fingerprint:
            plan = test_job_gate.plan_gate(checkout.root, full_repository=False,
                                          store=self.store_directory, failed=())
        fingerprint.assert_not_called()
        self.assertFalse(plan.committed_inputs)
        self.assertIn("check-a", plan.environments, "diagnostics still hand SDScheduler's environments to runners")
        lines = self.gate_ok(checkout)
        self.assertEqual(sorted(self.ran()), ["check-a", "check-b"])
        self.assertEqual(self.proofs(), [])
        self.assertFalse(any("Proofs are read from and written to" in line for line in lines), lines)
        self.assertTrue(any("uncommitted changes" in line for line in lines), lines)

    def test_the_full_repository_diagnostic_runs_every_job_and_writes_no_proof(self) -> None:
        checkout = self.checkout(
            [job("check-a", record("check-a")), job("check-b", record("check-b"))],
            {"a.txt": ["check-a"], "b.txt": ["check-b"]},
        )
        lines = self.gate_ok(checkout, full_repository=True)
        self.assertEqual(sorted(self.ran()), ["check-a", "check-b"])
        self.assertEqual(self.proofs(), [])
        self.assertTrue(any("Full Repository diagnostic" in line for line in lines), lines)


class FailureTests(GateTestCase):
    def test_failure_causes_are_reported_after_the_successful_test_tail(self):
        output = ("test fixture::first ... FAILED\n"
                  "thread 'fixture::first' panicked at fixture.rs:42:7:\n"
                  "the installed spawner is unavailable\n")
        script = f"print({output!r} + 'test fixture::later ... ok\\n' * 1000); raise SystemExit(101)"
        checkout = self.checkout([job("fail", "python3 -c " + shlex.quote(script))], {"a.txt": ["fail"]}, change=("a.txt",))
        lines = self.expect_gate(checkout, test_job_gate.FAILURE_STATUS)
        diagnostic = [line for line in lines if line.startswith("Failed test diagnostic:")][-1]
        self.assertIn("fixture::first [fail]", diagnostic)
        self.assertIn("fixture.rs:42:7", diagnostic)
        self.assertIn("the installed spawner is unavailable", diagnostic)
        self.assertIn("Complete test log:", diagnostic)
        self.assertNotIn("fixture::later", diagnostic)
        log = Path(diagnostic.splitlines()[1].removeprefix("Complete test log: "))
        tail, _ = test_job_gate.log_tail(log)
        self.assertNotIn("the installed spawner is unavailable", "\n".join(tail))
        diagnostic_index = [i for i, line in enumerate(lines) if line.startswith("Failed test diagnostic:")][-1]
        self.assertGreater(diagnostic_index, next(i for i, line in enumerate(lines) if line.startswith("The last ")))
        self.assertEqual(self.proofs(), [])

    def failing_checkout(self) -> Checkout:
        # `slow` runs until the gate has reported `fail`'s failure, so it is
        # still running at the failure; `later` becomes ready only after
        # `slow` passed, which is after the failure.
        return self.checkout(
            [job("slow", directory_watch.await_command('"$MARKS/failure-reported"') + "; " + record("slow")),
             job("fail", 'touch "$MARKS/failed"; echo "the fixture fails"; exit 3'),
             job("later", record("later"), depends_on=["slow"])],
            {"a.txt": ["slow", "fail", "later"]}, change=("a.txt",))

    def test_a_failure_starts_nothing_more_and_running_jobs_finish_and_keep_their_proofs(self) -> None:
        lines = self.expect_gate(self.failing_checkout(), test_job_gate.FAILURE_STATUS)
        self.assertEqual(self.ran(), ["slow"], "later was ready after the failure and must not start")
        self.assertEqual(self.proofs(), ["slow"])
        failure = next(index for index, line in enumerate(lines) if line.startswith("FAILED: fail"))
        passed = lines.index("slow passed in 1 s; its proof is recorded.") if \
            "slow passed in 1 s; its proof is recorded." in lines else \
            next(index for index, line in enumerate(lines) if line.startswith("slow passed"))
        self.assertLess(failure, passed, "the failure is printed at once, before the running job ends")
        self.assertIn("    the fixture fails", lines)
        self.assertTrue(any(line.startswith("The job gate failed: fail failed; 1 job did not start and stays pending") for line in lines),
                        lines)

    def test_keep_going_reports_independent_failures_keeps_proofs_and_never_hands_over(self):
        jobs = [job("fail-a", "echo 'error: first compiler cause'; seq 1 250; exit 3"),
                job("fail-b", "echo 'FAIL: independent test cause'; exit 4"),
                job("pass", record("pass")),
                job("child", record("child"), depends_on=["fail-a"]),
                job("grandchild", record("grandchild"), depends_on=["child"]),
                job("unchanged", record("unchanged"))]
        checkout = self.checkout(jobs, {"a.txt": [item["id"] for item in jobs[:-1]], "b.txt": ["unchanged"]}, change=("a.txt",))
        with mock.patch.object(test_job_gate, "_run_hand_over_sds") as handover:
            lines = self.expect_gate(checkout, test_job_gate.FAILURE_STATUS, keep_going=True,
                                     hand_over="runtime", environment="keep-going-fixture")
        handover.assert_not_called()
        self.assertEqual(self.ran(), ["pass"])
        self.assertEqual(self.proofs(), ["pass"])
        self.assertEqual(set(self.started), {"fail-a", "fail-b", "pass"})
        self.assertEqual(gate_history.read_failed_jobs(self.history, "keep-going-fixture"), ("fail-a", "fail-b"))
        summaries = [line for line in lines if ": FAILED: " in line]
        self.assertEqual(len(summaries), 2, lines)
        for identifier, cause in [("fail-a", "error: first compiler cause"), ("fail-b", "FAIL: independent test cause")]:
            summary = next(line for line in summaries if line.startswith(identifier + ":"))
            self.assertIn(cause, summary)
            log = Path(summary.split("; log: ", 1)[1])
            self.assertTrue(log.is_file(), summary)
            self.assertIn(cause, log.read_text())
        self.assertFalse(any("accepted" in line for line in lines), lines)
        # Repair only the failures in a later commit: the passing job's input
        # key is unchanged, so an ordinary final gate must reuse its proof.
        for item in jobs[:2]:
            item["command"] = record(item["id"])
        checkout.write_definitions(jobs)
        checkout.commit("repair both independent failures")
        self.clear_ran()
        self.gate_ok(checkout)
        self.assertNotIn("pass", self.started)
        self.assertNotIn("unchanged", self.started)
        self.assertEqual(set(self.ran()), {"fail-a", "fail-b", "child", "grandchild"})

    def test_keep_going_still_stops_admission_for_host_conditions(self):
        for command in ["echo 'SeedDesk host unusable: fixture disk full'; exit 78", "exit 78"]:
            with self.subTest(command=command):
                if hasattr(self, "host_checkout"):
                    checkout = self.host_checkout
                    checkout.write_definitions([job("fail-a", command), job("later", record("later"), depends_on=["fail-a"])])
                    checkout.commit("change host failure")
                    (self.marks / "failure-reported").unlink(missing_ok=True)
                else:
                    checkout = self.host_checkout = self.checkout(
                        [job("fail-a", command), job("later", record("later"), depends_on=["fail-a"])],
                        {"a.txt": ["fail-a", "later"]}, change=("a.txt",))
                lines = self.expect_gate(checkout, test_job_gate.HOST_UNAVAILABLE_STATUS, keep_going=True)
                self.assertEqual(self.started, ["fail-a"])
                self.assertEqual(self.proofs(), [])
                self.assertTrue(any(line.startswith("SeedDesk host unusable:") for line in lines), lines)
                # The host's condition is nobody's failure: said once as that, never as FAILED.
                self.assertFalse([line for line in lines if line.startswith("FAILED")], lines)
                self.assertEqual(len([line for line in lines if line.startswith("NOT JUDGED: fail-a ")]), 1, lines)
                self.assertFalse([line for line in lines if line.startswith("The job gate failed")], lines)

    def test_keep_going_success_hands_over_and_records_ordinary_proofs(self):
        checkout = self.checkout([job("pass", record("pass"))], {"a.txt": ["pass"]}, change=("a.txt",))
        with mock.patch.object(test_job_gate, "_run_hand_over_sds", return_value=(0, [])) as handover:
            self.gate_ok(checkout, keep_going=True, hand_over="runtime")
        handover.assert_called_once()
        self.assertEqual(self.proofs(), ["pass"])

    def test_the_jobs_that_failed_run_first_in_the_environments_next_gate(self) -> None:
        checkout = self.checkout(
            [job("first", record("first")), job("second", record("second")),
             job("flaky", 'if [ -e "$MARKS/fixed" ]; then ' + record("flaky") + '; else exit 1; fi')],
            {"a.txt": ["first", "second", "flaky"]}, change=("a.txt",))
        self.scheduler.max_workers = 1
        (self.marks / "fixed").touch()
        self.gate_ok(checkout, store=False, environment="chat-fixture")
        self.assertEqual(self.started, ["first", "second", "flaky"], "definition order")
        (self.marks / "fixed").unlink()
        self.clear_ran()
        self.expect_gate(checkout, test_job_gate.FAILURE_STATUS, store=False, environment="chat-fixture")
        self.assertEqual(gate_history.read_failed_jobs(self.history, "chat-fixture"), ("flaky",))
        (self.marks / "fixed").touch()
        self.clear_ran()
        lines = self.gate_ok(checkout, store=False, environment="chat-fixture")
        self.assertIn("These failed in this environment's previous gate and run first: flaky.", lines)
        self.assertEqual(gate_history.read_failed_jobs(self.history, "chat-fixture"), (),
                         "a passing gate leaves an empty record, so nothing goes first any more")

    def test_a_host_condition_is_reported_as_one(self) -> None:
        checkout = self.checkout(
            [job("check-a", 'echo "SeedDesk host unusable: the fixture disk is full"; exit 1')],
            {"a.txt": ["check-a"]}, change=("a.txt",))
        lines = self.expect_gate(checkout, test_job_gate.HOST_UNAVAILABLE_STATUS)
        self.assertIn("SeedDesk host unusable: the fixture disk is full", lines)

    def test_a_job_that_failed_on_a_full_disk_is_a_host_condition_even_unannounced(self) -> None:
        checkout = self.checkout([job("check-a", "exit 1")], {"a.txt": ["check-a"]}, change=("a.txt",))
        import host_storage

        measured: list[list[Path]] = []

        def exhausted(paths):
            measured.append(list(paths))
            return "the filesystem holding the fixture has 0 bytes free"

        with mock.patch.object(host_storage, "exhausted_filesystem", side_effect=exhausted):
            lines = self.expect_gate(checkout, test_job_gate.HOST_UNAVAILABLE_STATUS)
        self.assertIn("SeedDesk host unusable: the filesystem holding the fixture has 0 bytes free", lines)
        self.assertIn(checkout.root / "target", measured[0])
        with mock.patch.object(host_storage, "exhausted_filesystem", return_value=None):
            lines = self.expect_gate(checkout, test_job_gate.FAILURE_STATUS)
        self.assertFalse(any(line.startswith("SeedDesk host unusable") for line in lines), lines)


class FailureDiagnosticTests(unittest.TestCase):
    def setUp(self):
        self.path = temp_dir(self) / "output.log"

    def extract(self, text):
        atomic_file.write_bytes(self.path, text.encode("utf-8"))
        reader = FailureLog(self.path)
        reader.read(final=True)
        return reader, "\n".join(reader.blocks("fixture-job"))

    def test_rust_native_and_libtest_blocks_keep_locations_and_causes(self):
        _, text = self.extract("test first ... FAILED\nthread 'first' panicked at fixture.rs:1:2:\n"
                               "called Option::unwrap() on a None value\n"
                               + "test later ... ok\n" * 1000
                               + "failures:\n\n---- second stdout ----\n"
                               "thread 'second' panicked at fixture.rs:3:4:\n"
                               "assertion `left == right` failed\n left: []\n right: [(1, 1)]\n"
                               "\nfailures:\n first\n second\ntest result: FAILED\n")
        for fragment in ("first", "fixture.rs:1:2", "Option::unwrap()", "second", "fixture.rs:3:4", "right: [(1, 1)]"):
            self.assertIn(fragment, text)
        self.assertNotIn("later", text)

    def test_a_child_splitting_a_result_line_never_lends_its_output_to_another_test(self):
        reader, text = self.extract("test first ... FAILED\n"
                                    "test fourth ... child stderr before dying\nFAILED\n"
                                    "test passes ... ok\n\nfailures:\n\n"
                                    "---- first stdout ----\nthread 'first' panicked at f.rs:1:2:\nDISTINCT-1\n\n"
                                    "---- fourth stdout ----\nthread 'fourth' panicked at f.rs:3:4:\nDISTINCT-4\n\n"
                                    "failures:\n    first\n    fourth\n\ntest result: FAILED\n")
        blocks = reader.blocks("fixture-job")
        self.assertEqual(len(blocks), 2, text)
        self.assertNotIn("child stderr", blocks[0])
        self.assertIn("DISTINCT-1", blocks[0])
        self.assertIn("DISTINCT-4", blocks[1])

    def test_nocapture_panics_between_result_start_and_failed_are_retained(self):
        # Direct --nocapture panic printed on the same line as `test ... `.
        reader, text = self.extract(
            "running 1 test\n"
            "test compositor::footage::check_script ... "
            "thread 'compositor::footage::check_script' panicked at src/compositor/footage/mod.rs:28:5:\n"
            "the script: line 84: 3600001ms (3600.001s) is out of range: a duration is 0s to 3600s\n"
            "note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace\n"
            "FAILED\n\n"
            "failures:\n"
            "    compositor::footage::check_script\n\n"
            "test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.01s\n"
        )
        blocks = reader.blocks("footage-check")
        self.assertEqual(len(blocks), 1, text)
        self.assertIn("Failed test diagnostic: compositor::footage::check_script [footage-check]", blocks[0])
        self.assertIn("src/compositor/footage/mod.rs:28:5", blocks[0])
        self.assertIn("the script: line 84: 3600001ms (3600.001s) is out of range", blocks[0])

        # --nocapture output before a panic keeps the panic ahead of the preamble.
        _, preamble_text = self.extract(
            "running 1 test\n"
            "test compositor::footage::record_script ... footage: frame 100 kept, at script line 11 of 85\n"
            "footage: frame 200 kept, at script line 15 of 85\n"
            "thread 'compositor::footage::record_script' panicked at src/compositor/footage/mod.rs:55:6:\n"
            "the recording failed: line 20: missing control\n"
            "FAILED\n\n"
            "failures:\n"
            "    compositor::footage::record_script\n\n"
            "test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 1.20s\n"
        )
        self.assertIn("src/compositor/footage/mod.rs:55:6", preamble_text)
        self.assertIn("the recording failed: line 20: missing control", preamble_text)
        self.assertNotIn("frame 100 kept", preamble_text)

        # Sealed copy under --nocapture: inner stderr arrives before inner `test ... FAILED`.
        sealed_reader, sealed_text = self.extract(
            "running 1 test\n"
            "test compositor::footage::record_script ... \n"
            "running 1 test\n"
            "thread 'compositor::footage::record_script' panicked at src/compositor/footage/mod.rs:48:5:\n"
            "the script: line 6: write `wifi \"NAME\" [signal PERCENT]`\n"
            "note: run with `RUST_BACKTRACE=1` environment variable to display a backtrace\n"
            "test compositor::footage::record_script ... FAILED\n\n"
            "failures:\n"
            "    compositor::footage::record_script\n\n"
            "test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s\n"
            "thread 'compositor::footage::record_script' panicked at crates/seeddesk-test-seal/src/lib.rs:896:5:\n"
            "the sealed copy of compositor::footage::record_script failed with exit status 101\n"
            "FAILED\n"
        )
        sealed_blocks = sealed_reader.blocks("footage")
        self.assertEqual(len(sealed_blocks), 1, sealed_text)
        self.assertIn("src/compositor/footage/mod.rs:48:5", sealed_blocks[0])
        self.assertIn('the script: line 6: write `wifi "NAME" [signal PERCENT]`', sealed_blocks[0])

        # A passing --nocapture test (including should_panic output) never invents a failure.
        ok_reader, ok_text = self.extract(
            "running 1 test\n"
            "test expected_panic ... thread 'expected_panic' panicked at fixture.rs:9:1:\n"
            "expected panic message\n"
            "ok\n\n"
            "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.00s\n"
        )
        self.assertEqual(ok_reader.blocks("fixture-job"), [], ok_text)

    def test_python_tracebacks_and_final_exceptions_survive_later_modules(self):
        _, text = self.extract("=" * 70 + "\nFAIL: test_launch (fixture.Tests.test_launch)\n"
                               + "-" * 70 + "\nTraceback (most recent call last):\n"
                               '  File "fixture.py", line 42, in test_launch\n'
                               "    self.assertEqual(actual, expected)\nAssertionError: [] != [1]\n"
                               + "-" * 70 + "\nRan 1 test in 0.001s\nFAILED (failures=1)\n"
                               + "." * 3000 + "\nRan 3000 tests in 0.001s\nOK\n"
                               + "ERROR: test_load (fixture.Tests.test_load)\nTraceback (most recent call last):\n"
                               '  File "other.py", line 9, in test_load\nRuntimeError: launch unavailable\n')
        for fragment in ("test_launch", '"fixture.py", line 42', "AssertionError: [] != [1]", "test_load", "RuntimeError: launch unavailable"):
            self.assertIn(fragment, text)
        self.assertNotIn("Ran 3000", text)

    def test_huge_unicode_assertions_are_bounded_and_keep_both_line_ends(self):
        reader, text = self.extract("test huge ... FAILED\nthread 'huge' panicked at fixture.rs:5:6:\n"
                                    "assertion `left == right` failed\n left: [" + "雪" * 1_000_000
                                    + "] trailing-left\\n\n right: [" + "雪" * 1_000_000 + "] trailing-right\n"
                                    + "test later ... ok\n" * 1000)
        self.assertIn("fixture.rs:5:6", text)
        self.assertIn("assertion `left == right` failed", text)
        self.assertIn("trailing-left\\n", text)
        self.assertIn("trailing-right", text)
        self.assertIn("truncated", text)
        self.assertIn(str(self.path), text)
        self.assertLess(len(text.encode("utf-8")), SUMMARY_BYTES)
        self.assertLess(reader.failures[0].head_bytes + reader.failures[0].tail_bytes, 2048)

    def test_more_failures_and_deep_python_tracebacks_keep_first_cause_and_final_error(self):
        output = "FAIL: first (fixture.Tests.first)\nTraceback (most recent call last):\n"
        output += '  File "fixture.py", line 42, in first\n' * 1000
        output += "AssertionError: the first cause\n"
        for index in range(20):
            output += f"test failure{index} ... FAILED\nthread 'failure{index}' panicked at file.rs:1:2:\ncause {index}\n"
        reader, text = self.extract(output)
        self.assertIn("AssertionError: the first cause", text)
        self.assertIn("additional failure blocks", text)
        self.assertIn(str(self.path), text)
        self.assertLess(len(text.encode("utf-8")), SUMMARY_BYTES + 512)
        self.assertLessEqual(len(reader.failures), 8)

    def test_incremental_reads_and_an_unterminated_line_are_snapshot_evidence(self):
        reader = FailureLog(self.path)
        atomic_file.write_bytes(self.path, b"test live ... FAILED\nthread 'live' panicked at fixture.rs:1:2:\nlaunch")
        reader.read()
        self.assertNotIn("launch", "\n".join(reader.blocks("job")))
        with self.path.open("ab") as stream:
            stream.write(b" refused\n")
        reader.read()
        self.assertIn("launch refused", "\n".join(reader.blocks("job")))
        with self.path.open("ab") as stream:
            stream.write(b"last error without newline")
        reader.read(final=True)
        self.assertIn("last error without newline", "\n".join(reader.blocks("job")))
        atomic_file.write_text(self.path, "test replacement ... ok\n" * 100)
        reader.read(final=True)
        self.assertEqual(reader.blocks("job"), [], "a replaced log cannot carry earlier failures")

    def test_passing_output_and_missing_logs_never_invent_a_failure(self):
        reader, text = self.extract("test passes ... ok\nthread 'unrelated' panicked at fixture.rs:1:2:\nexpected panic\n")
        self.assertEqual(text, "")
        self.path.unlink()
        reader.read(final=True)
        self.assertIsNotNone(reader.unavailable)

    def test_cargo_caused_by_lines_after_a_blank_line_stay_in_the_compiler_diagnostic(self):
        sample = (
            "   Compiling seeddesk-app-file-browser v0.1.0\n"
            "error: could not parse/generate dep info at: /mnt/sds/worktree/target/demo.d\n"
            "\n"
            "Caused by:\n"
            "  0: failed to write dep info\n"
            "  1: No space left on device (os error 28)\n"
            "\n"
            "Compiler cache evidence: {\"counts\": 1}\n"
        )
        reader, text = self.extract(sample)
        self.assertEqual(len(reader.failures), 1, text)
        self.assertIn("Failed test diagnostic: error: could not parse/generate dep info", text)
        self.assertIn("Caused by:", text)
        self.assertIn("No space left on device (os error 28)", text)
        self.assertNotIn("Compiler cache evidence", text)

        # Deduplication considers the attached `Caused by:` lines: identical
        # causes collapse, whereas different causes stay distinct.
        mixed = (
            "error: could not parse/generate dep info at: /mnt/sds/worktree/target/demo.d\n\n"
            "Caused by:\n  0: No space left on device (os error 28)\n\n"
            "error: could not parse/generate dep info at: /mnt/sds/worktree/target/demo.d\n\n"
            "Caused by:\n  0: No space left on device (os error 28)\n\n"
            "error: could not parse/generate dep info at: /mnt/sds/worktree/target/demo.d\n\n"
            "Caused by:\n  0: Permission denied (os error 13)\n"
        )
        mixed_reader, mixed_text = self.extract(mixed)
        self.assertEqual(len(mixed_reader.failures), 2, mixed_text)
        self.assertIn("(repeated 2 times)", mixed_text)
        self.assertIn("Permission denied (os error 13)", mixed_text)

    def test_gallery_empty_sibling_targets_keep_probe_make_step_and_label_empty_separately(self):
        long_timings = "Style gallery took 18m 12s: " + "; ".join(
            f"apps/sample-{index} 1m 0{index % 10}s (compiled 40s, drew 12s)" for index in range(30)
        )
        asset_notes = "".join(f"Asset repositories: demo/app-{index}: noninteractive, so it draws no main window.\n" for index in range(12))
        output = (
            "     Running unittests src/main.rs (target/release/deps/settings-0)\n"
            "running 1 test\n"
            "test shell::style_gallery::style_gallery_settings ... ok\n"
            "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 500 filtered out; finished in 0.40s\n\n"
            "     Running tests/proxy_https.rs (target/release/deps/proxy_https-1)\n"
            "The Rust job executed no test; every selected test was skipped or the selection was empty.\n"
            "error: test failed, to rerun pass `--test proxy_https`\n\n"
            "Caused by:\n"
            "  process didn't exit successfully: `python3 scripts/rust_test_runtime.py target/release/deps/proxy_https-1 style_gallery` (exit status: 1)\n"
            "error: 1 target failed:\n"
            "    `--test proxy_https`\n"
            "     Running unittests src/lib.rs (target/release/deps/paint-0)\n"
            "The Rust job executed no test; every selected test was skipped or the selection was empty.\n"
            "error: test failed, to rerun pass `--lib`\n\n"
            "Caused by:\n"
            "  process didn't exit successfully: `python3 scripts/rust_test_runtime.py target/release/deps/paint-0 style_gallery` (exit status: 1)\n"
            "     Running tests/qr_helper.rs (target/release/deps/qr_helper-1)\n"
            "The Rust job executed no test; every selected test was skipped or the selection was empty.\n"
            "error: test failed, to rerun pass `--test qr_helper`\n\n"
            "Caused by:\n"
            "  process didn't exit successfully: `python3 scripts/rust_test_runtime.py target/release/deps/qr_helper-1 style_gallery` (exit status: 1)\n"
            "error: 2 targets failed:\n"
            "    `--lib`\n"
            "    `--test qr_helper`\n"
            "     Running tests/proxy_https.rs (target/release/deps/proxy_https-2)\n"
            "The Rust job executed no test; every selected test was skipped or the selection was empty.\n"
            "error: test failed, to rerun pass `--test proxy_https`\n\n"
            "Caused by:\n"
            "  process didn't exit successfully: `python3 scripts/rust_test_runtime.py target/release/deps/proxy_https-2 style_gallery` (exit status: 1)\n"
            "error: 1 target failed:\n"
            "    `--test proxy_https`\n"
            "Style gallery: /fixture/.artifacts/style-gallery/probe/index.html (diagnostic only)\n"
            "Review pictures to send the person: /fixture/.artifacts/style-gallery/probe/review-desktop.png\n"
            + asset_notes
            + "10 surfaces still draw an Original-only colour under the probe theme; see /fixture/.artifacts/style-gallery/probe/original-colours.txt\n"
            + long_timings + "\n"
            + "make: *** [scripts/account.mk:500: style-gallery] Error 1\n"
        )
        reader, text = self.extract(output)
        blocks = reader.blocks("focused")
        self.assertEqual(len(blocks), 2, text)
        self.assertIn("Failed test diagnostic: failing make step: [scripts/account.mk:500: style-gallery] Error 1 [focused]", blocks[0])
        self.assertIn("10 surfaces still draw an Original-only colour under the probe theme; see /fixture/.artifacts/style-gallery/probe/original-colours.txt", blocks[0])
        self.assertIn("make: *** [scripts/account.mk:500: style-gallery] Error 1", blocks[0])
        self.assertNotIn("proxy_https", blocks[0])
        self.assertNotIn("target failed", text)
        self.assertNotIn("to rerun pass", text)
        self.assertIn("Failed test diagnostic: empty Rust test selection (no tests executed) [focused]", blocks[1])
        self.assertIn("not an executed test failure", blocks[1])
        self.assertIn("--test proxy_https (x2)", blocks[1])
        self.assertIn("--lib", blocks[1])
        self.assertIn("--test qr_helper", blocks[1])

        # A later failing make step (such as CHECK_ONLY=1) replaces the earlier one.
        recheck = output + (
            "Rechecked kept probe pictures in shell, widgets, apps, mutator; "
            "19 Original-only colour findings. See /fixture/.artifacts/style-gallery/probe/original-colours.txt\n"
            "make: *** [scripts/account.mk:500: style-gallery] Error 1\n"
        )
        recheck_reader, _ = self.extract(recheck)
        recheck_blocks = recheck_reader.blocks("focused")
        self.assertEqual(len(recheck_blocks), 2)
        self.assertIn("19 Original-only colour findings. See /fixture/.artifacts/style-gallery/probe/original-colours.txt", recheck_blocks[0])

    def test_empty_sibling_target_followed_by_real_rust_failure_keeps_both_distinct(self):
        output = (
            "     Running unittests src/lib.rs (target/release/deps/settings-0)\n"
            "The Rust job executed no test; every selected test was skipped or the selection was empty.\n"
            "error: test failed, to rerun pass `--lib`\n\n"
            "Caused by:\n"
            "  process didn't exit successfully: `python3 scripts/rust_test_runtime.py target/release/deps/settings-0 style_gallery` (exit status: 1)\n"
            "     Running unittests src/main.rs (target/release/deps/settings-1)\n"
            "running 1 test\n"
            "test shell::style_gallery::style_gallery_settings ... FAILED\n\n"
            "failures:\n\n"
            "---- shell::style_gallery::style_gallery_settings stdout ----\n"
            "thread 'shell::style_gallery::style_gallery_settings' panicked at apps/settings/src/shell/style_gallery.rs:42:9:\n"
            "assertion failed: rendered_surface_is_visible\n\n"
            "failures:\n"
            "    shell::style_gallery::style_gallery_settings\n\n"
            "test result: FAILED. 0 passed; 1 failed; 0 ignored; 0 measured; 0 filtered out; finished in 0.12s\n"
            "error: test failed, to rerun pass `--bin seeddesk-settings`\n\n"
            "Caused by:\n"
            "  process didn't exit successfully: `python3 scripts/rust_test_runtime.py target/release/deps/settings-1 style_gallery` (exit status: 101)\n"
            "error: 2 targets failed:\n"
            "    `--lib`\n"
            "    `--bin seeddesk-settings`\n"
            "Failed, so its pictures are incomplete: apps: Command returned non-zero exit status 101.\n"
            "make: *** [scripts/account.mk:500: style-gallery] Error 1\n"
        )
        reader, text = self.extract(output)
        blocks = reader.blocks("focused")
        self.assertEqual(len(blocks), 3, text)
        self.assertIn("Failed test diagnostic: shell::style_gallery::style_gallery_settings [focused]", blocks[0])
        self.assertIn("assertion failed: rendered_surface_is_visible", blocks[0])
        self.assertIn("Failed test diagnostic: failing make step: [scripts/account.mk:500: style-gallery] Error 1 [focused]", blocks[1])
        self.assertIn("Failed, so its pictures are incomplete: apps:", blocks[1])
        self.assertIn("Failed test diagnostic: empty Rust test selection (no tests executed) [focused]", blocks[2])
        self.assertIn("Empty target: --lib", blocks[2])

        # A non-empty target crash without `test ... FAILED` is still kept as a failure.
        crashed = (
            "     Running unittests src/lib.rs (target/release/deps/app-0)\n"
            "The Rust job executed no test; every selected test was skipped or the selection was empty.\n"
            "error: test failed, to rerun pass `--lib`\n\n"
            "Caused by:\n"
            "  process didn't exit successfully: `python3 scripts/rust_test_runtime.py target/release/deps/app-0 style_gallery` (exit status: 1)\n"
            "     Running unittests src/main.rs (target/release/deps/app-1)\n"
            "fatal runtime error: stack overflow\n"
            "error: test failed, to rerun pass `--bin sample_app`\n\n"
            "Caused by:\n"
            "  process didn't exit successfully: `python3 scripts/rust_test_runtime.py target/release/deps/app-1 style_gallery` (exit status: 101)\n"
            "error: 2 targets failed:\n"
            "    `--lib`\n"
            "    `--bin sample_app`\n"
        )
        crash_reader, crash_text = self.extract(crashed)
        crash_blocks = crash_reader.blocks("focused")
        self.assertEqual(len(crash_blocks), 2, crash_text)
        self.assertIn("error: test failed, to rerun pass `--bin sample_app`", crash_blocks[0])
        self.assertIn("empty Rust test selection (no tests executed)", crash_blocks[1])
        self.assertIn("Empty target: --lib", crash_blocks[1])

    def test_standalone_empty_selection_is_labelled_without_hiding_failure(self):
        standalone = (
            "     Running unittests src/lib.rs (target/release/deps/seeddesk_core-0)\n"
            "The Rust job executed no test; every selected test was skipped or the selection was empty.\n"
            "error: test failed, to rerun pass `-p seeddesk-core --lib`\n\n"
            "Caused by:\n"
            "  process didn't exit successfully: `python3 scripts/rust_test_runtime.py target/release/deps/seeddesk_core-0 nonexistent` (exit status: 1)\n"
        )
        reader, text = self.extract(standalone)
        blocks = reader.blocks("tests-core")
        self.assertEqual(len(blocks), 1, text)
        self.assertIn("Failed test diagnostic: empty Rust test selection (no tests executed) [tests-core]", blocks[0])
        self.assertIn("The Rust job executed no test; every selected test was skipped or the selection was empty.", blocks[0])
        self.assertIn("Empty target: -p seeddesk-core --lib", blocks[0])
        self.assertNotIn("to rerun pass", blocks[0])

    def test_duplicate_excerpts_collapse_and_last_make_step_survives_earlier_cargo_errors(self):
        repeated = (
            "error[E0425]: cannot find value `missing` in this scope\n"
            " --> src/lib.rs:9:5\n\n"
        ) * 4
        dup_reader, dup_text = self.extract(repeated)
        dup_blocks = dup_reader.blocks("focused")
        self.assertEqual(len(dup_blocks), 1, dup_text)
        self.assertIn("(repeated 4 times)", dup_blocks[0])
        self.assertEqual(dup_reader.omitted, 0)

        many_cargo_errors = "".join(
            f"error[E0425]: cannot find value `missing_{index}` in this scope\n"
            f" --> crates/sample/src/file_{index}.rs:{index + 1}:5\n"
            + "".join(f"  | note line {line} {'x' * 70}\n" for line in range(10))
            + "\n"
            for index in range(16)
        )
        full_log = (
            many_cargo_errors
            + "10 surfaces still draw an Original-only colour under the probe theme; "
              "see /fixture/.artifacts/style-gallery/probe/original-colours.txt\n"
            + "make: *** [scripts/account.mk:500: style-gallery] Error 1\n"
        )
        reader = FailureLog(self.path, max_failures=100)
        atomic_file.write_text(self.path, full_log)
        reader.read(final=True)
        # Even when sdscheduler_client passes a large budget, the last failing
        # make step lands inside the 8 KiB wake budget.
        blocks = reader.blocks("focused", summary_bytes=2 * 1024 * 1024)
        joined = "\n".join(blocks)
        self.assertIn("failing make step: [scripts/account.mk:500: style-gallery] Error 1", joined)
        self.assertIn("/fixture/.artifacts/style-gallery/probe/original-colours.txt", joined)
        prefix_bytes = 0
        make_end = None
        for block in blocks:
            prefix_bytes += len(block.encode("utf-8")) + 1
            if "failing make step:" in block:
                make_end = prefix_bytes
                break
        self.assertIsNotNone(make_end)
        self.assertLessEqual(make_end, SUMMARY_BYTES)


class FocusedFailureEvidenceTests(unittest.TestCase):
    """A failed ad-hoc job (every `make focused` command) prints every failure
    from its complete log, however much ordinary output surrounds them."""

    MESSAGES = (
        "the fact sheet band moved by 0 rows, expected 3",
        "frontend transaction mutated the filesystem: .git/index.lock",
        "New App must follow the divider\n  left: 120\n right: 96",
        "git child died with signal 31 (SIGSYS) in the sealed copy",
    )
    NAMES = ("quarantine::fact_sheet", "filesystem_watch", "every_element_follows_the_divider", "sealed::git_status")

    def setUp(self):
        self.root = temp_dir(self)
        noise = "".join(f"[frontend] frame {index}: layout pass settled, {'x' * 80}\n" for index in range(4000))
        sections = []
        for index, (name, message) in enumerate(zip(self.NAMES, self.MESSAGES)):
            body = noise if index == 0 else noise[: 20_000]
            if name.startswith("sealed::"):
                # A sealed copy's stderr, relayed into the outer test's capture,
                # then the outer test's own panic about the copy.
                body += (f"thread '{name}' panicked at crates/seeddesk-mutator/src/fixture.rs:{index + 10}:5:\n"
                         f"{message}\n")
                message = f"the sealed copy of {name} failed with exit status 101"
                name_location = "crates/seeddesk-test-seal/src/lib.rs:900:9"
            else:
                name_location = f"crates/seeddesk-mutator/src/fixture.rs:{index + 10}:5"
            sections.append(f"---- {name} stdout ----\n{body}thread '{name}' panicked at {name_location}:\n"
                            f"{message}\n\n")
        self.log = ("running 181 tests\n" + "".join(f"test {name} ... FAILED\n" for name in self.NAMES)
                    + "test passing ... ok\n" * 177 + "\nfailures:\n\n" + "".join(sections)
                    + "\nfailures:\n" + "".join(f"    {name}\n" for name in self.NAMES)
                    + "\ntest result: FAILED. 177 passed; 4 failed; 0 ignored\n\n"
                    + "".join(f"SEEDDESK_FOCUSED_SOURCE {{\"phase\": {index}}}\n" for index in range(300))
                    + "Compiler cache evidence: {\"counts\": " + "1" * 2000 + "}")
        self.assertGreater(len(self.log.encode()), 512 * 1024, "the failures lie beyond any tail read")
        self.requests: list[dict] = []

    def scheduler(self, *, windowed: bool):
        data = self.log.encode()

        def send_request(payload, **_kwargs):
            self.requests.append(dict(payload))
            self.assertEqual(payload["command"], "read-log")
            limit = min(int(payload.get("max_bytes", 256 * 1024)), 512 * 1024)
            if windowed and "offset" in payload:
                offset = min(int(payload["offset"]), len(data))
                window = data[offset:offset + limit]
                if offset + len(window) < len(data) and b"\n" in window:
                    window = window[: window.rindex(b"\n") + 1]
                return {"done": True, "available": True, "text": window.decode(), "offset": offset,
                        "next_offset": offset + len(window), "size": len(data)}
            # A service without windowed reads answers every read with the tail.
            return {"done": True, "available": True, "text": data[-limit:].decode(errors="replace"),
                    "truncated": len(data) > limit}

        return mock.patch.object(sds, "send_request", side_effect=send_request)

    def print_failed(self, entry=None):
        status = {"id": 2194, "jobs": [entry or {"id": "focused", "state": "failed", "runner": "buildhost",
                                                  "log": "/remote/logs/run.log",
                                                  "local_log": "/hidden/state/remote-logs/req-2194-focused.log"}]}
        out = io.StringIO()
        with redirect_stdout(out):
            sds._print_job_log(status, on_pass_full=True, root=self.root)
        return out.getvalue()

    def test_every_failing_tests_panic_survives_output_far_longer_than_any_tail(self):
        with self.scheduler(windowed=True):
            printed = self.print_failed()
        tail = "\n".join(self.log.splitlines()[-200:])
        self.assertNotIn(self.MESSAGES[0], tail, "the old 200-line tail would have lost it")
        for name in self.NAMES:
            self.assertIn(f"Failed test diagnostic: {name} [focused]", printed)
        for message in self.MESSAGES:
            for line in message.splitlines():
                self.assertIn(line.strip(), printed)
        self.assertIn("the sealed copy of sealed::git_status failed", printed)
        kept = self.root / sds.FAILED_JOB_LOG_DIRECTORY / "req-2194-focused.log"
        self.assertEqual(kept.read_bytes(), self.log.encode(), "the complete log is kept in the checkout")
        self.assertIn(f"Complete test log: {kept}", printed)
        final = printed.rstrip("\n").splitlines()[-1]
        self.assertEqual(final, f"Kept 4 failure excerpts above in focused's complete log "
                                f"({len(self.log.encode())} bytes). The log is kept at {kept}.")
        self.assertGreater(sum(1 for request in self.requests if "offset" in request), 1)

    def test_frames_are_the_ones_the_build_broker_lifts_into_a_wake(self):
        with self.scheduler(windowed=True):
            printed = self.print_failed()
        frames = printed.split("Failed test diagnostic: ")[1:]
        self.assertEqual(len(frames), 4)
        for frame in frames:
            lines = frame.split("End of failed test diagnostic.")[0].splitlines()
            # The broker keeps a frame only while every line after its first
            # is indented detail or the complete log's location.
            self.assertTrue(all(line.startswith(("    ", "Complete test log: ")) for line in lines[1:]), lines)
            self.assertLess(len(frame.encode()), 8 * 1024)

    def test_a_service_without_windowed_reads_says_which_failures_may_be_missing(self):
        with self.scheduler(windowed=False):
            printed = self.print_failed()
        self.assertIn("Failed test diagnostic: sealed::git_status [focused]", printed)
        final = printed.rstrip("\n").splitlines()[-1]
        self.assertIn("in only the last", final)
        self.assertIn("failures before them are missing", final)
        self.assertNotIn("focused's complete log", final)

    def test_a_tail_that_was_not_cut_short_is_the_complete_log(self):
        self.log = self.log[-100_000:]
        with self.scheduler(windowed=False):
            printed = self.print_failed()
        final = printed.rstrip("\n").splitlines()[-1]
        self.assertIn(f"in focused's complete log ({len(self.log.encode())} bytes)", final)

    def test_a_readable_local_log_is_searched_whole_without_the_service(self):
        log = self.root / "local.log"
        atomic_file.write_bytes(log, self.log.encode())
        with self.scheduler(windowed=False):
            printed = self.print_failed({"id": "focused", "state": "failed", "runner": "local", "log": str(log)})
        for name in self.NAMES:
            self.assertIn(f"Failed test diagnostic: {name} [focused]", printed)
        self.assertIn("focused's complete log", printed)
        self.assertFalse(any("offset" in request for request in self.requests))

    def test_compiler_errors_behind_warnings_are_kept_and_passing_jobs_print_no_excerpts(self):
        self.log = ("warning: unused variable `x`\n  --> src/lib.rs:1:1\n\n" * 20_000
                    + "error[E0425]: cannot find value `missing` in this scope\n --> src/tests.rs:9:5\n\n"
                    + "warning: unused import\n\n" * 300 + "error: could not compile `fixture` (lib test)\n")
        with self.scheduler(windowed=True):
            printed = self.print_failed()
            self.assertIn("Failed test diagnostic: rustc E0425: cannot find value `missing`", printed)
            self.assertIn("src/tests.rs:9:5", printed)
            passed = io.StringIO()
            with redirect_stdout(passed):
                sds._print_job_log({"id": 1, "jobs": [{"id": "focused", "state": "passed", "runner": "buildhost",
                                                       "log": "/remote/x.log"}]}, on_pass_full=True, root=self.root)
        self.assertNotIn("Failed test diagnostic", passed.getvalue())
        self.assertNotIn("failure excerpt", passed.getvalue())

    def test_kept_logs_are_bounded_to_the_newest(self):
        directory = self.root / sds.FAILED_JOB_LOG_DIRECTORY
        directory.mkdir(parents=True)
        for index in range(12):
            old = directory / f"req-{index}-focused.log"
            atomic_file.write_bytes(old, b"old")
            os.utime(old, (1_000 + index, 1_000 + index))
        with self.scheduler(windowed=True):
            self.print_failed()
        kept = sorted(path.name for path in directory.iterdir())
        self.assertEqual(len(kept), sds.FAILED_JOB_LOGS_KEPT)
        self.assertIn("req-2194-focused.log", kept)
        self.assertNotIn("req-0-focused.log", kept)

    def test_focused_gallery_wake_keeps_probe_report_and_standalone_empty_still_fails(self):
        self.log = (
            "     Running unittests src/main.rs (target/release/deps/settings-0)\n"
            "running 1 test\n"
            "test shell::style_gallery::style_gallery_settings ... ok\n"
            "test result: ok. 1 passed; 0 failed; 0 ignored; 0 measured; 400 filtered out; finished in 0.40s\n\n"
            "     Running tests/proxy_https.rs (target/release/deps/proxy_https-1)\n"
            "The Rust job executed no test; every selected test was skipped or the selection was empty.\n"
            "error: test failed, to rerun pass `--test proxy_https`\n\n"
            "Caused by:\n"
            "  process didn't exit successfully: `python3 scripts/rust_test_runtime.py target/release/deps/proxy_https-1 style_gallery` (exit status: 1)\n"
            "error: 1 target failed:\n"
            "    `--test proxy_https`\n"
            "Style gallery: /fixture/.artifacts/style-gallery/probe/index.html (diagnostic only)\n"
            "10 surfaces still draw an Original-only colour under the probe theme; see /fixture/.artifacts/style-gallery/probe/original-colours.txt\n"
            "make: *** [scripts/account.mk:500: style-gallery] Error 1\n"
        )
        with self.scheduler(windowed=True):
            printed = self.print_failed()
        frames = printed.split("Failed test diagnostic: ")[1:]
        self.assertEqual(len(frames), 2, printed)
        self.assertIn("failing make step: [scripts/account.mk:500: style-gallery] Error 1 [focused]", frames[0])
        self.assertIn("/fixture/.artifacts/style-gallery/probe/original-colours.txt", frames[0])
        self.assertIn("empty Rust test selection (no tests executed) [focused]", frames[1])
        self.assertIn("Empty target: --test proxy_https", frames[1])
        for frame in frames:
            lines = frame.split("End of failed test diagnostic.")[0].splitlines()
            self.assertTrue(all(line.startswith(("    ", "Complete test log: ")) for line in lines[1:]), lines)

        # A standalone empty Rust selection through `_cli_run` must still exit
        # nonzero and surface the labelled empty-selection diagnostic.
        standalone_log = (
            "     Running unittests src/lib.rs (target/release/deps/sample-0)\n"
            "The Rust job executed no test; every selected test was skipped or the selection was empty.\n"
            "error: test failed, to rerun pass `--lib`\n\n"
            "Caused by:\n"
            "  process didn't exit successfully: `python3 scripts/rust_test_runtime.py target/release/deps/sample-0 missing_test` (exit status: 1)\n"
        )
        self.log = standalone_log
        args = mock.MagicMock(
            command=["./scripts/cargo.sh", "test", "--", "missing_test"],
            shell_command=None,
            root=self.root,
            commit=None,
            dirty=True,
            clean=False,
            env=[],
            pass_env=[],
            export=[],
            export_dir=None,
            export_result=[],
            export_evidence=False,
            diagnostic_inputs=None,
            priority=None,
            kind="focused",
            label="focused",
            local_only=False,
            memory_mib=None,
            time_limit_seconds=None,
            cache=None,
            queue=None,
            print_log=True,
        )
        failed_outcome = sds.WaitOutcome(request_id=2195, state="failed", verdict={"state": "failed"}, failed_exits={"focused": 101})
        final_status = {"id": 2195, "jobs": [{"id": "focused", "state": "failed", "runner": "buildhost", "log": "/remote/empty.log"}]}
        out = io.StringIO()
        with self.scheduler(windowed=True), \
                mock.patch.object(sds, "inside_scheduler_job", return_value=False), \
                mock.patch.dict(os.environ, {sds.PLACED_ENV: ""}, clear=False), \
                mock.patch.object(sds, "run_adhoc", return_value={"id": 2195}), \
                mock.patch.object(sds, "follow_wait", return_value=failed_outcome), \
                mock.patch.object(sds, "status", return_value=final_status), \
                mock.patch.object(sds, "fetch_failed_vm_artifacts"), \
                redirect_stdout(out):
            code = sds._cli_run(args)
        self.assertEqual(code, 101, "standalone empty selection must still fail")
        self.assertIn("Failed test diagnostic: empty Rust test selection (no tests executed) [focused]", out.getvalue())
        self.assertIn("Empty target: --lib", out.getvalue())


class GateCompleteLogTests(unittest.TestCase):
    """Failed gate/Flake Gate jobs and large passed focused runs keep their
    complete logs via SDScheduler's windowed `read-log` (`read_log_range`) and
    never mislabel a truncated tail as complete."""

    @staticmethod
    def _windowed_scheduler(data: bytes, *, windowed: bool, requests: list[dict]):
        def send_request(payload, **_kwargs):
            requests.append(dict(payload))
            if payload.get("command") != "read-log":
                raise AssertionError(f"unexpected command {payload!r}")
            limit = min(int(payload.get("max_bytes", 256 * 1024)), 512 * 1024)
            if windowed and "offset" in payload:
                offset = min(int(payload["offset"]), len(data))
                window = data[offset:offset + limit]
                if offset + len(window) < len(data) and b"\n" in window:
                    window = window[: window.rindex(b"\n") + 1]
                return {
                    "done": True,
                    "available": True,
                    "text": window.decode("utf-8", errors="replace"),
                    "offset": offset,
                    "next_offset": offset + len(window),
                    "size": len(data),
                }
            if "offset" in payload:
                return {
                    "done": True,
                    "available": False,
                    "text": "",
                    "unavailable_reason": "the complete job log is unavailable",
                }
            return {
                "done": True,
                "available": True,
                "text": data[-limit:].decode("utf-8", errors="replace"),
                "truncated": len(data) > limit,
            }

        return mock.patch.object(sds, "send_request", side_effect=send_request)

    def test_failed_gate_job_keeps_complete_log_over_512k_and_cargo_caused_by_lines(self) -> None:
        root = temp_dir(self).resolve()
        noise = "".join(f"compiling unit {index:05d}: {'w' * 72}\n" for index in range(7500))
        full_log = (
            "FIRST-DIAGNOSTIC-LINE: build started\n"
            + noise
            + "error: could not parse/generate dep info at: /mnt/sds/worktree/target/example.d\n"
            + "\n"
            + "Caused by:\n"
            + "  final cause: dep-info file truncated during write\n"
        )
        raw = full_log.encode("utf-8")
        self.assertGreater(len(raw), 512 * 1024)

        entry = {
            "id": "build-demo",
            "state": "failed",
            "runner": "buildhost",
            "log": "/remote/hidden/build-demo.log",
            "local_log": "/hidden/state/remote-logs/req-88-build-demo.log",
        }
        requests: list[dict] = []
        said: list[str] = []
        with self._windowed_scheduler(raw, windowed=True, requests=requests):
            log_path, host_lines = test_job_gate._emit_gate_failure_diagnostics(
                root,
                "build-demo",
                "build-demo",
                req_id=88,
                entry=entry,
                log_tail_text="short tail",
                dest_dir=None,
                say=said.append,
            )
            records = root / "records"
            copied = test_job_gate._copy_job_log(entry, records, "build-demo", req_id=88, root=root)

        self.assertEqual(host_lines, [])
        self.assertIsNotNone(log_path)
        assert log_path is not None
        self.assertEqual(log_path.read_bytes(), raw)
        self.assertIsNotNone(copied)
        assert copied is not None
        self.assertEqual(copied.read_bytes(), raw)
        joined = "\n".join(said)
        self.assertIn(f"The complete log of build-demo is {log_path}.", joined)
        self.assertIn("Failed test diagnostic: error: could not parse/generate dep info", joined)
        self.assertIn("Caused by:", joined)
        self.assertIn("final cause: dep-info file truncated during write", joined)
        self.assertGreater(sum(1 for req in requests if "offset" in req), 2)

    def test_failed_gate_job_keeps_early_panic_before_trailing_noise_over_512k(self) -> None:
        root = temp_dir(self).resolve()
        trailing_noise = "".join(f"guardian usage line {index:05d}: {'u' * 72}\n" for index in range(8000))
        full_log = (
            "running 1 test\n"
            "test frontend::tests::hung_case ... FAILED\n\n"
            "failures:\n\n"
            "---- frontend::tests::hung_case stdout ----\n"
            "thread 'frontend::tests::hung_case' panicked at crates/seeddesk-mutator/src/fixture.rs:42:9:\n"
            "hung waiting for kept badge step\n"
            + trailing_noise
            + "\nfailures:\n    frontend::tests::hung_case\n\ntest result: FAILED. 0 passed; 1 failed\n"
        )
        raw = full_log.encode("utf-8")
        self.assertGreater(len(raw), 512 * 1024)

        entry = {
            "id": "tests-mutator-frontend",
            "state": "failed",
            "runner": "buildhost",
            "log": "/remote/hidden/frontend.log",
        }
        requests: list[dict] = []
        said: list[str] = []
        with self._windowed_scheduler(raw, windowed=True, requests=requests):
            log_path, _ = test_job_gate._emit_gate_failure_diagnostics(
                root,
                "tests-mutator-frontend",
                "tests-mutator-frontend",
                req_id=91,
                entry=entry,
                log_tail_text=None,
                dest_dir=None,
                say=said.append,
            )

        self.assertIsNotNone(log_path)
        assert log_path is not None
        self.assertEqual(log_path.read_bytes(), raw)
        joined = "\n".join(said)
        self.assertIn("Failed test diagnostic: frontend::tests::hung_case [tests-mutator-frontend]", joined)
        self.assertIn("hung waiting for kept badge step", joined)

    def test_failed_gate_job_without_windowed_reads_reports_partial_log_honestly(self) -> None:
        root = temp_dir(self).resolve()
        full_log = "EARLY-HEADER\n" + ("noise line " + "n" * 80 + "\n") * 8000 + "final error line\n"
        raw = full_log.encode("utf-8")
        entry = {
            "id": "tests-demo",
            "state": "failed",
            "runner": "buildhost",
            "log": "/remote/hidden/demo.log",
        }
        requests: list[dict] = []
        said: list[str] = []
        with self._windowed_scheduler(raw, windowed=False, requests=requests):
            log_path, _ = test_job_gate._emit_gate_failure_diagnostics(
                root,
                "tests-demo",
                "tests-demo",
                req_id=92,
                entry=entry,
                log_tail_text=None,
                dest_dir=None,
                say=said.append,
            )

        self.assertIsNotNone(log_path)
        joined = "\n".join(said)
        self.assertNotIn("The complete log of tests-demo is", joined)
        self.assertIn("Only the last", joined)
        self.assertIn("earlier output is missing.", joined)

    def test_truncated_local_mirror_prefers_windowed_complete_log_and_marks_fallback_incomplete(self) -> None:
        root = temp_dir(self).resolve()
        mirror = write_file(root / "mirror.log", "MIRROR-TAIL-ONLY\nfinal error\n")
        full_raw = ("COMPLETE-FROM-RUNNER\n" + "x" * 1024 + "\nfinal error\n").encode("utf-8")
        entry = {
            "id": "tests-huge",
            "state": "failed",
            "runner": "buildhost",
            "log": "/remote/hidden/huge.log",
            "local_log": str(mirror),
            "local_log_truncated": True,
        }
        requests: list[dict] = []
        with self._windowed_scheduler(full_raw, windowed=True, requests=requests):
            result = sds.read_failed_log_text(root, "tests-huge", req_id=93, entry=entry)
        log_path, _text = result
        self.assertIsNotNone(log_path)
        assert log_path is not None
        self.assertEqual(log_path.read_bytes(), full_raw)
        self.assertTrue(result.kept.complete)

        requests_fallback: list[dict] = []
        with self._windowed_scheduler(full_raw, windowed=False, requests=requests_fallback):
            fallback = sds.read_failed_log_text(root, "tests-huge", req_id=93, entry=entry)
        fb_path, _fb_text = fallback
        self.assertIsNotNone(fb_path)
        assert fb_path is not None
        self.assertIn("MIRROR-TAIL-ONLY", fb_path.read_text(encoding="utf-8"))
        self.assertFalse(fallback.kept.complete)
        line = sds.format_kept_log_line("tests-huge", fb_path, fallback.kept)
        self.assertNotIn("The complete log of", line)
        self.assertIn("earlier output is missing.", line)

    def test_large_passed_focused_run_keeps_complete_log_on_disk_and_prints_tail_with_path(self) -> None:
        root = temp_dir(self).resolve()
        phase1 = "Ran 22 tests in 3.1s\nOK\n"
        phase2 = "".join(f"cargo test output line {index:05d} {'p' * 72}\n" for index in range(7500))
        full_log = phase1 + phase2 + "test result: ok. 26 passed; 0 failed\n"
        raw = full_log.encode("utf-8")
        self.assertGreater(len(raw), sds.PASSED_LOG_INLINE_MAX_BYTES)

        directory = root / sds.FOCUSED_JOB_LOG_DIRECTORY
        directory.mkdir(parents=True)
        for index in range(10):
            old = directory / f"req-{index}-focused.log"
            atomic_file.write_bytes(old, b"old")
            os.utime(old, (1_000 + index, 1_000 + index))

        requests: list[dict] = []
        out = io.StringIO()
        with self._windowed_scheduler(raw, windowed=True, requests=requests), redirect_stdout(out):
            sds._print_job_log(
                {
                    "id": 95,
                    "jobs": [
                        {
                            "id": "focused",
                            "state": "passed",
                            "runner": "buildhost",
                            "log": "/remote/hidden/focused.log",
                        }
                    ],
                },
                on_pass_full=True,
                root=root,
            )

        printed = out.getvalue()
        kept = directory / "req-95-focused.log"
        self.assertEqual(kept.read_bytes(), raw)
        self.assertIn("Ran 22 tests in 3.1s", kept.read_text(encoding="utf-8"))
        self.assertIn("test result: ok. 26 passed; 0 failed", printed)
        self.assertIn(f"The complete log of focused is {kept}.", printed)
        self.assertLess(len(printed.encode("utf-8")), 100 * 1024, "stdout stays bounded to the tail plus path")
        self.assertEqual(len(list(directory.iterdir())), sds.FAILED_JOB_LOGS_KEPT)

    def test_progress_log_streamer_streams_incremental_chunks_during_follow_wait(self) -> None:
        import select
        import socket

        root = temp_dir(self).resolve()
        sock_path = root / "progress.sock"
        chunks = [
            (
                "footage: /usr/bin/python3 -I -B scripts/test_jobs.py\n"
                "Compiling calculator v0.1.0\n"
                "footage: fr"
            ),
            (
                "ame 100 kept, at script line 3 of 9, 12.5 frames/s\n"
                "unrelated line\n"
                "footage: recorded into .artifacts/footage/demo\n"
                "footage: frame 200 kept, at script line 5 of 9"
            ),
            (
                ", 11.2 frames/s\r\n"
                "footage: frame 300 kept, at script line 8 of 9, 10.4 frames/s\n"
            ),
        ]
        log_buf = bytearray()
        stage = 0
        read_requests: list[dict] = []
        emitted: list[str] = []
        emitted_before_finish: list[str] = []
        all_emitted = threading.Event()
        server_errors: list[Exception] = []
        lock = threading.Lock()

        def emit_line(line: str) -> None:
            emitted.append(line)
            if len(emitted) == 3:
                all_emitted.set()

        srv = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        srv.bind(os.fspath(sock_path))
        srv.listen(16)
        stop_r, stop_w = os.pipe2(os.O_NONBLOCK | os.O_CLOEXEC)
        stop_accept = threading.Event()

        def wake_accept() -> None:
            stop_accept.set()
            try:
                os.write(stop_w, b"\0")
            except OSError:
                pass

        def serve_wait(conn: socket.socket) -> None:
            try:
                conn.sendall((json.dumps({"line": "Request 77 is active: 1 running"}) + "\n").encode("utf-8"))
                conn.sendall((json.dumps({
                    "event": "job_started",
                    "job": "footage",
                    "runner": "local",
                    "line": "Starting footage on local",
                }) + "\n").encode("utf-8"))
                if not all_emitted.wait(timeout=10.0):
                    raise AssertionError(f"timed out waiting for streamed progress lines; got {emitted!r}")
                emitted_before_finish.extend(emitted)
                conn.sendall((json.dumps({
                    "event": "job_finished",
                    "job": "footage",
                    "state": "passed",
                    "exit": 0,
                    "runner": "local",
                    "line": "Finished footage (exit 0, 2.0 s)",
                }) + "\n").encode("utf-8"))
                conn.sendall((json.dumps({"done": True, "id": 77, "state": "passed"}) + "\n").encode("utf-8"))
            except Exception as error:
                server_errors.append(error)
            finally:
                wake_accept()
                conn.close()

        def accept_loop() -> None:
            nonlocal stage
            wait_thread: threading.Thread | None = None
            try:
                while not stop_accept.is_set():
                    readable, _, _ = select.select([srv, stop_r], [], [], 10.0)
                    if stop_r in readable or not readable:
                        break
                    conn, _ = srv.accept()
                    data = b""
                    conn.settimeout(5.0)
                    while b"\n" not in data:
                        part = conn.recv(4096)
                        if not part:
                            break
                        data += part
                    if not data:
                        conn.close()
                        continue
                    req = json.loads(data.decode("utf-8"))
                    if req.get("command") == "wait":
                        wait_thread = threading.Thread(target=serve_wait, args=(conn,), daemon=True)
                        wait_thread.start()
                        continue
                    if req.get("command") == "read-log":
                        with lock:
                            read_requests.append(dict(req))
                            if stage < len(chunks):
                                log_buf.extend(chunks[stage].encode("utf-8"))
                                stage += 1
                            offset = min(int(req["offset"]), len(log_buf))
                            limit = int(req["max_bytes"])
                            window = bytes(log_buf[offset:offset + limit])
                            reply = {
                                "done": True,
                                "available": True,
                                "offset": offset,
                                "next_offset": offset + len(window),
                                "size": len(log_buf),
                                "text": window.decode("utf-8", errors="replace"),
                            }
                        conn.sendall((json.dumps(reply) + "\n").encode("utf-8"))
                        conn.close()
                        continue
                    conn.sendall((json.dumps({"done": True, "error": f"unexpected {req!r}"}) + "\n").encode("utf-8"))
                    conn.close()
            except Exception as error:
                server_errors.append(error)
            finally:
                if wait_thread is not None:
                    wait_thread.join(timeout=5.0)
                srv.close()

        thread = threading.Thread(target=accept_loop, daemon=True)
        thread.start()
        streamer = sds._ProgressLogStreamer(
            77,
            "footage",
            "footage: frame ",
            emit=emit_line,
            sock_path=sock_path,
        )
        try:
            outcome = sds.follow_wait(
                77,
                on_event=streamer.on_event,
                on_poll=streamer.poll,
                sock_path=sock_path,
                cancel_on_signal=False,
                poll_interval=0.01,
            )
        finally:
            wake_accept()
            thread.join(timeout=5.0)
            os.close(stop_r)
            os.close(stop_w)

        self.assertEqual(server_errors, [])
        self.assertEqual(outcome.state, "passed")
        expected = [
            "footage: frame 100 kept, at script line 3 of 9, 12.5 frames/s",
            "footage: frame 200 kept, at script line 5 of 9, 11.2 frames/s",
            "footage: frame 300 kept, at script line 8 of 9, 10.4 frames/s",
        ]
        self.assertEqual(emitted_before_finish, expected)
        self.assertEqual(emitted, expected)
        self.assertEqual(streamer.emitted_count, 3)
        self.assertGreaterEqual(len(read_requests), 3)
        offsets = [int(req["offset"]) for req in read_requests]
        self.assertEqual(offsets, sorted(offsets))
        self.assertTrue(all(int(req["max_bytes"]) == sds.STREAM_LOG_WINDOW_BYTES for req in read_requests))

    def test_progress_log_streamer_bounds_windows_and_throttles_remote_polls(self) -> None:
        raw = (
            b"Compiling noise line one\n"
            b"footage: frame 100 kept, at script line 2 of 8, 15.0 frames/s\n"
            b"more unrelated output\n"
            b"footage: frame 200 kept, at script line 6 of 8, 14.5 frames/s\n"
        )
        emitted: list[str] = []
        seen_offsets: list[tuple[int, int]] = []

        def fake_window(_req_id, _job, offset, *, max_bytes, **_kwargs):
            seen_offsets.append((offset, max_bytes))
            window = raw[offset:offset + max_bytes]
            return {
                "available": True,
                "offset": offset,
                "next_offset": offset + len(window),
                "size": len(raw),
                "text": window.decode("utf-8"),
            }

        streamer = sds._ProgressLogStreamer(
            12, "footage", "footage: frame ", emit=emitted.append, window_bytes=24,
        )
        # Before job_started, poll does nothing and never requests cancellation.
        with mock.patch.object(sds, "read_log_window", side_effect=fake_window):
            self.assertFalse(streamer.poll())
            self.assertEqual(seen_offsets, [])
            streamer.on_event({"event": "job_started", "job": "footage", "runner": "buildhost"})
            windows = (len(raw) + 23) // 24
            ticks = 1 + (windows - 1) * sds.STREAM_REMOTE_POLL_STRIDE
            for _ in range(ticks):
                self.assertFalse(streamer.poll())
        self.assertEqual(streamer.offset, len(raw))
        self.assertEqual(emitted, [
            "footage: frame 100 kept, at script line 2 of 8, 15.0 frames/s",
            "footage: frame 200 kept, at script line 6 of 8, 14.5 frames/s",
        ])
        self.assertTrue(all(limit == 24 for _off, limit in seen_offsets))
        # Remote stride means fewer RPCs than poll ticks.
        self.assertEqual(len(seen_offsets), windows)
        self.assertLess(len(seen_offsets), streamer._poll_ticks)
        self.assertEqual([off for off, _ in seen_offsets], sorted(off for off, _ in seen_offsets))

    def test_cli_run_streams_progress_without_duplicate_dump_on_pass_large_fail_or_fallback(self) -> None:
        root = temp_dir(self).resolve()
        parsed = sds.build_parser().parse_args([
            "run", "--root", str(root), "--kind", "check", "--label", "footage",
            "--dirty", "--print-log", "--stream-progress-prefix", "footage: frame ",
            "--export-evidence", "--export-result", ".artifacts/footage/demo",
            "--local-only", "--", "python3", "-B", "scripts/footage.py", "--recording",
        ])
        self.assertEqual(parsed.stream_progress_prefix, "footage: frame ")

        # Empty prefix is rejected cleanly before submitting anything.
        empty_args = sds.build_parser().parse_args([
            "run", "--root", str(root), "--stream-progress-prefix", "", "--", "true",
        ])
        err = io.StringIO()
        with mock.patch.object(sds, "inside_scheduler_job", return_value=False), \
                mock.patch.dict(os.environ, {sds.PLACED_ENV: ""}, clear=False), \
                redirect_stderr(err):
            self.assertEqual(sds._cli_run(empty_args), 2)
        self.assertIn("must not be empty", err.getvalue())

        # 1. Passing inline run: streamed progress appears during follow_wait and is not duplicated on exit,
        #    while trailing unstreamed progress and non-progress summary lines print once after exit.
        full_pass = (
            "footage: /usr/bin/python3 -I -B scripts/test_jobs.py\n"
            "Compiling calculator v0.1.0\n"
            "footage: frame 100 kept, at script line 3 of 9, 12.5 frames/s\n"
            "footage: frame 200 kept, at script line 5 of 9, 11.2 frames/s\n"
            "footage: frame 300 kept, at script line 8 of 9, 10.4 frames/s\n"
            "test compositor::footage::record_script ... ok\n"
            "footage: recorded into .artifacts/footage/demo/take-1\n"
            "footage: take-1: 5.000 s at 60 frames per second, 300 frames, 4.20 MB of video\n"
        )
        split_1 = full_pass.index("200 kept") + len("200")
        split_2 = full_pass.index("footage: frame 300")
        live_raw = bytearray(full_pass[:split_1].encode("utf-8"))
        out = io.StringIO()
        mid_wait_output: list[str] = []

        def fake_follow_pass(req_id, *, on_line=None, on_event=None, on_poll=None, **_kwargs):
            assert on_line is not None and on_event is not None and on_poll is not None
            on_line("Starting footage on local")
            on_event({"event": "job_started", "job": "footage", "runner": "local"})
            self.assertFalse(on_poll())
            live_raw[:] = full_pass[:split_2].encode("utf-8")
            self.assertFalse(on_poll())
            mid_wait_output.append(out.getvalue())
            live_raw[:] = full_pass.encode("utf-8")
            on_line("Finished footage (exit 0, 5.0 s)")
            on_event({"event": "job_finished", "job": "footage", "state": "passed"})
            return sds.WaitOutcome(request_id=req_id, state="passed", verdict={"state": "passed"})

        def dynamic_send(payload, **_kwargs):
            if payload.get("command") != "read-log":
                raise AssertionError(f"unexpected {payload!r}")
            offset = min(int(payload.get("offset", 0)), len(live_raw))
            limit = int(payload.get("max_bytes", sds.LOG_WINDOW_BYTES))
            window = bytes(live_raw[offset:offset + limit])
            return {
                "done": True,
                "available": True,
                "offset": offset,
                "next_offset": offset + len(window),
                "size": len(live_raw),
                "text": window.decode("utf-8", errors="replace"),
            }

        run_args = sds.build_parser().parse_args([
            "run", "--root", str(root), "--label", "footage", "--print-log",
            "--stream-progress-prefix", "footage: frame ", "--", "echo", "record",
        ])
        pass_status = {"id": 301, "jobs": [{"id": "footage", "state": "passed", "runner": "local", "log": "/hidden/f.log"}]}
        with mock.patch.object(sds, "inside_scheduler_job", return_value=False), \
                mock.patch.dict(os.environ, {sds.PLACED_ENV: ""}, clear=False), \
                mock.patch.object(sds, "run_adhoc", return_value={"id": 301}), \
                mock.patch.object(sds, "follow_wait", side_effect=fake_follow_pass), \
                mock.patch.object(sds, "status", return_value=pass_status), \
                mock.patch.object(sds, "send_request", side_effect=dynamic_send), \
                redirect_stdout(out):
            self.assertEqual(sds._cli_run(run_args), 0)

        self.assertIn("footage: frame 100 kept, at script line 3 of 9, 12.5 frames/s", mid_wait_output[0])
        self.assertIn("footage: frame 200 kept, at script line 5 of 9, 11.2 frames/s", mid_wait_output[0])
        self.assertNotIn("Compiling calculator", mid_wait_output[0])
        self.assertNotIn("footage: recorded into", mid_wait_output[0])
        final_text = out.getvalue()
        self.assertEqual(final_text.count("footage: frame 100 kept, at script line 3 of 9, 12.5 frames/s"), 1)
        self.assertEqual(final_text.count("footage: frame 200 kept, at script line 5 of 9, 11.2 frames/s"), 1)
        self.assertEqual(final_text.count("footage: frame 300 kept, at script line 8 of 9, 10.4 frames/s"), 1)
        self.assertIn("Compiling calculator v0.1.0", final_text)
        self.assertIn("footage: take-1: 5.000 s at 60 frames per second, 300 frames, 4.20 MB of video", final_text)

        # 2. Failed run: streamed progress is not duplicated in exit tail, complete raw log is preserved,
        #    and failure diagnostics are printed cleanly.
        fail_log = (
            "running 1 test\n"
            "footage: frame 100 kept, at script line 3 of 9, 12.5 frames/s\n"
            "footage: frame 200 kept, at script line 6 of 9, 0.1 frames/s\n"
            "thread 'compositor::footage::record_script' panicked at src/compositor/footage/player.rs:99:5:\n"
            "line 7: timed out waiting for window\n"
            "test compositor::footage::record_script ... FAILED\n"
        )
        fail_split = fail_log.index("footage: frame 200")
        fail_live = bytearray(fail_log[:fail_split].encode("utf-8"))
        fail_out = io.StringIO()

        def fake_follow_fail(req_id, *, on_line=None, on_event=None, on_poll=None, **_kwargs):
            assert on_line is not None and on_event is not None and on_poll is not None
            on_line("Starting footage on local")
            on_event({"event": "job_started", "job": "footage", "runner": "local"})
            self.assertFalse(on_poll())
            fail_live[:] = fail_log.encode("utf-8")
            on_line("Failed footage (exit 101, 60.0 s)")
            on_event({"event": "job_finished", "job": "footage", "state": "failed"})
            return sds.WaitOutcome(
                request_id=req_id, state="failed", verdict={"state": "failed"}, failed_exits={"footage": 101},
            )

        def fail_send(payload, **_kwargs):
            if payload.get("command") != "read-log":
                raise AssertionError(f"unexpected {payload!r}")
            if "offset" in payload:
                offset = min(int(payload["offset"]), len(fail_live))
                limit = int(payload.get("max_bytes", sds.LOG_WINDOW_BYTES))
                window = bytes(fail_live[offset:offset + limit])
                return {
                    "done": True,
                    "available": True,
                    "offset": offset,
                    "next_offset": offset + len(window),
                    "size": len(fail_live),
                    "text": window.decode("utf-8", errors="replace"),
                }
            return {"done": True, "available": True, "text": fail_live.decode("utf-8"), "truncated": False}

        fail_status = {"id": 302, "jobs": [{"id": "footage", "state": "failed", "runner": "local", "log": "/hidden/fail.log"}]}
        with mock.patch.object(sds, "inside_scheduler_job", return_value=False), \
                mock.patch.dict(os.environ, {sds.PLACED_ENV: ""}, clear=False), \
                mock.patch.object(sds, "run_adhoc", return_value={"id": 302}), \
                mock.patch.object(sds, "follow_wait", side_effect=fake_follow_fail), \
                mock.patch.object(sds, "status", return_value=fail_status), \
                mock.patch.object(sds, "send_request", side_effect=fail_send), \
                mock.patch.object(sds, "fetch_failed_vm_artifacts"), \
                redirect_stdout(fail_out):
            self.assertEqual(sds._cli_run(run_args), 101)

        fail_text = fail_out.getvalue()
        self.assertEqual(fail_text.count("footage: frame 100 kept, at script line 3 of 9, 12.5 frames/s"), 1)
        self.assertEqual(fail_text.count("footage: frame 200 kept, at script line 6 of 9, 0.1 frames/s"), 1)
        self.assertIn("line 7: timed out waiting for window", fail_text)
        kept_fail = root / sds.FAILED_JOB_LOG_DIRECTORY / "req-302-footage.log"
        self.assertEqual(kept_fail.read_text(encoding="utf-8"), fail_log)

        # 3. Large passed log (> 512 KiB): complete raw log is kept on disk unmodified while stdout tail
        #    avoids duplicating streamed progress lines.
        big_padding = "".join(f"compiler diagnostic line {index:05d} {'q' * 72}\n" for index in range(7500))
        big_log = (
            big_padding
            + "footage: frame 100 kept, at script line 4 of 9, 9.0 frames/s\n"
            + "footage: frame 200 kept, at script line 8 of 9, 8.5 frames/s\n"
            + "footage: take-1: 3.333 s at 60 frames per second, 200 frames, 3.00 MB of video\n"
        )
        big_raw = big_log.encode("utf-8")
        self.assertGreater(len(big_raw), sds.PASSED_LOG_INLINE_MAX_BYTES)
        big_streamer = sds._ProgressLogStreamer(303, "footage", "footage: frame ", emit=lambda _line: None)
        big_streamer.emitted_count = 1
        big_streamer.recent_emitted.append("footage: frame 100 kept, at script line 4 of 9, 9.0 frames/s")
        big_out = io.StringIO()
        big_reqs: list[dict] = []
        with self._windowed_scheduler(big_raw, windowed=True, requests=big_reqs), redirect_stdout(big_out):
            sds._print_job_log(
                {"id": 303, "jobs": [{"id": "footage", "state": "passed", "runner": "local", "log": "/hidden/big.log"}]},
                on_pass_full=True,
                root=root,
                streamed_progress=big_streamer,
            )
        kept_big = root / sds.FOCUSED_JOB_LOG_DIRECTORY / "req-303-footage.log"
        self.assertEqual(kept_big.read_bytes(), big_raw)
        self.assertNotIn("footage: frame 100 kept", big_out.getvalue())
        self.assertIn("footage: frame 200 kept, at script line 8 of 9, 8.5 frames/s", big_out.getvalue())
        self.assertIn(f"The complete log of footage is {kept_big}.", big_out.getvalue())

        # 4. Fallback when read_log_range is unavailable: poll stays silent and exit prints full log once.
        fb_out = io.StringIO()
        fb_reqs: list[dict] = []

        def fake_follow_fb(req_id, *, on_line=None, on_event=None, on_poll=None, **_kwargs):
            assert on_line is not None and on_event is not None and on_poll is not None
            on_event({"event": "job_started", "job": "footage", "runner": "local"})
            self.assertFalse(on_poll())
            return sds.WaitOutcome(request_id=req_id, state="passed", verdict={"state": "passed"})

        with self._windowed_scheduler(full_pass.encode("utf-8"), windowed=False, requests=fb_reqs), \
                mock.patch.object(sds, "inside_scheduler_job", return_value=False), \
                mock.patch.dict(os.environ, {sds.PLACED_ENV: ""}, clear=False), \
                mock.patch.object(sds, "run_adhoc", return_value={"id": 304}), \
                mock.patch.object(sds, "follow_wait", side_effect=fake_follow_fb), \
                mock.patch.object(sds, "status", return_value={
                    "id": 304,
                    "jobs": [{"id": "footage", "state": "passed", "runner": "local", "log": "/hidden/fb.log"}],
                }), \
                redirect_stdout(fb_out):
            self.assertEqual(sds._cli_run(run_args), 0)
        self.assertIn("footage: frame 100 kept, at script line 3 of 9, 12.5 frames/s", fb_out.getvalue())
        self.assertIn("footage: take-1: 5.000 s at 60 frames per second, 300 frames, 4.20 MB of video", fb_out.getvalue())

        # 5. Without --print-log, trailing progress lines are still drained on pass without dumping unrelated log lines.
        no_log_args = sds.build_parser().parse_args([
            "run", "--root", str(root), "--label", "footage",
            "--stream-progress-prefix", "footage: frame ", "--", "echo", "record",
        ])
        live_raw[:] = full_pass[:split_2].encode("utf-8")
        no_log_out = io.StringIO()

        def fake_follow_nolog(req_id, *, on_line=None, on_event=None, on_poll=None, **_kwargs):
            assert on_event is not None and on_poll is not None
            on_event({"event": "job_started", "job": "footage", "runner": "local"})
            self.assertFalse(on_poll())
            live_raw[:] = full_pass.encode("utf-8")
            on_event({"event": "job_finished", "job": "footage", "state": "passed"})
            return sds.WaitOutcome(request_id=req_id, state="passed", verdict={"state": "passed"})

        with mock.patch.object(sds, "inside_scheduler_job", return_value=False), \
                mock.patch.dict(os.environ, {sds.PLACED_ENV: ""}, clear=False), \
                mock.patch.object(sds, "run_adhoc", return_value={"id": 305}), \
                mock.patch.object(sds, "follow_wait", side_effect=fake_follow_nolog), \
                mock.patch.object(sds, "status", return_value={"id": 305, "jobs": []}), \
                mock.patch.object(sds, "send_request", side_effect=dynamic_send), \
                redirect_stdout(no_log_out):
            self.assertEqual(sds._cli_run(no_log_args), 0)
        self.assertEqual(no_log_out.getvalue().splitlines(), [
            "footage: frame 100 kept, at script line 3 of 9, 12.5 frames/s",
            "footage: frame 200 kept, at script line 5 of 9, 11.2 frames/s",
            "footage: frame 300 kept, at script line 8 of 9, 10.4 frames/s",
        ])


class KeepGoingTests(GateTestCase):
    def diagnostic(self, checkout, **kwargs):
        self.records = self.directory / "release records"
        return self.gate(checkout, full_repository=True, keep_going=True,
                         records_directory=self.records, **kwargs)

    def expect_diagnostic(self, checkout, expected: int = 0, **kwargs) -> list[str]:
        status, lines = self.diagnostic(checkout, **kwargs)
        self.assertEqual(status, expected, lines)
        return lines

    def summary(self):
        return read_json(self.records / "summary.json")

    def test_pool_join_refusal_and_escaping_exception_keep_summaries(self):
        checkout = self.checkout([job("check", "true")], {"a.txt": ["check"]})
        with mock.patch.object(sds, "submit", side_effect=sds.SchedulerError("fixture refusal")):
            status, _ = self.diagnostic(checkout)
        self.assertEqual(status, 2)
        self.assertEqual(self.summary()["jobs"][0]["state"], "not-run")
        self.assertIn("fixture refusal", self.summary()["jobs"][0]["reason"])
        self.records = self.directory / "exception records"
        with mock.patch.object(sds, "follow_wait", side_effect=RuntimeError("fixture exception")):
            with self.assertRaisesRegex(RuntimeError, "fixture exception"):
                self.gate(checkout, full_repository=True, keep_going=True, records_directory=self.records)
        self.assertEqual(self.summary()["exit_status"], 2)
        self.assertEqual(self.summary()["jobs"][0]["state"], "not-run")

    def test_a_recording_sweep_runs_every_job_and_records_what_passed_for_later_gates(self):
        checkout = self.checkout([job("passes", record("passes")), job("fails", "exit 3"), _build_job("build")],
                                 {"a.txt": ["passes", "fails", "build"]})
        status, lines = self.diagnostic(checkout, record_proofs=True)
        self.assertNotEqual(status, 0, lines)
        # What passed: a failure proves nothing, and a build's pass proves its
        # key here as in any gate (SDScheduler records both).
        self.assertEqual(self.proofs(), ["build", "passes"], lines)
        # It reads none: a second sweep runs the proven job again.
        self.records = self.directory / "second records"
        self.gate(checkout, full_repository=True, keep_going=True, records_directory=self.records,
                  record_proofs=True)
        self.assertEqual(self.ran().count("passes"), 2)
        # An ordinary gate at the same commit finds that proof under its own key.
        with mock.patch.dict(os.environ, {STORE_ENVIRONMENT: os.fspath(self.store_directory)}):
            plan = test_job_gate.plan_gate(checkout.root, full_repository=False,
                                           store=self.store_directory, failed=())
        pending = [item.id for item in plan.jobs]
        self.assertNotIn("passes", pending)
        self.assertIn("fails", pending)

    def test_two_independent_failures_leave_a_readable_summary_below_the_checkout(self):
        checkout = self.checkout([job("fails-a", "echo broke-a; exit 3"), job("fails-b", "echo broke-b; exit 4"),
                                  job("passes", record("passes"))], {"a.txt": ["fails-a", "fails-b", "passes"]})
        status, lines = self.gate(checkout, full_repository=True, keep_going=True)
        self.assertEqual(status, test_job_gate.FAILURE_STATUS, lines)
        [summary] = (checkout.root / ".artifacts/test-jobs/full-repository").glob("*/summary.json")
        self.assertIn(f"The Full Repository summary is {summary}. This diagnostic accepts nothing.", lines)
        jobs = {item["job"]: item for item in read_json(summary)["jobs"]}
        self.assertEqual({name: item["state"] for name, item in jobs.items()},
                         {"fails-a": "failed", "fails-b": "failed", "passes": "passed"})
        for name, said in (("fails-a", "broke-a"), ("fails-b", "broke-b")):
            folder = Path(jobs[name]["record_directory"])
            self.assertTrue(folder.is_relative_to(summary.parent), folder)
            self.assertIn(said, (folder / "output.log").read_text())

    def test_a_keep_going_run_records_no_proof_unless_asked(self):
        checkout = self.checkout([job("passes", "true")], {"a.txt": ["passes"]})
        self.expect_diagnostic(checkout, 0)
        self.assertEqual(self.proofs(), [])
        self.expect_gate(checkout, test_job_gate.ERROR_STATUS, full_repository=True, record_proofs=True)

    def test_stopped_release_admission_ends_cleanly_with_a_cancelled_summary(self):
        checkout = self.checkout([job("check", "true")], {"a.txt": ["check"]})
        with mock.patch.object(sds, "follow_wait", return_value=sds.WaitOutcome(1, "cancelled")):
            self.expect_diagnostic(checkout, 130)
        self.assertEqual(self.summary()["state"], "cancelled")
        self.assertEqual(self.summary()["jobs"][0]["state"], "not-run")

    def test_plain_full_repository_never_keys_checked_build_reuse_and_dirty_keep_going_is_refused(self):
        checkout = self.checkout([_build_job("build", "true")], {"a.txt": ["build"]})
        plan = test_job_gate.plan_gate(checkout.root, full_repository=True, store=None, failed=())
        self.assertFalse(plan.keys)
        atomic_file.write_text(checkout.root / "a.txt", "dirty source")
        plan = test_job_gate.plan_gate(checkout.root, full_repository=True, keep_going=True, store=None, failed=())
        self.assertFalse(plan.keys)
        self.assertNotEqual(self.diagnostic(checkout)[0], 0)

    def test_vm_choice_and_replayed_case_results_cross_the_job_runner(self):
        program = """import json, os, sys
sys.path.insert(0, %r)
import job_trace
node=job_trace.start('case', kind='vm', check='vm:desktop:case')
job_trace.finish(node, True, 'passed')
output=os.environ['SEEDDESK_JOB_OUTPUT_DIRECTORY']
assert os.environ.get('SEEDDESK_VM_CASE_CHAIN_KEEP_GOING') == '1'
assert os.environ.get('SEEDDESK_VM_RETAIN_FAILURES') == '1'
with open(output+'/vm-case-chain.json','w') as f:
    json.dump({'schema':1,'outcomes':[{'case':'case','segment':1,'outcome':'passed','seconds':1.5},
                                    {'case':'case','segment':2,'outcome':'passed','seconds':2.5}]},f)
""" % os.fspath(SCRIPTS)
        non_vm = """import os
for name in ('VM_KEEP_GOING', 'SEEDDESK_VM_CASE_CHAIN_KEEP_GOING', 'SEEDDESK_VM_RETAIN_FAILURES'):
    assert name not in os.environ, (name, os.environ.get(name))
"""
        unit_program = non_vm + """import sys
sys.path.insert(0, %r)
import job_trace
node = job_trace.start('unit_case', kind='tests', check='harness:unit_case')
job_trace.finish(node, True, 'passed')
""" % os.fspath(SCRIPTS)
        checkout = self.checkout([
            _build_job("build", "python3 -c " + shlex.quote(non_vm)),
            job("unit", "python3 -c " + shlex.quote(unit_program), kind="tests", depends_on=["build"]),
            job("vm", "python3 -c " + shlex.quote(program), kind="vm", depends_on=["build"]),
        ], {"a.txt": ["build", "unit", "vm"]})
        self.expect_diagnostic(checkout, 0, vm_keep_going=True)
        submission = self.scheduler.submissions[-1]
        self.assertEqual(submission["extra_env"], {})
        by_job = {spec["job"]: spec for spec in submission["job_specs"]}
        self.assertEqual(set(by_job), {"unit", "vm"})
        self.assertNotIn("env", by_job["unit"])
        self.assertEqual(by_job["vm"]["env"], {
            "SEEDDESK_VM_CASE_CHAIN_KEEP_GOING": "1",
            "SEEDDESK_VM_RETAIN_FAILURES": "1",
        })
        result = next(item for item in self.summary()["jobs"] if item["job"] == "vm")
        self.assertEqual([case["seconds"] for case in result["vm_cases"]], [1.5, 2.5])
        self.assertEqual(result["vm_cases"], result["attempts"][0]["vm_cases"])

    def test_skipped_and_host_outcomes_count_in_queue_and_check_history(self):
        import check_observation
        collector = check_observation.Collector()
        for state in ("skipped", "host-unavailable"):
            collector._job_planned({"job": state, "kind": "check", "reasons": []})
            collector._job_moved({"job": state, "outcome": state}, "job_finished")
            self.assertEqual(collector.jobs[state]["outcome"], state)

    def test_job_counts_keeps_skipped_jobs_in_pending_total(self):
        jobs = (
            [SimpleNamespace(state="passed") for _ in range(89)]
            + [SimpleNamespace(state="failed")]
            + [SimpleNamespace(state="skipped") for _ in range(256)]
        )
        plan = SimpleNamespace(jobs=jobs, proven=[object()] * 24)
        self.assertEqual(
            test_job_gate._job_counts(plan),
            {"pending": 256, "running": 0, "passed": 89, "proven": 24, "failed": 1},
        )

    def test_independent_jobs_start_after_failure_and_default_still_stops(self):
        checkout = self.checkout([job("broken", "exit 9"), job("independent", record("independent"))],
                                 {"a.txt": ["broken", "independent"]})
        self.expect_diagnostic(checkout, 1)
        self.assertEqual(self.ran(), ["independent"])
        self.assertEqual({j["job"]: j["state"] for j in self.summary()["jobs"]},
                         {"broken": "failed", "independent": "passed"})
        self.assertEqual(self.proofs(), [])

    def test_transitive_dependents_are_skipped_naming_the_failed_job(self):
        checkout = self.checkout([
            _build_job("broken-build", "exit 7"),
            job("child", record("child"), depends_on=["broken-build"]),
            job("grandchild", record("grandchild"), depends_on=["child"]),
            job("independent", record("independent")),
        ], {"a.txt": ["broken-build", "child", "grandchild", "independent"]})
        self.expect_diagnostic(checkout, 1)
        self.assertEqual(self.ran(), ["independent"])
        jobs = {j["job"]: j for j in self.summary()["jobs"]}
        for name, parent in (("child", "broken-build"), ("grandchild", "child")):
            skipped = jobs[name]
            self.assertEqual(skipped["state"], "skipped")
            self.assertEqual(skipped["blocked_by"], parent)
            self.assertEqual(skipped["failed_dependency"], "broken-build")
            self.assertIn("skipped because broken-build failed", skipped["reason"])
            self.assertIsNone(skipped["exit_status"])
            self.assertIsNone(skipped["run_record"])
            self.assertEqual(skipped["attempts"], [])

    def app_failure_checkout(self, *, shared_failure=False, fault_mutator=False):
        failures = {"notepad": "build-app-notepad", "reader": "build-app-reader"}
        # Fake composition and a fake VM executor: no build, guest or real
        # acceptance gate. Real runner processes must carry the explicit map.
        environment_check = (
            "import json,os; assert json.loads(os.environ['SEEDDESK_VM_FAILED_APP_BUILDS']) == " + repr(failures)
        )
        compose = "python3 -B -c " + shlex.quote(environment_check) + " && " + record("compose")
        # The fault composition publishes what VM runs stage, so it carries
        # the same map: its stand-ins have no stamping slots either.
        compose_fault = "python3 -B -c " + shlex.quote(environment_check) + " && " + record("compose-fault")
        program = "\n".join([
            "import sys,os,json; from pathlib import Path",
            "sys.path[:0] = " + repr([os.fspath(SCRIPTS), os.fspath(ROOT / "tests/vm")]),
            "from vm_acceptance.case_chain import VmCaseChain",
            "from vm_acceptance.scenario_graph import VmCase,VmScenarioGraph",
            "graph = VmScenarioGraph('desktop', (VmCase('needs-app', lambda g: None, applications=('notepad',)), VmCase('independent', lambda g: None, applications=())))",
            "chain = VmCaseChain(graph, graph.plan(), Path(os.environ['SEEDDESK_JOB_OUTPUT_DIRECTORY']) / 'vm-case-chain.json')",
            "def execute(segment):",
            "    graph.execute(object(), segment.plan, case_outcome=segment.observe)",
            "    return 0",
            "sys.exit(chain.run(execute, host_unavailable=lambda: None))",
        ])
        jobs = [_build_job("build-app-notepad", "exit 7"),
                _build_job("build-app-reader", "exit 8"),
                _build_job("shared", "exit 9" if shared_failure else "true"),
                _build_job("build-runtime", compose, depends_on=["build-app-notepad", "build-app-reader", "shared"]),
                _build_job("build-runtime-fault", compose_fault, depends_on=["build-runtime"]),
                job("vm-fixture", "python3 -B -c " + shlex.quote(program), kind="vm",
                    depends_on=["build-runtime-fault"])]
        if fault_mutator:
            jobs.insert(-1, _build_job("build-runtime-fault-mutator", compose_fault + " && " + record("mutator-fault"),
                                       depends_on=["build-runtime-fault"]))
            jobs[-1]['depends_on'] = ["build-runtime-fault-mutator"]
        return self.checkout(jobs, {"a.txt": [j['id'] for j in jobs]})

    def test_app_failures_reach_the_complete_fault_mutator_composition(self):
        self.expect_diagnostic(self.app_failure_checkout(fault_mutator=True), 1, vm_keep_going=True)
        jobs = {j['job']: j for j in self.summary()['jobs']}
        self.assertEqual(jobs['build-runtime-fault-mutator']['state'], 'passed')
        self.assertEqual(jobs['vm-fixture']['state'], 'passed')
        self.assertIn('mutator-fault', self.ran())

    def test_app_failures_compose_and_run_unaffected_vm_cases_without_proofs(self):
        checkout = self.app_failure_checkout()
        with mock.patch.object(sds, "proof_status", side_effect=AssertionError("read proof")):
            self.expect_diagnostic(checkout, 1, vm_keep_going=True)
        jobs = {j["job"]: j for j in self.summary()["jobs"]}
        self.assertEqual(jobs["build-runtime"]["state"], "passed")
        self.assertEqual(jobs["build-runtime-fault"]["state"], "passed")
        self.assertEqual(jobs["vm-fixture"]["state"], "passed")
        self.assertEqual(self.ran(), ["compose", "compose-fault"])
        cases = jobs["vm-fixture"]["vm_cases"]
        self.assertEqual([(c['case'], c['outcome']) for c in cases],
                         [('needs-app', 'dependency-skipped'), ('independent', 'passed')])
        self.assertEqual(cases[0]['failed_builds'], ['build-app-notepad'])
        self.assertIn('build-app-notepad failed', cases[0]['reason'])
        self.assertEqual(self.proofs(), [])

    def test_shared_runtime_failure_still_blocks_composition_even_after_app_failure(self):
        self.expect_diagnostic(self.app_failure_checkout(shared_failure=True), 1, vm_keep_going=True)
        jobs = {j["job"]: j for j in self.summary()["jobs"]}
        self.assertEqual(jobs["build-runtime"]["state"], "skipped")
        self.assertEqual(jobs["build-runtime"]["failed_dependency"], "shared")
        self.assertEqual(jobs["vm-fixture"]["state"], "skipped")
        self.assertEqual(self.ran(), [])

    def test_app_failure_without_vm_keep_going_keeps_dependency_skips(self):
        self.expect_diagnostic(self.app_failure_checkout(), 1)
        jobs = {j["job"]: j for j in self.summary()["jobs"]}
        self.assertEqual(jobs["build-runtime"]["state"], "skipped")
        self.assertEqual(jobs["vm-fixture"]["state"], "skipped")
        self.assertEqual(self.ran(), [])

    def test_reserved_status_78_ends_admission_without_a_candidate_failure(self):
        checkout = self.checkout([job("host", "exit 78"), job("later", record("later"), depends_on=["host"])],
                                 {"a.txt": ["host", "later"]})
        lines = self.expect_diagnostic(checkout, 78)
        self.assertFalse(any(line.startswith("FAILED:") for line in lines), lines)
        document = self.summary()
        self.assertEqual(document["state"], "host-unavailable")
        jobs = {j["job"]: j for j in document["jobs"]}
        self.assertEqual(jobs["host"]["state"], "host-unavailable")
        self.assertEqual(jobs["host"]["exit_status"], 78)
        self.assertEqual(self.ran(), [])

    def test_summary_keeps_checks_timings_paths_and_no_proof_access(self):
        program = "import sys; sys.path.insert(0, " + repr(os.fspath(SCRIPTS)) + "); import job_trace; " \
                  "node=job_trace.start('fixture test', kind='tests', check='harness:fixture.test'); " \
                  "job_trace.finish(node, True, 'passed')"
        checkout = self.checkout([job("tests", "python3 -B -c " + shlex.quote(program), kind="tests")], {"a.txt": ["tests"]})
        with mock.patch.object(sds, "proof_status", side_effect=AssertionError("read proof")):
            self.expect_diagnostic(checkout, 0)
        summary = self.summary()
        self.assertEqual(summary["schema"], 1)
        self.assertEqual(summary["commit"], checkout.base)
        self.assertFalse(summary["accepted"])
        self.assertFalse(summary["proofs_read"])
        self.assertFalse(summary["proofs_written"])
        self.assertGreaterEqual(summary["finished_unix_ms"], summary["started_unix_ms"])
        result = summary["jobs"][0]
        self.assertEqual((result["state"], result["exit_status"], result["executed_checks"]), ("passed", 0, 1))
        self.assertEqual(result["checks"], {"harness:fixture.test": "passed"})
        self.assertGreaterEqual(result["seconds"], 0)
        self.assertGreaterEqual(result["cpu_seconds"], 0)
        self.assertTrue(Path(result["run_record"]).is_file())
        self.assertTrue(Path(result["record_directory"]).is_relative_to(self.records))
        self.assertEqual(len(result["attempts"]), 1)
        self.assertEqual(result["attempts"][0]["result"]["executed_checks"], 1)

    def test_nothing_executed_still_fails_and_later_jobs_continue(self):
        checkout = self.checkout([job("empty-tests", "true", kind="tests"), job("other", record("other"))],
                                 {"a.txt": ["empty-tests", "other"]})
        self.expect_diagnostic(checkout, 1)
        empty = next(j for j in self.summary()["jobs"] if j["job"] == "empty-tests")
        self.assertEqual(empty["state"], "failed")
        self.assertEqual(empty["executed_checks"], 0)
        self.assertIn("executed no test", empty["reason"])
        self.assertEqual(self.ran(), ["other"])

    def test_options_cannot_soften_acceptance_or_replace_old_records(self):
        checkout = self.checkout([job("check", "true")], {"a.txt": ["check"]})
        for args in (("--vm-keep-going",), ("--keep-going", "--records-directory", "records"), ("--records-directory", "records"),
                     ("--full-repository", "--keep-going", "--hand-over", "runtime")):
            with self.subTest(args=args), self.assertRaises(SystemExit) as refused:
                test_job_gate.main(["run", "--root", os.fspath(checkout.root), *args])
            self.assertEqual(refused.exception.code, 2)
        self.expect_diagnostic(checkout, 0)
        original = (self.records / "summary.json").read_bytes()
        self.expect_diagnostic(checkout, 2)
        self.assertEqual((self.records / "summary.json").read_bytes(), original)


class QuickCheckTests(GateTestCase):
    def fixture(self):
        return self.checkout([
            job("long-build", record("build"), kind="build", skip_hashing=True),
            job("clippy-fixture", record("clippy") + "; exit 1"),
            job("clippy-idle", record("idle")),
            job("check-production-fixture", record("production")),
            job("tests-fixture", record("tests"), kind="tests"),
        ], {"changed.rs": ["long-build", "clippy-fixture", "check-production-fixture", "tests-fixture"],
            "idle.rs": ["clippy-idle"]})

    def test_dirty_and_clean_ranges_select_only_their_compile_checks(self):
        checkout = self.fixture()
        with mock.patch.dict(os.environ, {"SEEDDESK_GATE_BASE_OID": checkout.base}):
            for committed in (False, True):
                with self.subTest(committed=committed):
                    atomic_file.write_text(checkout.root / "changed.rs", "edited")
                    if committed:
                        checkout.commit("changed")
                    plan = test_job_gate.plan_app_builds(checkout.root, None, (), compile_checks=True)
                    self.assertEqual({item.id for item in plan.jobs},
                                     {"clippy-fixture", "check-production-fixture"})
                    self.assertFalse(plan.committed_inputs)

    def test_diagnostic_failure_is_visible_and_writes_no_acceptance_or_proof(self):
        import quick_check
        checkout = self.fixture()
        atomic_file.write_text(checkout.root / "changed.rs", "edited")
        lines = []
        with mock.patch.dict(os.environ, {"SEEDDESK_GATE_BASE_OID": checkout.base,
                                          STORE_ENVIRONMENT: os.fspath(self.store_directory)}), cancellation_scope():
            status = quick_check.run(checkout.root, say=lines.append)
        self.assertNotEqual(status, 0, lines)
        self.assertIn("clippy", self.ran())
        self.assertFalse({"build", "tests", "idle"}.intersection(self.ran()))
        self.assertEqual(self.proofs(), [])

    def test_list_starts_no_job_and_no_pending_compile_work_submits_nothing(self):
        import quick_check
        checkout = self.fixture()
        atomic_file.write_text(checkout.root / "changed.rs", "edited")
        with mock.patch.dict(os.environ, {"SEEDDESK_GATE_BASE_OID": checkout.base}), \
                mock.patch.object(test_job_gate, "pin_asset_repository_clones", side_effect=AssertionError("read-only listing")), \
                mock.patch.object(sds, "submit", side_effect=AssertionError("listing admission")):
            self.assertEqual(quick_check.run(checkout.root, list_only=True, say=lambda _: None), 0)
        self.assertEqual(self.ran(), [])
        git(checkout.root, "checkout", "--", "changed.rs")
        with mock.patch.dict(os.environ, {"SEEDDESK_GATE_BASE_OID": checkout.base}), \
                mock.patch.object(test_job_gate, "pin_asset_repository_clones", side_effect=AssertionError("read-only empty plan")), \
                mock.patch.object(sds, "submit", side_effect=AssertionError("empty admission")):
            self.assertEqual(quick_check.run(checkout.root, say=lambda text: None), 0)
        self.assertEqual(self.ran(), [])

    def test_compile_feedback_keeps_the_callers_standing(self):
        """A chat's compile checks ask SDScheduler for its own class, row and queue, never Priority."""
        import quick_check
        checkout = self.fixture()
        atomic_file.write_text(checkout.root / "changed.rs", "edited")
        standing = self.directory / "standing.json"
        for queue, priority in (("main", [0, sds.TIER_NORMAL, -24]), ("side", [0, sds.TIER_HIGH_PRIORITY, -1])):
            with self.subTest(queue=queue, priority=priority):
                atomic_file.write_text(standing, json.dumps({"queue": queue, "priority": priority}))
                sent: list[dict] = []
                def send(message, **_keywords):
                    sent.append(dict(message))
                    return {"id": len(sent), "jobs": len(message["jobs"]), "state": "waiting"}
                with mock.patch.dict(os.environ, {"SEEDDESK_GATE_BASE_OID": checkout.base,
                                                  sds.STANDING_FILE_ENV: os.fspath(standing)}), \
                        mock.patch.object(sds, "submit", REAL_SUBMIT), \
                        mock.patch.object(sds, "require_background_work_for_heavy_job"), \
                        mock.patch.object(sds, "send_request", side_effect=send), \
                        mock.patch.object(sds, "follow_wait", return_value=sds.WaitOutcome(request_id=1, state="passed")):
                    self.assertEqual(quick_check.run(checkout.root, say=lambda _: None), 0)
                self.assertEqual(len(sent), 1)
                self.assertEqual(set(sent[0]["jobs"]), {"clippy-fixture", "check-production-fixture"})
                self.assertEqual((sent[0]["queue"], sent[0]["priority"]), (queue, priority))
        self.assertEqual(self.ran(), [])


class GateBuildsTests(GateTestCase):
    """Real Rust test compilation over mapped built-in and configured apps."""

    def test_diagnostic_working_inputs_match_git_modes_and_blobs_without_changing_default(self):
        checkout = self.checkout([job("build-rust-shared-fixture", "true", kind="build", skip_hashing=True)],
                                 {"source.txt": ["build-rust-shared-fixture"]})
        source = checkout.root / "source.txt"
        source.chmod(0o755)
        (checkout.root / "link").symlink_to("source.txt")
        committed = checkout.commit("modes and symlink")
        expected = test_job_model.CommitTree(checkout.root, committed).input_identities()
        ordinary = test_job_model.WorkingTree(checkout.root).input_identities()
        self.assertTrue(all(value is None for value in ordinary.values()))
        working = test_job_model.WorkingTree(checkout.root, hash_inputs=True)
        self.assertEqual(working.input_identities(), expected)
        atomic_file.write_text(source, "edited source")
        atomic_file.write_bytes(checkout.root / "untracked", b"untracked data")
        changed = test_job_model.WorkingTree(checkout.root, hash_inputs=True).input_identities()
        self.assertNotEqual(changed["source.txt"], expected["source.txt"])
        self.assertEqual(changed["untracked"][1], git(checkout.root, "hash-object", "untracked"))
        source.unlink()
        self.assertNotIn("source.txt", test_job_model.WorkingTree(checkout.root, hash_inputs=True).input_identities())

    def fixture(self):
        compiler = shlex.join(rust_toolchain.rustup_command("run", rust_toolchain.checkout_toolchain(ROOT), "rustc"))
        compiler = 'RUSTUP_HOME="${SEEDDESK_RUSTUP_HOME:-${RUSTUP_HOME:-$HOME/.rustup}}" ' + compiler
        checkout = self.checkout([
            job("build-rust-shared-fixture", compiler + ' --crate-type lib --emit metadata shared.rs -o "$MARKS/shared.rmeta"',
                kind="build", skip_hashing=True),
            job("anchor", record("anchor")),
            job("build-runtime", record("runtime"), kind="build", skip_hashing=True),
            job("vm-fixture", "false", kind="vm"),
        ], {"shared.rs": ["build-rust-shared-fixture", "@consumers", "build-runtime", "vm-fixture"]})
        document = json.loads((checkout.root / "TestJobDefinitions.json").read_text())
        document.update(groups={"consumers": []}, hub_files=["shared.rs"],
                        app_job_slots={"build-rust-app-": "anchor", "clippy-app-": "anchor"})
        atomic_file.write_text(checkout.root / "TestJobDefinitions.json", json.dumps(document))
        atomic_file.write_text(checkout.root / "shared.rs", 'pub struct Browser { pub scroll: u32 }\n')
        # An independent Clippy failure must still be reported after both
        # test builds failed; its target has no dependency on those builds.
        for name, content, command, reaches in (
            ("alpha", 'mod api { include!(env!("API_SOURCE")); }\n#[test] fn reads_scroll() { let _ = api::Browser { scroll: 1 }.scroll; }\n',
             ' --test --emit metadata', True),
            ("idle", 'fn main() {}\n', ' --test --emit metadata', False),
            ("lint", 'fn orphaned_helper() {}\nfn main() {}\n', ' --emit metadata -D dead_code', True),
        ):
            directory = checkout.root / "apps" / name
            directory.mkdir(parents=True)
            identifier = ("clippy-app-" if name == "lint" else "build-rust-app-") + name
            atomic_file.write_text(directory / "main.rs", content)
            build = (f'{record(identifier)}; API_SOURCE="$PWD/shared.rs" {compiler}{command} '
                     f'apps/{name}/main.rs -o "$MARKS/{name}.rmeta"')
            declaration = job(identifier, build, kind="check" if name == "lint" else "build",
                              **({} if name == "lint" else {"skip_hashing": True}))
            atomic_file.write_text(directory / "TestJobDefinitions.json", json.dumps({
                "jobs": [declaration], "groups": {"consumers": [identifier]} if reaches else {}}))
            atomic_file.write_text(directory / "tjm.json", json.dumps({"main.rs": {"jobs": [identifier]}}))
        # The second broken app is in a configured repository, reached only
        # through the group its own job joins, rather than a hand-written list.
        identifier = "build-rust-app-beta"
        command = (f'{record(identifier)}; API_SOURCE="$PWD/shared.rs" {compiler} --test --emit metadata '
                   'app-repositories/fixture/beta/main.rs -o "$MARKS/beta.rmeta"')
        repo, base = write_asset_repo(
            self.directory / "configured",
            {
                "tjm.json": "{}",
                "beta/seeddesk-app.toml": "",
                "beta/main.rs": (checkout.root / "apps/alpha/main.rs").read_text(),
                "beta/TestJobDefinitions.json": {
                    "jobs": [job(identifier, command, kind="build", skip_hashing=True)],
                    "groups": {"consumers": [identifier]},
                },
                "beta/tjm.json": {"seeddesk-app.toml": {"jobs": [identifier]}, "main.rs": {"jobs": [identifier]}},
            },
            user_name="Test",
        )
        host_input = write_host_repositories(self.directory / "repositories.json", [("fixture", repo.root, base)])
        os.environ[app_location.HOST_REPOSITORIES_ENVIRONMENT] = os.fspath(host_input)
        write_file(checkout.root / ".gitignore", "/.artifacts/\n/target/\n/app-repositories/\n")
        checkout.base = checkout.commit("app fixtures")
        return checkout, repo.root

    def diagnostic(self, checkout, name="records"):
        self.records = self.directory / name
        return self.gate(checkout, app_builds=True, keep_going=True, records_directory=self.records)

    def summary(self):
        return read_json(self.records / "summary.json")

    def test_both_broken_test_builds_and_clippy_reported_for_dirty_and_committed_source(self):
        checkout, _repository = self.fixture()
        atomic_file.write_text(checkout.root / "shared.rs", 'pub struct Browser { pub view: u32 }\n')
        for dirty in (True, False):
            with self.subTest(dirty=dirty):
                if not dirty:
                    checkout.commit("shared API renamed")
                status, lines = self.diagnostic(checkout, "dirty" if dirty else "committed")
                self.assertEqual(status, 1, lines)
                summary = self.summary()
                jobs = {item["job"]: item for item in summary["jobs"]}
                self.assertEqual({name: item["state"] for name, item in jobs.items()}, {
                    "build-rust-shared-fixture": "passed", "build-rust-app-alpha": "failed",
                    "build-rust-app-beta": "failed", "clippy-app-lint": "failed"})
                for name in ("build-rust-app-alpha", "build-rust-app-beta"):
                    self.assertIn("error[E0560]", jobs[name]["first_compiler_error"])
                    self.assertTrue(Path(jobs[name]["log"]).is_file())
                    self.assertTrue(any(line.startswith(name + ": FAILED: error[E0560]") for line in lines), lines)
                self.assertIn("never used", jobs["clippy-app-lint"]["first_compiler_error"])
                self.assertEqual(summary["operation"], "pending-app-builds")
                self.assertFalse(summary["accepted"])
                self.assertFalse(summary["proofs_written"])
                self.assertEqual(summary["proofs_read"], not dirty)
                self.assertNotIn("build-rust-app-idle", self.ran())
                self.assertEqual(self.proofs(), [])

    def test_clean_selection_matches_gate_info_and_proven_clippy_stays_proven(self):
        checkout, _repository = self.fixture()
        atomic_file.write_text(checkout.root / "shared.rs", 'pub struct Browser { pub view: u32 }\n')
        checkout.commit("shared API renamed")
        variables = {"SEEDDESK_GATE_BASE_OID": checkout.base}
        store = self.store_directory
        with mock.patch.dict(os.environ, {**variables, STORE_ENVIRONMENT: os.fspath(store)}):
            ordinary = test_job_gate.plan_gate(checkout.root, full_repository=False, store=store, failed=())
            diagnostic = test_job_gate.plan_app_builds(checkout.root, store, ())
            expected = {item.id for item in ordinary.jobs if item.id.startswith(("build-rust-app-", "build-rust-shared-", "clippy-app-"))}
            self.assertEqual({item.id for item in diagnostic.jobs}, expected)
            self.prove(checkout, "clippy-app-lint", diagnostic.head)
        status, lines = self.diagnostic(checkout)
        self.assertEqual(status, 1, lines)
        self.assertNotIn("clippy-app-lint", self.ran())
        self.assertEqual(self.proofs(), ["clippy-app-lint"])

    def test_dirty_configured_app_is_included_and_no_pending_jobs_succeeds(self):
        checkout, repository = self.fixture()
        # An app's own uncommitted source is read through the ordinary
        # repository composition; the unaffected root/shared inputs stay out.
        atomic_file.write_text(repository / "beta/main.rs", 'fn main() {}\n')
        status, lines = self.diagnostic(checkout)
        self.assertEqual(status, 0, lines)
        self.assertEqual(self.ran(), ["build-rust-app-beta"])
        self.assertFalse(self.proofs())
        git(repository, "checkout", "--", "beta/main.rs")
        status, lines = self.diagnostic(checkout, "empty")
        self.assertEqual(status, 0, lines)
        self.assertEqual(self.summary()["jobs"], [])

    def test_an_unchanged_build_pulled_by_pending_tests_is_selected_before_filtering(self):
        checkout, _repository = self.fixture()
        root = json.loads((checkout.root / "TestJobDefinitions.json").read_text())
        root["groups"]["alpha-tests"] = []
        root["hub_files"].append("test-input.txt")
        root["app_job_slots"]["tests-app-"] = "anchor"
        atomic_file.write_text(checkout.root / "TestJobDefinitions.json", json.dumps(root))
        own = checkout.root / "apps/alpha/TestJobDefinitions.json"
        document = json.loads(own.read_text())
        document["jobs"].append(job("tests-app-alpha", "false", kind="tests", depends_on=["build-rust-app-alpha"]))
        document["groups"]["alpha-tests"] = ["tests-app-alpha"]
        atomic_file.write_text(own, json.dumps(document))
        mapping = json.loads((checkout.root / "tjm.json").read_text())
        mapping["test-input.txt"] = {"jobs": ["@alpha-tests"]}
        atomic_file.write_text(checkout.root / "tjm.json", json.dumps(mapping))
        atomic_file.write_text(checkout.root / "test-input.txt", "base")
        checkout.base = checkout.commit("test inputs")
        atomic_file.write_text(checkout.root / "test-input.txt", "changed")
        for dirty in (True, False):
            if not dirty:
                checkout.commit("test input changed")
            status, lines = self.diagnostic(checkout, "propagated-dirty" if dirty else "propagated-clean")
            self.assertEqual(status, 0, lines)
            self.assertEqual([item["job"] for item in self.summary()["jobs"]], ["build-rust-app-alpha"])


class KeepGoingEntryPointTests(unittest.TestCase):
    def test_gate_builds_runs_the_fixed_diagnostic_locally_and_through_the_focused_broker(self):
        root = temp_dir(self)
        copy_gate_scripts(root, "focused.sh", "canonical-asset-repositories.sh", stand_ins=("sdscheduler_client.py",))
        requester = requester_tripwire(root)
        git(root, "init", "-q")
        shutil.copy2(ROOT / "Makefile", root / "Makefile")
        shutil.copy2(ROOT / "scripts/account.mk", root / "scripts/account.mk")
        write_file(root / "scripts/test_job_gate.py", textwrap.dedent("""\
            import json, os, sys
            print(json.dumps(sys.argv[1:]))
            print('receipt=' + os.pread(int(os.environ['FIXTURE_FD']), 64, 0).decode())
            sys.exit(17)
        """))
        client = write_script(root / "client", '#!/bin/sh\nexec /usr/bin/python3 -I -B scripts/test_job_gate.py "$@"\n')
        environment = {"PATH": "/usr/bin:/bin", "HOME": str(root), "LANG": "C.UTF-8"}
        with tempfile.TemporaryFile() as receipt:
            receipt.write(b"inherited descriptor")
            receipt.flush()
            environment["FIXTURE_FD"] = str(receipt.fileno())
            for brokered in (False, True):
                with self.subTest(brokered=brokered):
                    broker = {"SEEDDESK_MUTATOR_WORKTREE": str(root), "SEEDDESK_MUTATOR_BUILD_SOCKET": "fixture",
                              "SEEDDESK_MUTATOR_BUILD_CREDENTIAL": "fixture", "SEEDDESK_MUTATOR_BUILD_CLIENT": str(client)} if brokered else {}
                    result = fixture_run(["make", "gate-builds", "CMD=touch wrong-command"],
                                         cwd=root, env={**environment, **broker}, pass_fds=(receipt.fileno(),),
                                         capture_output=True, text=True, timeout=30,
                                         unadmitted_through=(root / "scripts/test_job_gate.py", requester))
                    self.assertNotIn(REQUESTER_REACHED, result.stdout + result.stderr)
                    self.assertIn("Error 17", result.stderr)
                    self.assertIn("receipt=inherited descriptor", result.stdout)
                    arguments = json.loads(result.stdout.splitlines()[0])
                    self.assertEqual(arguments, ["--seeddesk-mutator-focused-command-client",
                        "/usr/bin/python3 -I -B scripts/test_job_gate.py app-builds --root ."] if brokered
                        else ["app-builds", "--root", "."])
                    self.assertFalse((root / "wrong-command").exists())

    def test_gate_runtime_and_runner_start_in_isolated_python(self):
        # The authoritative launcher uses -I; imports must follow each
        # entry point's explicit local-script path setup, as in that launch.
        for name in ("test_job_gate.py", "runtime_components.py", "test_job_runner.py"):
            with self.subTest(script=name):
                result = subprocess.run([sys.executable, "-I", "-B", os.fspath(SCRIPTS / name), "--help"],
                                        capture_output=True, text=True, timeout=30)
                self.assertEqual(result.returncode, 0, result.stderr)

    def setUp(self):
        self.root = temp_dir(self)
        copy_gate_scripts(self.root, "test-all-profile.sh",
                          stand_ins=("test-all.sh", "build-timing.sh"))
        shutil.copy2(ROOT / "Makefile", self.root / "Makefile")
        shutil.copy2(ROOT / "scripts/account.mk", self.root / "scripts/account.mk")
        write_files(self.root, {
            "bin/id": "#!/bin/sh\necho 1000\n",
            "scripts/build-timing.sh": "build_timing() { :; }\n",
            "scripts/test-all.sh": '#!/bin/sh\nexec python3 scripts/record.py "$@"\n',
            "scripts/record.py": textwrap.dedent("""\
                import json, os, sys
                print('ARGV=' + json.dumps(sys.argv[1:]))
                if 'FIXTURE_FD' in os.environ:
                    print('FD=' + os.pread(int(os.environ['FIXTURE_FD']), 64, 0).decode())
                sys.exit(int(os.environ.get('FIXTURE_STATUS', '0')))
            """),
        }, executable=("bin/id", "scripts/test-all.sh"))
        self.environment = {"PATH": f"{self.root / 'bin'}:/usr/bin:/bin", "HOME": str(self.root), "LANG": "C.UTF-8"}
        # What keeps `make test-all-profile` off every pool: the fixture's gate entry point.
        self.stand_in = self.root / "scripts/test-all.sh"

    def run_make(self, *args: str, extra_env: dict[str, str] | None = None, pass_fds=(),
                 unadmitted_through: Path | None = None) -> subprocess.CompletedProcess[str]:
        return fixture_run(
            ["make", *args], cwd=self.root, env={**self.environment, **(extra_env or {})},
            capture_output=True, text=True, pass_fds=pass_fds, timeout=30,
            unadmitted_through=self.stand_in if unadmitted_through is None else unadmitted_through,
        )

    @staticmethod
    def argv_of(result: subprocess.CompletedProcess[str]) -> list[str]:
        return json.loads(next(line[5:] for line in result.stdout.splitlines() if line.startswith("ARGV=")))

    def test_make_forwards_keep_going_and_records_with_spaces_and_preserves_status_and_fd(self):
        with tempfile.TemporaryFile() as receipt:
            receipt.write(b"inherited receipt")
            receipt.flush()
            result = self.run_make("test-all-profile", "KEEP_GOING=1", "RECORDS_DIRECTORY=release records",
                                   extra_env={"FIXTURE_FD": str(receipt.fileno()), "FIXTURE_STATUS": "78"},
                                   pass_fds=(receipt.fileno(),))
        self.assertNotEqual(result.returncode, 0)
        self.assertIn("Error 78", result.stderr)
        self.assertEqual(self.argv_of(result), ["--full-repository", "--profile=light", "--keep-going",
                                                "--records-directory", "release records"])
        self.assertIn("FD=inherited receipt", result.stdout)

    def test_record_paths_are_literal_and_environment_does_not_choose_keep_going(self):
        path = 'records "wide" $HOME $(touch should-not-exist) $(shell touch make-ran-it)'
        result = self.run_make("test-all-profile", "KEEP_GOING=1", "VM_KEEP_GOING=1", "RECORDS_DIRECTORY=" + path)
        self.assertEqual(result.returncode, 0, result.stderr)
        arguments = self.argv_of(result)
        self.assertEqual(arguments[-1], path)
        self.assertIn("--vm-keep-going", arguments)
        self.assertFalse((self.root / "should-not-exist").exists())
        self.assertFalse((self.root / "make-ran-it").exists())
        result = self.run_make("test-all-profile", extra_env={"KEEP_GOING": "1", "VM_KEEP_GOING": "1",
                                                              "RECORDS_DIRECTORY": "inherited records"})
        self.assertEqual(result.returncode, 0, result.stderr)
        for flag in ("--keep-going", "--vm-keep-going", "--records-directory"):
            self.assertNotIn(flag, result.stdout)
        self.assertFalse((self.root / "inherited records").exists())
        result = self.run_make("-e", "test-all-profile", "KEEP_GOING=1",
                               extra_env={"VM_KEEP_GOING": "1", "RECORDS_DIRECTORY": "inherited records"})
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertNotIn("--vm-keep-going", result.stdout)
        self.assertNotIn("--records-directory", result.stdout)

    def test_record_path_stays_literal_during_early_environment_export(self):
        # Exercise Make 4.4's early shell-export boundary on older Make too:
        # a recipe builds the environment from the root entry's prelude alone,
        # before account.mk gets a chance to unexport or capture the path.
        prelude = (self.root / "Makefile").read_text().split("ifeq (", 1)[0]
        write_file(self.root / "early-export.mk", prelude + "probe:\n\t@/usr/bin/id -u\n")
        path = 'records "$HOME" $(shell touch make-ran-it)'
        probe = self.run_make("-f", "early-export.mk", "probe", "RECORDS_DIRECTORY=" + path,
                              unadmitted_through=self.root / "early-export.mk")
        self.assertEqual(probe.returncode, 0, probe.stderr)
        self.assertFalse((self.root / "make-ran-it").exists(), "early export expanded RECORDS_DIRECTORY")
        result = self.run_make("test-all-profile", "KEEP_GOING=1", "RECORDS_DIRECTORY=" + path)
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.argv_of(result), ["--full-repository", "--profile=light", "--keep-going",
                                                "--records-directory", path])
        self.assertFalse((self.root / "make-ran-it").exists(), "handoff expanded RECORDS_DIRECTORY")

    def test_a_chat_hands_both_options_to_its_build_broker_and_no_records_directory(self):
        client = write_script(self.root / "client", '#!/bin/sh\nexec python3 scripts/record.py "$@"\n')
        broker = {"SEEDDESK_MUTATOR_WORKTREE": str(self.root), "SEEDDESK_MUTATOR_BUILD_SOCKET": "fixture",
                  "SEEDDESK_MUTATOR_BUILD_CREDENTIAL": "fixture", "SEEDDESK_MUTATOR_BUILD_CLIENT": str(client)}
        for given, handed in (((), []), (("PROFILE_MODE=heavy",), ["heavy"]),
                              (("KEEP_GOING=1",), ["--keep-going"]),
                              (("PROFILE_MODE=heavy", "KEEP_GOING=1", "VM_KEEP_GOING=1"),
                               ["heavy", "--keep-going", "--vm-keep-going"])):
            with self.subTest(given=given):
                result = self.run_make("test-all-profile", *given, extra_env=broker, unadmitted_through=client)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(self.argv_of(result), ["--seeddesk-mutator-test-all-profile-client", *handed])
        refused = self.run_make("test-all-profile", "KEEP_GOING=1", "RECORDS_DIRECTORY=elsewhere",
                                extra_env=broker, unadmitted_through=client)
        self.assertNotEqual(refused.returncode, 0)
        self.assertIn("below .artifacts/test-jobs/full-repository/ in this worktree", refused.stderr)
        self.assertNotIn("ARGV=", refused.stdout)


class HandOverTests(GateTestCase):
    def runtime_checkout(self) -> Checkout:
        return self.checkout(
            [job("check-a", record("check-a")), _build_job(test_job_gate.RUNTIME_JOB, record("runtime"))],
            {"a.txt": ["check-a"], "runtime.txt": [test_job_gate.RUNTIME_JOB]},
        )

    def test_the_runtime_is_built_for_the_caller_once_every_pending_job_passed(self) -> None:
        checkout = self.runtime_checkout()
        checkout.change("a.txt")
        lines = self.gate_ok(checkout, hand_over="runtime")
        self.assertEqual(self.ran(), ["check-a", "runtime"])
        self.assertIn("Every pending job passed. Building what this gate hands over: build-runtime.", lines)

    def test_the_runtime_is_composed_after_every_component_it_depends_on(self) -> None:
        # A hand-over gate must build all component dependencies of build-runtime first in order; an
        # unplanned dependency would otherwise count as met and compose stale outputs.
        checkout = self.checkout(
            [job("check-a", record("check-a")),
             _build_job("build-runtime-desktop", record("desktop")),
             _build_job("build-xserver", record("xserver")),
             _build_job(test_job_gate.RUNTIME_JOB, record("runtime"),
                        depends_on=["build-runtime-desktop", "build-xserver"])],
            {"a.txt": ["check-a"], "desktop.txt": ["build-runtime-desktop"], "xserver.txt": ["build-xserver"],
             "runtime.txt": [test_job_gate.RUNTIME_JOB]}, change=("a.txt",))
        lines = self.gate_ok(checkout, hand_over="runtime")
        self.assertEqual(self.ran()[0], "check-a")
        self.assertEqual(sorted(self.ran()[1:3]), ["desktop", "xserver"])
        self.assertEqual(self.ran()[3:], ["runtime"])
        self.assertIn("Every pending job passed. Building what this gate hands over: build-runtime-desktop, "
                      "build-xserver, build-runtime.", lines)

        # A component this gate already built, because its own change made it
        # pending, is built again for the hand-over: the gate's build may have
        # run on a gate runner server, and what is handed over is built here.
        self.clear_ran()
        checkout.change("desktop.txt")
        lines = self.gate_ok(checkout, hand_over="runtime")
        self.assertEqual(self.ran()[0], "desktop")
        self.assertEqual(sorted(self.ran()[1:3]), ["desktop", "xserver"])
        self.assertEqual(self.ran()[3:], ["runtime"])
        self.assertIn("Every pending job passed. Building what this gate hands over: build-runtime-desktop, "
                      "build-xserver, build-runtime.", lines)

    def test_a_gate_hands_over_the_release_runtime_without_the_fault_executables(self) -> None:
        # Nothing a gate hands over reads a fault executable: Try freezes
        # target/release and a landing keeps it. Only a VM job, or a VM
        # bundle, asks for a fault build and the composition laying it over.
        checkout = self.checkout(
            [job("check-a", record("check-a")),
             _build_job("build-xserver", record("xserver")),
             _build_job("build-rust-mutator-fault", record("fault")),
             _build_job(test_job_gate.RUNTIME_JOB, record("runtime"), depends_on=["build-xserver"]),
             _build_job(test_job_gate.FAULT_RUNTIME_JOB, record("vm-runtime"),
                        depends_on=[test_job_gate.RUNTIME_JOB, "build-rust-mutator-fault"])],
            {"a.txt": ["check-a"], "xserver.txt": ["build-xserver"], "fault.txt": ["build-rust-mutator-fault"],
             "runtime.txt": [test_job_gate.RUNTIME_JOB]}, change=("a.txt",))
        lines = self.gate_ok(checkout, hand_over="runtime")
        self.assertEqual(self.ran(), ["check-a", "xserver", "runtime"])
        self.assertIn("Every pending job passed. Building what this gate hands over: build-xserver, build-runtime.",
                      lines)

    def test_the_runtime_handed_over_is_built_by_a_separate_request_on_this_machine(self) -> None:
        checkout = self.runtime_checkout()
        checkout.change("a.txt", "runtime.txt")
        lines = self.gate_ok(checkout, hand_over="runtime")
        # Both pending jobs have no mutual dependency so either may start and record first. The
        # gate's build verifies runtime wherever it runs; the handed-over runtime is rebuilt locally
        # after all pending jobs pass.
        self.assertEqual(sorted(self.ran()[:2]), ["check-a", "runtime"])
        self.assertEqual(self.ran()[2:], ["runtime"])
        self.assertIn("Every pending job passed. Building what this gate hands over: build-runtime.", lines)
        verification, hand_over = self.scheduler.submissions
        # The verification request exports nothing and is not pinned, so gate
        # runner servers still run its tests, Clippy and VM jobs.
        self.assertEqual((verification["export_paths"], verification["local_only"]), ((), False))
        self.assertEqual((hand_over["jobs"], hand_over["export_paths"], hand_over["local_only"]),
                         ([test_job_gate.RUNTIME_JOB], ("target/release",), True))

    def test_a_deferring_gate_builds_no_runtime_no_pending_job_needed(self) -> None:
        checkout = self.runtime_checkout()
        checkout.change("a.txt")
        result = self.directory / "hand-over-result"
        lines = self.gate_ok(checkout, hand_over="runtime", defer_runtime=True, hand_over_result=result)
        self.assertEqual(self.ran(), ["check-a"], "the runtime is left to a press on Build preview")
        self.assertEqual(result.read_text(), "deferred\n")
        self.assertTrue(any(line.startswith("No pending job built every payload") for line in lines), lines)

    def test_a_deferring_gate_hands_over_the_runtime_a_pending_job_built(self) -> None:
        checkout = self.checkout(
            [job("check-a", record("check-a")),
             _build_job(test_job_gate.RUNTIME_JOB, record("runtime")),
             job("boot-a", record("boot-a"), kind="check", depends_on=[test_job_gate.RUNTIME_JOB])],
            {"a.txt": ["check-a"], "runtime.txt": [test_job_gate.RUNTIME_JOB], "boot.txt": ["boot-a"]}, change=("boot.txt",))
        result = self.directory / "hand-over-result"
        self.gate_ok(checkout, hand_over="runtime", defer_runtime=True, hand_over_result=result)
        # The pending build verified the runtime the guest booted; the one
        # handed over is built again on this machine.
        self.assertEqual(self.ran(), ["runtime", "boot-a", "runtime"])
        self.assertEqual(result.read_text(), "runtime\n")
        self.clear_ran()
        checkout.change("a.txt")
        self.gate_ok(checkout, hand_over="runtime", hand_over_result=result)
        self.assertEqual(self.ran(), ["check-a", "runtime"])
        self.assertEqual(result.read_text(), "runtime\n")

    def test_a_failing_gate_hands_nothing_over(self) -> None:
        checkout = self.checkout(
            [job("check-a", "exit 1"), _build_job(test_job_gate.RUNTIME_JOB, record("runtime"))],
            {"a.txt": ["check-a"], "runtime.txt": [test_job_gate.RUNTIME_JOB]}, change=("a.txt",))
        self.expect_gate(checkout, test_job_gate.FAILURE_STATUS, hand_over="runtime")
        self.assertEqual(self.ran(), [])

    def test_the_runtime_handed_over_is_seeddesks_own_whichever_repositories_the_host_named(self) -> None:
        # Fixture: SeedDesk's lamp shadowed by an asset repo's lamp alongside its own clock. Each
        # build writes its payload so composition records which payload won and whether it saw the
        # host's list.
        def build(name: str, payload: str) -> str:
            return (f"{record(name)} && mkdir -p target/payloads && printf '{payload}\\n' > target/payloads/.{name} && "  # atomic-write: exempt staged sibling; mv publishes it whole
                    f"mv target/payloads/.{name} target/payloads/{name.split('-')[0]}")

        def app(identifier: str, owner: str) -> dict[str, str]:
            definitions = {"jobs": [job(f"build-app-{identifier}", build(f"{identifier}-{owner}", owner),
                                        kind="build", skip_hashing=True)],
                           "groups": {"app-payloads": [f"build-app-{identifier}"]}}
            return {"seeddesk-app.toml": "", "TestJobDefinitions.json": json.dumps(definitions),
                    "tjm.json": json.dumps({"seeddesk-app.toml": {"jobs": [f"build-app-{identifier}"]}})}

        compose = ("{ cat target/payloads/lamp; if [ -n \"${SEEDDESK_APP_REPOSITORIES:-}\" ]; then echo with-repositories; "
                   "else echo seeddesk-alone; fi; } > target/.runtime && mv target/.runtime target/runtime && "  # atomic-write: exempt staged sibling; mv publishes it whole
                   + record("runtime"))
        checkout = self.checkout([], {})
        document = {
            "hub_files": [], "groups": {"app-payloads": []}, "app_facing_jobs": [],
            "app_job_slots": {"build-app-": "build-xserver"},
            "jobs": [job("build-xserver", record("xserver"), kind="build", skip_hashing=True),
                     job("check-a", record("check-a")),
                     job(test_job_gate.RUNTIME_JOB, compose, kind="build", skip_hashing=True,
                         depends_on=["build-xserver", "@app-payloads"])],
        }
        write_files(checkout.root, {
            "TestJobDefinitions.json": document, "a.txt": "a\n", "runtime.txt": "runtime\n",
            ".gitignore": "/.artifacts/\n/target/\n/app-repositories/\n",
            "tjm.json": {".gitignore": {"jobs": []}, "a.txt": {"jobs": ["check-a"]},
                         "runtime.txt": {"jobs": [test_job_gate.RUNTIME_JOB]}},
            **{f"apps/lamp/{name}": text for name, text in app("lamp", "seeddesk").items()},
        })
        checkout.base = checkout.commit("apps")
        repo, repo_head = write_asset_repo(
            self.directory / "our-apps",
            {"tjm.json": "{}", **{f"lamp/{name}": text for name, text in app("lamp", "repository").items()},
             **{f"clock/{name}": text for name, text in app("clock", "repository").items()}},
            commit_message="apps", user_name="Test",
        )
        # The clone at its checked-out commit, as both its checkout and its
        # base, as every gate host names a configured repository.
        host_input = write_host_repositories(self.directory / "app-repositories.json",
                                             [("our-apps", repo.root, repo_head)])
        named = {app_location.HOST_REPOSITORIES_ENVIRONMENT: os.fspath(host_input)}

        checkout.change("a.txt")
        with mock.patch.dict(os.environ, named):
            lines = self.gate_ok(checkout, base=checkout.base, hand_over="runtime")
        self.assertEqual(self.ran()[0], "check-a")
        self.assertEqual(sorted(self.ran()[1:3]), ["lamp-seeddesk", "xserver"])
        self.assertEqual(self.ran()[3:], ["runtime"])
        self.assertTrue(any("With the asset repositories the host named: our-apps at" in line for line in lines), lines)
        self.assertEqual((checkout.root / "target/runtime").read_text(), "seeddesk\nseeddesk-alone\n")

        # A change the composition itself reaches runs it with the
        # repositories, where the repository's lamp takes SeedDesk's place;
        # what is handed over is built again without them, on this machine.
        self.clear_ran()
        shutil.rmtree(checkout.root / "target")
        change = checkout.change("runtime.txt")
        with mock.patch.dict(os.environ, named):
            lines = self.gate_ok(checkout, base=git(checkout.root, "rev-parse", "HEAD~1"), hand_over="runtime")
        self.assertEqual(sorted(self.ran()[:3]), ["clock-repository", "lamp-repository", "xserver"])
        self.assertEqual(self.ran()[3], "runtime")
        self.assertEqual(sorted(self.ran()[4:6]), ["lamp-seeddesk", "xserver"])
        self.assertEqual(self.ran()[6:], ["runtime"])
        self.assertIn("The runtime this gate hands over is SeedDesk's own: it is built without the asset repositories "
                      "the host named.", lines)
        with_repositories = (checkout.root / "target/runtime").read_bytes()

        self.clear_ran()
        shutil.rmtree(checkout.root / "target")
        self.assertEqual(checkout.head, change)
        self.gate_ok(checkout, base=git(checkout.root, "rev-parse", "HEAD~1"), hand_over="runtime")
        self.assertEqual(sorted(self.ran()[:2]), ["lamp-seeddesk", "xserver"])
        self.assertEqual(self.ran()[2], "runtime")
        self.assertEqual(sorted(self.ran()[3:5]), ["lamp-seeddesk", "xserver"])
        self.assertEqual(self.ran()[5:], ["runtime"])
        self.assertEqual((checkout.root / "target/runtime").read_bytes(), with_repositories)
        self.assertEqual(with_repositories, b"seeddesk\nseeddesk-alone\n")

        # A preview stages the repo's changed apps while the host list still names their repo,
        # before building SeedDesk's own runtime (whose lamp is rebuilt cleanly afterward).
        self.clear_ran()
        shutil.rmtree(checkout.root / "target")
        checkout.change("a.txt")
        staged = []
        handed_over = test_job_gate.hand_over_jobs

        def repository_jobs(definitions, hand_over, root, *, vm_lab=False):
            if hand_over == "runtime":
                return handed_over(definitions, hand_over, root, vm_lab=vm_lab)
            self.assertEqual(hand_over, "apps clock lamp gone")
            return ["build-app-clock", "build-app-lamp"]

        def stage(root, identifiers, *, staged_target):
            self.assertEqual(staged_target, test_job_gate.REPOSITORY_PREVIEW_TARGET)
            staged.append((identifiers, app_location.HOST_REPOSITORIES_ENVIRONMENT in os.environ, self.ran()))
            return ["clock", "lamp"]

        with mock.patch.dict(os.environ, named), \
                mock.patch.object(test_job_gate, "hand_over_jobs", side_effect=repository_jobs), \
                mock.patch.object(test_job_gate, "stage_repository_apps", side_effect=stage):
            lines = self.gate_ok(checkout, base=git(checkout.root, "rev-parse", "HEAD~1"), hand_over="runtime",
                                 repository_apps=("clock", "lamp", "gone"))
        self.assertEqual(self.ran()[0], "check-a")
        self.assertEqual(sorted(self.ran()[1:3]), ["clock-repository", "lamp-repository"])
        self.assertEqual(sorted(self.ran()[3:5]), ["lamp-seeddesk", "xserver"])
        self.assertEqual(self.ran()[5:], ["runtime"])
        self.assertEqual(len(staged), 1)
        identifiers, with_host_list, ran_before = staged[0]
        self.assertEqual(identifiers, ["clock", "lamp", "gone"])
        self.assertTrue(with_host_list, "the repositories' apps are staged before the host's list leaves")
        self.assertEqual(sorted(ran_before), ["check-a", "clock-repository", "lamp-repository"])
        self.assertIn("The asset repositories' changed apps clock, lamp are staged beside the runtime for this "
                      "exact commit.", lines)
        self.assertEqual((checkout.root / "target/runtime").read_text(), "seeddesk\nseeddesk-alone\n")

        # A gate that names none leaves nothing an earlier one staged for Try
        # to read.
        write_file(checkout.root / "target" / test_job_gate.REPOSITORY_PREVIEW_TARGET / "release/seeddesk-app-clock",
                   "an earlier gate's clock\n")
        self.clear_ran()
        checkout.change("a.txt")
        with mock.patch.dict(os.environ, named), \
                mock.patch.object(test_job_gate, "stage_repository_apps", side_effect=stage):
            self.gate_ok(checkout, base=git(checkout.root, "rev-parse", "HEAD~1"), hand_over="runtime")
        self.assertEqual(len(staged), 1, "nothing was named, so nothing is staged")
        self.assertFalse((checkout.root / "target" / test_job_gate.REPOSITORY_PREVIEW_TARGET).exists())

    def test_changed_apps_are_built_and_staged_for_their_registry_preview(self) -> None:
        checkout = self.checkout(
            [_build_job("build-app-first", record("first")), _build_job("build-app-second", record("second"))],
            {"first.txt": ["build-app-first"], "second.txt": ["build-app-second"]},
        )
        checkout.commit("apps")
        staged = []
        with mock.patch.object(test_job_gate, "hand_over_jobs", return_value=["build-app-first"]), \
                mock.patch.object(test_job_gate, "stage_apps",
                                  side_effect=lambda root, ids, head, vm_lab: staged.append((ids, head, vm_lab))):
            self.gate_ok(checkout, hand_over="apps first gone")
        self.assertEqual(self.ran(), ["first"])
        self.assertEqual(staged, [(["first", "gone"], checkout.head, False)])

    def test_a_registry_defers_missing_payloads_but_hands_over_built_apps_and_removals(self) -> None:
        checkout = self.checkout(
            [_build_job("build-app-first", record("first"), built_when_needed=True),
             job("check-production-app-first", record("checked"), checks_inputs_of="build-app-first"),
             job("use-first", record("used"), depends_on=["build-app-first"])],
            {"first.txt": ["build-app-first"], "use.txt": ["use-first"]}, change=("first.txt",))
        result = self.directory / "registry-result"
        with mock.patch.object(test_job_gate, "hand_over_jobs", return_value=["build-app-first"]), \
                mock.patch.object(test_job_gate, "stage_apps") as stage:
            self.gate_ok(checkout, hand_over="apps first gone", defer_runtime=True, hand_over_result=result)
            self.assertEqual(self.ran(), ["checked"])
            self.assertEqual(result.read_text(), "deferred\n")
            stage.assert_not_called()
            self.clear_ran()
            checkout.change("use.txt")
            self.gate_ok(checkout, hand_over="apps first gone", defer_runtime=True, hand_over_result=result)
            # The pending build verified the app wherever it ran; the app
            # handed over is built again on this machine.
            self.assertEqual(self.ran(), ["first", "used", "first"])
            self.assertEqual(result.read_text(), "apps\n")
            stage.assert_called_once()
        with mock.patch.object(test_job_gate, "hand_over_jobs", return_value=[]), \
                mock.patch.object(test_job_gate, "stage_apps") as stage:
            self.gate_ok(checkout, base=checkout.head, hand_over="apps gone", defer_runtime=True,
                         hand_over_result=result)
            self.assertEqual(result.read_text(), "apps\n")
            stage.assert_called_once()


# Stand-in for runtime_components.py reuse JOB || build: runs in its own process using
# SEEDDESK_JOB_KEY from SDScheduler and the test's app declaration.
COMPONENT_HELPER = f"""\
import os, sys
from pathlib import Path
from types import SimpleNamespace
sys.path.insert(0, {os.fspath(SCRIPTS)!r})
sys.path.insert(0, {os.fspath(ROOT / "tests" / "vm")!r})
import runtime_components
runtime_components.load_apps = lambda root: (SimpleNamespace(identifier="notepad", binary="notepad"),)
if sys.argv[1] == "reuse":
    raise SystemExit(runtime_components.main(["--root", ".", "reuse", sys.argv[2]]))
from test_runtime_components import elf_image
head = runtime_components.checkout_state(Path("."))[0]
path = Path("target/seeddesk-app-targets/notepad/release/notepad")
image = runtime_components.stamped(elf_image(Path("notepad.txt").read_bytes()), head, "notepad")
runtime_components.write_atomically(path, image, 0o755)
"""


class VmBuildTests(GateTestCase):
    """`make vm-build`: what a passing gate hands over, built alone. It runs no
    test and writes no proof, takes every runtime component the store keeps
    for its key at HEAD, builds only the rest, and keeps what it built."""

    APP = SimpleNamespace(identifier="notepad", binary="notepad")

    def setUp(self) -> None:
        super().setUp()
        self.outputs = self.directory / "component-outputs"
        self.helper = self.directory / "component.py"
        atomic_file.write_text(self.helper, COMPONENT_HELPER)
        patcher = mock.patch.object(runtime_components, "load_apps", return_value=(self.APP,))
        patcher.start()
        self.addCleanup(patcher.stop)

    def component(self, identifier: str, mark: str, build: str) -> dict:
        reuse = f'python3 -B "{self.helper}" reuse {identifier}'
        return job(identifier, f"{reuse} || ({record(mark)} && {build})", kind="build", skip_hashing=True)

    def components(self) -> Checkout:
        return self.checkout(
            [self.component("build-xserver", "xserver", X_SERVER_BUILD),
             self.component("build-app-notepad", "notepad", f'python3 -B "{self.helper}" build'),
             _build_job(test_job_gate.RUNTIME_JOB, record("runtime"),
                        depends_on=["build-xserver", "build-app-notepad"]),
             job("check-a", record("check-a"))],
            {"xserver.txt": ["build-xserver"], "notepad.txt": ["build-app-notepad"],
             "runtime.txt": [test_job_gate.RUNTIME_JOB], "a.txt": ["check-a"]},
        )

    def build(self, checkout: Checkout, hand_over: str = "runtime", *, preview: bool = False) -> tuple[int, list[str]]:
        lines: list[str] = []
        self.clear_ran()
        variables = {component_store.STORE_ENVIRONMENT: os.fspath(self.outputs),
                     STORE_ENVIRONMENT: os.fspath(self.store_directory)}
        with mock.patch.dict(os.environ, variables), cancellation_scope():
            status = test_job_gate.build(checkout.root, hand_over=hand_over, say=lines.append, host=FastHost(),
                                         preview=preview)
        return status, lines

    def build_ok(self, checkout: Checkout, hand_over: str = "runtime", *, preview: bool = False) -> list[str]:
        status, lines = self.build(checkout, hand_over=hand_over, preview=preview)
        self.assertEqual(status, 0, lines)
        return lines

    def test_a_preview_build_builds_the_release_runtime_without_the_fault_executables(self) -> None:
        checkout = self.checkout(
            [_build_job("build-rust-mutator-fault", record("fault")),
             _build_job(test_job_gate.RUNTIME_JOB, record("runtime")),
             _build_job(test_job_gate.FAULT_RUNTIME_JOB, record("vm-runtime"),
                        depends_on=[test_job_gate.RUNTIME_JOB, "build-rust-mutator-fault"])],
            {"fault.txt": ["build-rust-mutator-fault"], "runtime.txt": [test_job_gate.RUNTIME_JOB]},
        )
        lines = self.build_ok(checkout, preview=True)
        self.assertEqual(self.ran(), ["runtime"], "Try freezes the release runtime and reads no fault executable")
        self.assertEqual(self.proofs(), [], "a preview build writes no proof")
        self.assertIn("Everything this preview needs is in place (1 build job ran); nothing was tested and nothing "
                      "more is accepted.", lines)
        self.build_ok(checkout)
        self.assertEqual(sorted(self.ran()), ["fault", "runtime", "vm-runtime"],
                         "a diagnostic VM bundle carries the fault executables a lab's fault profile boots")

    def entries(self) -> list[str]:
        directory = self.outputs / component_store.ENTRIES
        return sorted(os.listdir(directory)) if directory.is_dir() else []

    def test_vm_build_refuses_to_publish_a_component_after_a_source_edit(self) -> None:
        checkout = self.checkout(
            [self.component('build-xserver', 'xserver',
                            X_SERVER_BUILD + "; printf edited > xserver.txt"),  # atomic-write: exempt intentional mid-build fixture source edit
             _build_job(test_job_gate.RUNTIME_JOB, record('runtime'), depends_on=['build-xserver'])],
            {'xserver.txt': ['build-xserver']})
        status, lines = self.build(checkout)
        self.assertEqual(status, test_job_gate.FAILURE_STATUS, lines)
        self.assertTrue(any('restore the clean committed revision' in line for line in lines), lines)
        self.assertEqual(self.entries(), [])
        self.assertEqual(self.proofs(), [])

    def test_a_kept_component_is_taken_and_only_a_changed_or_unusable_one_builds(self) -> None:
        checkout = self.components()
        lines = self.build_ok(checkout)
        self.assertEqual(sorted(self.ran()[:2]), ["notepad", "xserver"])
        self.assertEqual(self.ran()[2:], ["runtime"])
        self.assertEqual(len(self.entries()), 2, "both components it built are kept for every checkout")
        self.assertEqual(self.proofs(), [], "a diagnostic VM bundle writes no proof")
        self.assertIn("Building what this diagnostic VM bundle needs: build-xserver, build-app-notepad, "
                      "build-runtime.", lines)

        checkout.change("notepad.txt")
        self.build_ok(checkout)
        self.assertEqual(self.ran(), ["notepad", "runtime"])
        self.assertEqual((checkout.root / "target/release/Xwayland").read_bytes(), b"#!/bin/sh\nexit 0\n")
        payload = checkout.root / "target/seeddesk-app-targets/notepad/release/notepad"
        self.assertEqual(runtime_components.carried_identity(payload.read_bytes(), "notepad"), checkout.head)
        self.assertEqual(len(self.entries()), 3)

        # A kept output that no longer matches its recorded digest is a miss:
        # the X server builds again, while the app's new entry is taken.
        for entry in self.entries():
            stored = self.outputs / component_store.ENTRIES / entry / "Xwayland"
            if stored.exists():
                stored.chmod(0o755)
                atomic_file.write_bytes(stored, b"#!/bin/sh\nexit 1\n")
        checkout.change("runtime.txt")
        self.build_ok(checkout)
        self.assertEqual(self.ran(), ["xserver", "runtime"])
        self.assertEqual((checkout.root / "target/release/Xwayland").read_bytes(), b"#!/bin/sh\nexit 0\n")
        self.assertNotIn("check-a", self.ran(), "a VM bundle build runs no test")
        self.assertEqual(self.proofs(), [])

    def test_a_vm_bundle_carries_the_fault_executables_no_gate_hands_over(self) -> None:
        # A VM lab's fault profile boots the fault executables, so the bundle
        # is the runtime VM runs boot: the release runtime with them laid over.
        checkout = self.checkout(
            [self.component("build-xserver", "xserver", X_SERVER_BUILD),
             self.component("build-app-notepad", "notepad", f'python3 -B "{self.helper}" build'),
             _build_job("build-rust-mutator-fault", record("fault")),
             _build_job(test_job_gate.RUNTIME_JOB, record("runtime"),
                        depends_on=["build-xserver", "build-app-notepad"]),
             _build_job(test_job_gate.FAULT_RUNTIME_JOB, record("vm-runtime"),
                        depends_on=[test_job_gate.RUNTIME_JOB, "build-rust-mutator-fault"])],
            {"xserver.txt": ["build-xserver"], "notepad.txt": ["build-app-notepad"],
             "fault.txt": ["build-rust-mutator-fault"], "runtime.txt": [test_job_gate.RUNTIME_JOB]},
        )
        lines = self.build_ok(checkout)
        ran = self.ran()
        self.assertCountEqual(ran, ["fault", "notepad", "xserver", "runtime", "vm-runtime"])
        # Independent fault work may run before or after the release runtime;
        # each composer must still follow every job whose output it needs.
        for dependency, composer in (("xserver", "runtime"), ("notepad", "runtime"),
                                     ("runtime", "vm-runtime"), ("fault", "vm-runtime")):
            self.assertLess(ran.index(dependency), ran.index(composer), ran)
        self.assertIn("Building what this diagnostic VM bundle needs: build-xserver, build-app-notepad, "
                      "build-rust-mutator-fault, build-runtime, build-runtime-fault.", lines)
        self.assertEqual(self.proofs(), [], "a diagnostic VM bundle writes no proof")

    def test_changed_apps_are_built_and_staged_with_the_bundles_own_catalog(self) -> None:
        checkout = self.components()
        staged = []
        with mock.patch.object(test_job_gate, "stage_apps",
                               side_effect=lambda root, ids, head, vm_lab: staged.append((ids, head, vm_lab))), \
                mock.patch.object(test_job_gate, "hand_over_jobs", return_value=["build-app-notepad"]):
            self.build_ok(checkout, "apps notepad")
        self.assertEqual(self.ran(), ["notepad"], "no stable component and no composition is built")
        self.assertEqual(staged, [(["notepad"], checkout.head, True)])

    def test_a_vm_bundle_builds_and_stages_the_apps_of_the_repositories_the_chat_opened(self) -> None:
        # Asset-repo apps opened by the chat are built and staged in their own directory before
        # SeedDesk's runtime is planned, and that declaration never reaches any started job.
        checkout = self.components()
        handed_over = test_job_gate.hand_over_jobs
        asked = []

        def repository_jobs(definitions, hand_over, root, *, vm_lab=False):
            asked.append(hand_over)
            if hand_over == "apps clock lamp":
                return ["build-app-notepad"]
            return handed_over(definitions, hand_over, root, vm_lab=vm_lab)

        staged = []

        def stage(root, identifiers, *, staged_target):
            staged.append((identifiers, staged_target, self.ran(),
                           os.environ.get(test_job_gate.LAB_REPOSITORY_APPS_ENVIRONMENT)))
            return ["clock", "lamp"]

        # The second build takes the app from the runtime component store,
        # where the first kept it; only the runtime route composes anything.
        for hand_over, composes in (("runtime", True), ("none", False)):
            with self.subTest(hand_over=hand_over):
                asked.clear()
                staged.clear()
                with mock.patch.dict(os.environ, {test_job_gate.LAB_REPOSITORY_APPS_ENVIRONMENT: "clock lamp"}), \
                        mock.patch.object(test_job_gate, "hand_over_jobs", side_effect=repository_jobs), \
                        mock.patch.object(test_job_gate, "stage_repository_apps", side_effect=stage):
                    lines = self.build_ok(checkout, hand_over)
                self.assertEqual(asked[0], "apps clock lamp")
                self.assertEqual("runtime" in self.ran(), composes, self.ran())
                self.assertEqual(len(staged), 1)
                identifiers, staged_target, ran_before, declared = staged[0]
                self.assertEqual((identifiers, staged_target, declared),
                                 (["clock", "lamp"], test_job_gate.REPOSITORY_LAB_TARGET, None))
                self.assertNotIn("runtime", ran_before, "staged before SeedDesk's own runtime is built")
                self.assertIn("Building the apps of the asset repositories this chat opened, which its VM lab runs: "
                              "build-app-notepad.", lines)
                self.assertIn("The asset repositories' apps clock, lamp are staged for this diagnostic VM bundle at "
                              "their worktrees' exact commits.", lines)
                self.assertFalse((checkout.root / "target" / test_job_gate.REPOSITORY_PREVIEW_TARGET).exists(),
                                 "nothing a preview reads is staged")

    def test_a_vm_bundle_without_repository_apps_leaves_none_an_earlier_one_staged(self) -> None:
        checkout = self.components()
        write_file(checkout.root / "target" / test_job_gate.REPOSITORY_LAB_TARGET / "release/seeddesk-app-clock",
                   "an earlier bundle's clock\n")
        with mock.patch.object(test_job_gate, "stage_repository_apps") as stage:
            self.build_ok(checkout, "none")
        self.assertEqual(self.ran(), [], "a carried-over bundle with no repository apps builds nothing")
        stage.assert_not_called()
        self.assertFalse((checkout.root / "target" / test_job_gate.REPOSITORY_LAB_TARGET).exists())

    def test_a_preview_build_never_stages_the_labs_repository_apps(self) -> None:
        checkout = self.components()
        with mock.patch.dict(os.environ, {test_job_gate.LAB_REPOSITORY_APPS_ENVIRONMENT: "clock"}), \
                mock.patch.object(test_job_gate, "stage_repository_apps") as stage:
            self.build_ok(checkout, preview=True)
        stage.assert_not_called()

    def test_the_bundles_catalog_never_replaces_the_accepted_preview_catalog(self) -> None:
        checkout = self.components()
        head = checkout.head
        with mock.patch.object(app_catalog, "load_changed_apps", return_value=()):
            test_job_gate.stage_apps(checkout.root, ["gone"], head, vm_lab=True)
        target = checkout.root / "target"
        lab = read_json(target / app_catalog.LAB_CATALOG_TARGET / "seeddesk-app-catalog/catalog.json")
        self.assertEqual(lab["build_id"], head)
        self.assertFalse((target / app_catalog.PREVIEW_CATALOG_TARGET).exists())

    def test_a_preview_names_the_build_each_of_its_apps_carries(self) -> None:
        # Each preview catalog must match the exact build commit of its payloads: repo-only previews
        # emit one catalog for that repo commit, while mixed previews emit one catalog per build.
        checkout = self.components()
        head = git(checkout.root, "rev-parse", "HEAD")
        repository = checkout.root.parent / "our-apps"
        apps = {
            "hello": mock.Mock(identifier="hello", directory=repository / "hello"),
            "timer": mock.Mock(identifier="timer", directory=repository / "timer"),
            "notepad": mock.Mock(identifier="notepad", directory=checkout.root / "apps/notepad"),
        }
        single = (checkout.root / "target" / app_catalog.PREVIEW_CATALOG_TARGET / app_catalog.CATALOG_BINARY
                  / "catalog.json")
        named = []
        written = []
        for selected, expected, builds in (
            (["hello", "timer"], "c" * 40, {"c" * 40: ["hello", "timer"]}),
            (["hello", "notepad"], None, {"c" * 40: ["hello"], head: ["notepad"]}),
        ):
            # What an earlier gate of this checkout left.
            single.parent.mkdir(parents=True, exist_ok=True)
            atomic_file.write_text(single, "an earlier gate's catalog\n")
            with patch_attrs(
                app_catalog,
                load_changed_apps=lambda *_a, **_kw: tuple(apps[identifier] for identifier in selected),
                validate_artifacts=lambda *_a, **_kw: None,
                validate_artifact_build_identity=lambda *_a, **_kw: None,
                stage_artifacts=lambda *_a, **_kw: None,
                validate_staged_artifacts=lambda *_a, **_kw: None,
                app_build_id=lambda *_a, **_kw: "c" * 40,
                generate_catalog_outputs=lambda target, staged, build_id, app_only, root: named.append(build_id),
                generate_build_catalogs=lambda target, staged, root: written.append(
                    {build: [app.identifier for app in members] for build, members in staged.items()}),
            ), mock.patch.object(test_job_gate, "build_identity_root",
                                 side_effect=lambda root, directory: (
                                     repository if repository in directory.parents else root)):
                test_job_gate.stage_apps(checkout.root, selected, head)
            if expected is None:
                self.assertEqual(named, [], selected)
                self.assertFalse(single.exists(), selected)
            else:
                self.assertEqual(named.pop(), expected, selected)
            self.assertEqual(written.pop(), builds, selected)

    def test_the_repository_apps_a_gate_hands_over_are_its_alone_and_no_jobs(self) -> None:
        # The declaration names what this gate stages; no job it starts may
        # inherit it, or a gate a job runs would stage them too.
        seen = []

        def run(root, **arguments):
            seen.append((arguments["repository_apps"],
                         os.environ.get(test_job_gate.REPOSITORY_APPS_ENVIRONMENT)))
            return 0

        with mock.patch.dict(os.environ, {test_job_gate.REPOSITORY_APPS_ENVIRONMENT: "clock lamp"}), \
                mock.patch.object(test_job_gate, "run", side_effect=run):
            status = test_job_gate.main(["run", "--root", os.fspath(self.directory), "--hand-over", "runtime"])
        self.assertEqual(status, 0)
        self.assertEqual(seen, [(("clock", "lamp"), None)])

    def test_a_generation_previews_repository_apps_copied_out_beside_it_with_their_builds(self) -> None:
        # Fixture tests two repo apps at different commits, a SeedDesk-shadowed app (notepad), and a
        # removed app: only repo apps stage (copied from build payloads, one catalog per build)
        # under a directory generations ignore.
        checkout = self.components()
        target = checkout.root / "target"
        repository = checkout.root.parent / "our-apps"
        apps = {
            "hello": mock.Mock(identifier="hello", directory=repository / "hello", binary="hello"),
            "timer": mock.Mock(identifier="timer", directory=repository / "timer", binary="timer"),
            "notepad": mock.Mock(identifier="notepad", directory=checkout.root / "apps/notepad", binary="notepad"),
        }
        for app in apps.values():
            write_script(app_catalog.app_artifact(target, app), f"{app.identifier} payload\n")
        builds = {"hello": "c" * 40, "timer": "d" * 40}
        written = []
        with patch_attrs(
            app_catalog,
            load_changed_apps=lambda *_a, **_kw: tuple(apps.values()),
            validate_artifact_build_identity=lambda *_a, **_kw: None,
            app_build_id=lambda root, app: builds[app.identifier],
            generate_build_catalogs=lambda staged, members, root: written.append(
                (staged, {build: [app.identifier for app in apps_of_build]
                          for build, apps_of_build in members.items()})),
        ), mock.patch.object(test_job_gate, "build_identity_root",
                             side_effect=lambda root, directory: (
                                 repository if repository in directory.parents else root)):
            staged = test_job_gate.stage_repository_apps(checkout.root, ["hello", "timer", "notepad", "gone"])
            # A diagnostic VM bundle's are staged the same way, apart.
            lab_staged = test_job_gate.stage_repository_apps(checkout.root, ["hello", "timer"],
                                                             staged_target=test_job_gate.REPOSITORY_LAB_TARGET)
        self.assertEqual(staged, ["hello", "timer"])
        self.assertEqual(lab_staged, ["hello", "timer"])
        directory = target / test_job_gate.REPOSITORY_PREVIEW_TARGET
        lab = target / test_job_gate.REPOSITORY_LAB_TARGET
        self.assertEqual(written, [(directory, {"c" * 40: ["hello"], "d" * 40: ["timer"]}),
                                   (lab, {"c" * 40: ["hello"], "d" * 40: ["timer"]})])
        self.assertEqual(sorted(os.listdir(lab / "release")), ["seeddesk-app-hello", "seeddesk-app-timer"])
        self.assertEqual(sorted(os.listdir(directory / "release")), ["seeddesk-app-hello", "seeddesk-app-timer"])
        self.assertFalse((target / "release" / "seeddesk-app-hello").exists(), "nothing joins the generation")
        payload = directory / "release" / "seeddesk-app-hello"
        self.assertEqual(payload.stat().st_mode & 0o777, 0o755)
        built = app_catalog.app_artifact(target, apps["hello"])
        self.assertNotEqual(payload.stat().st_ino, built.stat().st_ino)
        with open(built, "w", encoding="utf-8") as rebuilt:  # atomic-write: exempt the in-place rewrite under test
            rebuilt.write("seeddesk's own hello\n")
        self.assertEqual(payload.read_text(), "hello payload\n")

    def test_handover_artifact_limits_follow_each_published_catalog(self) -> None:
        for route in ("registry", "repository", "vm"):
            for case in ("separate", "same", "source-size", "staged-size", "staged-total"):
                with self.subTest(route=route, case=case), tempfile.TemporaryDirectory() as temporary:
                    root = Path(temporary) / "checkout"
                    repository = Path(temporary) / "our-apps"
                    apps = tuple(mock.Mock(identifier=identifier, directory=repository / identifier,
                                           binary=identifier) for identifier in ("hello", "timer"))
                    builds = {"hello": "c" * 40, "timer": "d" * 40}
                    if case in ("same", "staged-total"):
                        builds["timer"] = builds["hello"]
                    for app in apps:
                        source = app_catalog.app_artifact(root / "target", app)
                        source.parent.mkdir(parents=True, exist_ok=True)
                        size = 8 if case == "staged-total" else 10
                        if case == "staged-size" and app.identifier == "timer":
                            size = 6
                        if case == "source-size" and app.identifier == "hello":
                            size = 13
                        atomic_file.write_bytes(source, b"x" * size)
                        source.chmod(0o755)

                    def identity(root, target, app, expected):
                        # Model a payload growing after source validation, so
                        # the staged-file check has to enforce both limits too.
                        if app.identifier == "hello" and case in ("staged-size", "staged-total"):
                            source = app_catalog.app_artifact(target, app)
                            extra = 3 if case == "staged-size" else 1
                            atomic_file.write_bytes(source, source.read_bytes() + b"x" * extra)
                            source.chmod(0o755)

                    catalogs, lab = mock.Mock(), mock.Mock()
                    with patch_attrs(
                        app_catalog,
                        MAX_APP_ARTIFACT_BYTES=12,
                        MAX_APP_ARTIFACTS_BYTES=16,
                        load_changed_apps=lambda *_a, **_kw: apps,
                        app_build_id=lambda root, app: builds[app.identifier],
                        validate_artifact_build_identity=identity,
                        generate_build_catalogs=catalogs,
                        generate_catalog_outputs=lambda *_a, **_kw: None,
                        generate_lab_catalog=lab,
                    ), mock.patch.object(test_job_gate, "build_identity_root", return_value=repository):
                        expected_error = None
                        if case in ("source-size", "staged-size"):
                            expected_error = ("staged artifact exceeds" if case == "staged-size"
                                              else "release artifact exceeds")
                        elif case != "separate" or route == "vm":
                            expected_error = ("staged app release artifacts total" if case == "staged-total"
                                              else "app release artifacts total")
                        outcome = (self.assertRaisesRegex(app_catalog.CatalogError, expected_error)
                                   if expected_error else nullcontext())
                        with outcome:
                            if route == "repository":
                                test_job_gate.stage_repository_apps(root, [app.identifier for app in apps])
                            else:
                                test_job_gate.stage_apps(root, [app.identifier for app in apps], "a" * 40,
                                                         vm_lab=route == "vm")
                        if expected_error:
                            catalogs.assert_not_called()
                            lab.assert_not_called()
                        else:
                            catalogs.assert_called_once()
                            self.assertEqual(catalogs.call_args.args[1], {builds[app.identifier]: (app,)
                                                                         for app in apps})
                            target = root / "target"
                            if route == "repository":
                                target /= test_job_gate.REPOSITORY_PREVIEW_TARGET
                            for app in apps:
                                self.assertEqual(app_catalog.staged_app_artifact(target, app).read_bytes(), b"x" * 10)

    def test_uncommitted_changes_build_nothing(self) -> None:
        checkout = self.components()
        atomic_file.write_text(checkout.root / "a.txt", "uncommitted\n")
        status, lines = self.build(checkout)
        self.assertEqual(status, test_job_gate.ERROR_STATUS)
        self.assertEqual(self.ran(), [])
        self.assertEqual(self.entries(), [])


class TraceTests(GateTestCase):
    def test_each_job_is_one_node_of_the_gate_trace_with_its_checks_below_it(self) -> None:
        trace = self.make_trace()
        check = textwrap.dedent(f"""\
            python3 -B -c '
            import sys
            sys.path.insert(0, "{SCRIPTS}")
            import job_trace
            with job_trace.span("fixture test", kind="tests", check="harness:fixture.test"):
                pass
            '""")
        checkout = self.checkout([job("tests-fixture", check, kind="tests")], {"a.txt": ["tests-fixture"]}, change=("a.txt",))
        with mock.patch.dict(os.environ, {"SEEDDESK_GATE_PROGRESS_DIRECTORY": os.fspath(trace)}), \
                mock.patch.object(test_job_gate, "ESTIMATE_SECONDS", 0.0):
            self.gate_ok(checkout)
        events = self.read_trace(trace)
        node = test_job_runner.job_node(test_job_model.Job("tests-fixture", "tests", "x", "x"))
        starts = {event["key"]: event for event in events if event["event"] == "start"}
        self.assertEqual((starts[node]["parent"], starts[node]["name"]), ("gate", "tests-fixture"))
        checks = [event for event in starts.values() if event.get("check") == "harness:fixture.test"]
        self.assertEqual(len(checks), 1)
        self.assertEqual(checks[0]["parent"], node)
        finishes = {event["key"]: event for event in events if event["event"] == "finish"}
        self.assertTrue(finishes[node]["success"])
        self.assertTrue(any(event["event"] == "estimate" for event in events))

    def test_the_gate_reports_its_attempt_and_writes_in_process_checks_json(self) -> None:
        import job_trace

        attempt = "e" * 32
        checkout = self.checkout([job("check-a", record("check-a"))], {"a.txt": ["check-a"]}, change=("a.txt",))
        with mock.patch.dict(os.environ, {job_trace.ATTEMPT_ENV: attempt}):
            self.gate_ok(checkout)
        # The gate reports only what it alone knows; SDScheduler counts the jobs of the request it follows.
        reports = self.scheduler.attempt_reports[attempt]
        self.assertEqual(reports[0], {"phase": "planning"})
        followed = [report for report in reports if report.get("request_id")]
        self.assertTrue(followed, reports)
        self.assertEqual(followed[0]["phase"], "running")
        self.assertEqual(reports[-1], {"phase": "finished", "request_id": followed[0]["request_id"],
                                       "outcome": "passed"},
                         "the last word still follows the gate's own request")
        self.assertTrue(all("jobs" not in report for report in reports), reports)
        checks_doc = read_json(checkout.root / ".artifacts/gate-progress" / attempt / "checks.json")
        self.assertEqual(checks_doc["attempt"], attempt)
        self.assertEqual(checks_doc["exit_status"], 0)
        self.assertEqual(checks_doc["jobs"]["ran"][0]["job"], "check-a")
        self.assertEqual(checks_doc["jobs"]["ran"][0]["outcome"], "passed")

    def test_a_gate_with_nothing_to_run_reports_what_earlier_gates_proved(self) -> None:
        import job_trace

        attempt = "d" * 32
        checkout = self.checkout([job("check-a", record("check-a"))], {"a.txt": ["check-a"]}, change=("a.txt",))
        self.gate_ok(checkout)
        with mock.patch.dict(os.environ, {job_trace.ATTEMPT_ENV: attempt}):
            self.gate_ok(checkout)
        # It submitted nothing, so its last word carries its whole count: the earlier gate's proof.
        self.assertEqual(self.scheduler.attempt_reports[attempt][-1],
                         {"phase": "finished", "proven_earlier": 1, "outcome": "passed"})

    def test_the_gate_ingests_sdscheduler_check_io_and_vm_run_telemetry_into_checks_json(self) -> None:
        import check_observation
        import job_trace

        attempt = "f" * 32
        check_cmd = textwrap.dedent(f"""\
            python3 -B -c '
            import json, os, sys
            from pathlib import Path
            sys.path.insert(0, "{SCRIPTS}")
            import atomic_file
            import job_trace
            with job_trace.span("fixture test", kind="tests", check="harness:fixture.test_ok"):
                pass
            with job_trace.span("non-tier", kind="tests", check="sdscheduler::internal_case"):
                pass
            out = Path(os.environ["SEEDDESK_JOB_OUTPUT_DIRECTORY"]) / "vm-runs.jsonl"
            atomic_file.write_text(out, json.dumps({{
                "mode": "full",
                "cases": ["boot"],
                "incarnation": 1,
                "drives": [{{"drive": "root", "written_bytes": 4096}}],
            }}) + "\\n")
            '""")
        checkout = self.checkout([job("tests-fixture", check_cmd, kind="tests")], {"a.txt": ["tests-fixture"]}, change=("a.txt",))
        with mock.patch.dict(os.environ, {job_trace.ATTEMPT_ENV: attempt}):
            self.gate_ok(checkout)
        checks_doc = read_json(checkout.root / ".artifacts/gate-progress" / attempt / "checks.json")
        # Valid check_history tier identities are kept; non-tier C++ names never poison checks.json.
        self.assertEqual(checks_doc["executed"], ["harness:fixture.test_ok"])
        ran = checks_doc["jobs"]["ran"][0]
        self.assertEqual(ran["job"], "tests-fixture")
        self.assertEqual(len(ran["vm_runs"]), 1)
        self.assertEqual(ran["vm_runs"][0]["mode"], "full")
        self.assertEqual(ran["vm_runs"][0]["drives"][0]["written_bytes"], 4096)

        collector = check_observation.Collector()
        collector.observe({"event": "job_planned", "at": 1.0, "job": "tests-a", "kind": "tests", "reasons": []})
        collector.observe_job_telemetry(
            "tests-a",
            {
                "ram_peak_bytes": 123456,
                "io": {"read_bytes": 100, "written_bytes": 200, "io_some_ms": 5},
                "checks": {
                    "executed": ["root:pkg::ok", "root:pkg::bad", "sdscheduler::ignored"],
                    "skipped": 2,
                    "unidentified": 1,
                    "failures": [{"check": "root:pkg::bad", "outcome": "failed", "lane": "Cargo test 0123456789abcdef",
                                  "repetition": 1, "offset_seconds": 0.5}],
                    "failed_steps": ["Cargo test 0123456789abcdef"],
                    "durations": {"root:pkg::ok": [0.25, 1], "sdscheduler::ignored": [0.1, 1]},
                },
            },
            at=2.0,
        )
        doc = collector.document(
            attempt=attempt, scope="full", exit_status=1, signal=None, truncated=False, host={}, durations=True
        )
        self.assertEqual(doc["executed"], ["root:pkg::bad", "root:pkg::ok"])
        self.assertEqual(doc["skipped"], 2)
        self.assertEqual(doc["unidentified"], 1)
        self.assertEqual(doc["failures"][0]["lane"], "tests-a > Cargo test")
        self.assertEqual(doc["failed_steps"], ["tests-a > Cargo test"])
        self.assertEqual(doc["durations"], {"root:pkg::ok": [0.25, 1]})
        self.assertEqual(doc["jobs"]["ran"][0]["memory_peak_bytes"], 123456)
        self.assertEqual(doc["jobs"]["ran"][0]["io"], {"read_bytes": 100, "written_bytes": 200, "io_some_ms": 5})

    def test_the_estimate_is_the_longest_chain_the_cpu_work_or_the_starts(self) -> None:
        definitions, problems = test_job_model.parse_definitions(json.dumps({
            "groups": {}, "hub_files": [],
            "jobs": [job("build", "x", kind="build", skip_hashing=True),
                     job("tests-a", "x", kind="tests", depends_on=["build"]),
                     job("tests-b", "x", kind="tests")],
        }).encode())
        self.assertEqual(problems, [])
        jobs = [test_job_gate.GateJob(item, None) for item in definitions.jobs]
        measured = {"build": {"seconds": 100, "cpu_seconds": 800},
                    "tests-a": {"seconds": 50, "cpu_seconds": 50},
                    "tests-b": {"seconds": 20, "cpu_seconds": 20}}
        self.assertEqual(test_job_gate.estimate_remaining(jobs, measured, definitions, cpus=4, target=0.5, now=0),
                         (800 + 50 + 20) / 2, "four CPUs kept half busy do 870 CPU seconds in 435 s")
        self.assertEqual(test_job_gate.estimate_remaining(jobs, measured, definitions, cpus=64, target=0.8, now=0),
                         150, "with room to spare the build and its tests are the longest chain")
        jobs[0].state, jobs[0].started = "running", 0.0
        self.assertEqual(test_job_gate.estimate_remaining(jobs, measured, definitions, cpus=64, target=0.8, now=60),
                         90, "a running job counts only what it still has to do")
        del measured["tests-b"]
        self.assertIsNone(test_job_gate.estimate_remaining(jobs, measured, definitions, cpus=4, target=0.8, now=0),
                          "a job that never ran has no known size")


class ObserverTests(GateTestCase):
    """What a gate tells its observers: what only it knows of its attempt, for
    SDScheduler's record a person is shown, and which jobs it had to run, why,
    and how each ended, for the check history."""

    def test_the_trace_says_which_jobs_ran_why_and_how_each_ended(self) -> None:
        import check_observation
        import job_trace

        checkout = self.checkout(
            [job("check-proven", record("check-proven")),
             job("check-a", record("check-a")),
             # check-b unlocks check-c, so it would rightly start first; it
             # runs after check-a, so its failure stops nothing but check-c.
             job("check-b", record("check-b") + "; exit 1", depends_on=["check-a"]),
             job("check-c", record("check-c"), depends_on=["check-b"])],
            {"p.txt": ["check-proven"], "a.txt": ["check-a"], "b.txt": ["check-b", "check-c"]},
        )
        checkout.change("p.txt")
        status, lines = self.gate(checkout)
        self.assertEqual(status, 0, lines)
        self.assertEqual(self.proofs(), ["check-proven"])
        checkout.change("a.txt", "b.txt")
        trace = self.make_trace()
        attempt = "f" * 32
        with mock.patch.dict(os.environ, {job_trace.DIRECTORY_ENV: os.fspath(trace),
                                          job_trace.ATTEMPT_ENV: attempt}):
            status, lines = self.gate(checkout)
        self.assertEqual(status, test_job_gate.FAILURE_STATUS, lines)
        events = self.read_trace(trace)

        collector = check_observation.Collector()
        for event in events:
            collector.observe(event)
        document = collector.document(attempt="attempt", scope="jobs", exit_status=status, signal=None,
                                      truncated=False, host={"oom_kills": 0, "free_bytes": 1}, durations=False)
        jobs = document["jobs"]
        self.assertEqual(jobs["proven_earlier"], 1, "the first gate's proof satisfied check-proven here")
        self.assertEqual(jobs["dropped"], 0)
        ran = {entry["job"]: entry for entry in jobs["ran"]}
        self.assertEqual(list(ran), ["check-a", "check-b", "check-c"], "in the order the gate planned them")
        changed = {"kind": "file", "change": "changed"}
        self.assertEqual(ran["check-a"]["reasons"], [{**changed, "subject": "a.txt"},
                                                     {"kind": "pulled", "subject": "check-b"}])
        self.assertEqual(ran["check-c"]["reasons"], [{**changed, "subject": "b.txt"}])
        self.assertEqual({name: entry["outcome"] for name, entry in ran.items()},
                         {"check-a": "passed", "check-b": "failed", "check-c": "not-run"},
                         "check-c waited on the job that failed, so the failure left it unstarted")
        self.assertIsInstance(ran["check-b"]["seconds"], float)
        self.assertIsNone(ran["check-c"]["seconds"], "a job that never ran took no time")
        last = dict(self.scheduler.attempt_reports[attempt][-1])
        self.assertIsInstance(last.pop("request_id"), int, "the last word follows the gate's own request")
        self.assertEqual(last, {"phase": "finished", "proven_earlier": 1, "outcome": "failed"},
                         "the gate's last word names the earlier proof and how it ended")

    def test_a_job_planned_with_more_reasons_than_an_event_holds_counts_the_rest(self) -> None:
        import job_trace

        definitions, problems = test_job_model.parse_definitions(json.dumps({
            "groups": {}, "hub_files": [], "jobs": [job("check-a", "x")],
        }).encode())
        self.assertEqual(problems, [])
        documents = tuple({"kind": "file", "subject": f"src/{'deep/' * 20}file-{index}.rs", "change": "changed"}
                          for index in range(40))
        gated = test_job_gate.GateJob(definitions.jobs[0], None, documents=documents)
        trace = self.make_trace()
        with mock.patch.dict(os.environ, {job_trace.DIRECTORY_ENV: os.fspath(trace)}):
            test_job_gate.observe_planned(gated)
        [event] = self.read_trace(trace)
        self.assertEqual(event["event"], "job_planned")
        kept = event["reasons"]
        self.assertLess(len(kept), test_job_gate.MAX_OBSERVED_REASONS, "the event had to stay small")
        self.assertEqual(kept, list(documents[:len(kept)]), "the first reasons are the ones kept")
        self.assertEqual(event["reasons_dropped"], len(documents) - len(kept), "and every other one is counted")
        self.assertLessEqual(len((trace / "events.jsonl").read_bytes()), job_trace.MAX_EVENT)


class CanonicalCollisionTests(GateTestCase):
    """A chat's broker found that canonical moved while the gate ran and the
    commit no longer merges into it, and wrote the gate a request saying so."""

    def request(self, head: str, merged_tree: str = "2" * 40, *, source_label: str | None = None) -> Path:
        path = self.directory / "canonical-collision.json"
        document = {
            "schema": test_job_gate.CANONICAL_COLLISION_SCHEMA, "head": head, "incoming": "1" * 40,
            "merged_tree": merged_tree, "conflicts": ["b.txt"], "conflict_count": 1,
        }
        if source_label is not None:
            document["source_label"] = source_label
        atomic_file.write_text(path, json.dumps(document) + "\n")
        return path

    def collide(self, checkout: Checkout, request: Path | None) -> tuple[int, list[str]]:
        variables = {} if request is None else {test_job_gate.CANONICAL_COLLISION_ENVIRONMENT: os.fspath(request)}
        with mock.patch.dict(os.environ, variables):
            return self.gate(checkout)

    def test_collision_text_names_the_parent_branch_and_legacy_requests_still_name_canonical(self) -> None:
        head = "a" * 40
        parent = "mutator/0123456789abcdef0123456789abcdef/chat-83"
        for source in [None, parent]:
            with self.subTest(source=source):
                collision = test_job_gate.read_canonical_collision(self.request(head, source_label=source), head)
                self.assertEqual(collision.source_label, source)
                self.assertEqual(collision.describe(), "Canonical" if source is None else
                                 f"Your parent chat's branch `{parent}`")
                expected = ("canonical moved while it ran, and this commit no longer merges into it"
                            if source is None else
                            f"your parent chat's branch `{parent}` moved while it ran, and this chat's work no "
                            "longer merges into it")
                self.assertEqual(test_job_gate.moved_while_gating([collision]), expected)
                repository = test_job_gate.CanonicalCollision("b" * 40, "c" * 40, 1, "our-apps")
                self.assertEqual(test_job_gate.moved_while_gating([collision, repository]),
                                 ("canonical" if source is None else f"your parent chat's branch `{parent}`")
                                 + " and our-apps's branch moved while it ran, and this chat's work no longer "
                                 "merges into them")

    def test_a_childs_gate_output_names_its_parent_branch(self) -> None:
        checkout = self.checkout([job("only", record("only"))], {"a.txt": ["only"]})
        head = checkout.change("a.txt")
        parent = "mutator/0123456789abcdef0123456789abcdef/chat-83"
        status, lines = self.collide(checkout, self.request(head, source_label=parent))
        self.assertEqual(status, test_job_gate.CANONICAL_MOVED_STATUS, lines)
        self.assertEqual(self.ran(), [])
        self.assertIn(f"Your parent chat's branch `{parent}` moved to 111111111111 while this gate ran, and "
                      f"{head[:12]} no longer merges into it (1 file conflicted). No further job starts.", lines)
        self.assertIn(f"The job gate stopped early: your parent chat's branch `{parent}` moved while it ran, "
                      "and this chat's work no longer merges into it. 1 job did not finish and stays pending.", lines)
        self.assertFalse(any("canonical moved" in line.lower() for line in lines), lines)

    def test_an_unusable_child_request_still_names_its_parent_branch(self) -> None:
        checkout = self.checkout([job("only", record("only"))], {"a.txt": ["only"]})
        head = checkout.change("a.txt")
        parent = "mutator/0123456789abcdef0123456789abcdef/chat-83"
        status, lines = self.collide(checkout, self.request("0" * 40, source_label=parent))
        self.assertEqual(status, 0, lines)
        self.assertEqual(self.ran(), ["only"])
        self.assertIn(f"The broker's request saying your parent chat's branch `{parent}` moved cannot be used: "
                      f"it is about commit 000000000000, not {head[:12]}. The gate goes on, and the broker decides "
                      "whether it accepts.", lines)

    def test_unknown_request_fields_are_ignored_and_a_bad_source_label_is_refused(self) -> None:
        head = "a" * 40
        request = self.request(head)
        document = json.loads(request.read_text())
        document["future_field"] = {"anything": True}
        atomic_file.write_text(request, json.dumps(document))
        self.assertEqual(test_job_gate.read_canonical_collision(request, head).describe(), "Canonical")
        document["source_label"] = 123
        atomic_file.write_text(request, json.dumps(document))
        with self.assertRaisesRegex(ValueError, "does not name the source"):
            test_job_gate.read_canonical_collision(request, head)

    def run_live_collision(
        self, checkout: Checkout, request: Path, document: dict, *, extra_env: dict[str, str],
    ) -> tuple[int, list[str], list[str]]:
        problems: list[str] = []

        def collide() -> None:
            # Once both jobs run, the broker writes its request; once the job
            # the merge changes is gone, the one it leaves alone may finish.
            deadline = time.monotonic() + 120
            try:
                try:
                    directory_watch.wait_until(
                        lambda: (self.marks / "kept-started").exists() and (self.marks / "changed-started").exists(),
                        seconds=120, what="both jobs started", watching=(self.marks,))
                except TimeoutError:
                    problems.append("the jobs never both started")
                    return
                pid = int((self.marks / "changed-pid").read_text())
                write_json(request, document, indent=None)
                if not directory_watch.await_exit(pid, seconds=max(0.0, deadline - time.monotonic())):
                    problems.append("the job the merge changes was never stopped")
                    return
            finally:
                (self.marks / "release").touch()

        thread = threading.Thread(target=collide)
        thread.start()
        try:
            with mock.patch.dict(os.environ, extra_env):
                status, lines = self.gate(checkout)
        finally:
            (self.marks / "release").touch()
            thread.join()
        return status, lines, problems

    def test_the_jobs_the_merge_changes_stop_and_the_others_finish_with_their_proofs(self) -> None:
        # `kept` reads a.txt, which only this chat changed, so its key is the
        # same after the merge; `changed` reads b.txt, which canonical changed
        # too; `later` would start once `kept` passed.
        checkout = self.checkout(
            [job("kept", 'touch "$MARKS/kept-started"; ' + directory_watch.await_command('"$MARKS/release"') + "; "
                 + record("kept")),
             job("changed", 'echo $$ > "$MARKS/changed-pid"; touch "$MARKS/changed-started"; exec sleep infinity'),  # atomic-write: exempt read only after the later touch of changed-started, which the collision waits for
             job("later", record("later"), depends_on=["kept"])],
            {"a.txt": ["kept", "later"], "b.txt": ["changed"]},
        )
        git(checkout.root, "checkout", "-q", "-b", "canonical")
        atomic_file.write_text(checkout.root / "b.txt", "canonical side\n")
        incoming = checkout.commit("canonical rewrites b.txt")
        git(checkout.root, "checkout", "-q", "main")
        head = checkout.change("a.txt", "b.txt")
        merge = subprocess.run(["git", "-C", os.fspath(checkout.root), "merge-tree", "--write-tree", "--no-messages",
                                head, incoming], capture_output=True, text=True, check=False)
        self.assertEqual(merge.returncode, 1, "the fixture must actually conflict: " + merge.stdout)
        request = self.directory / "canonical-collision.json"
        status, lines, problems = self.run_live_collision(
            checkout, request,
            {"schema": test_job_gate.CANONICAL_COLLISION_SCHEMA, "head": head, "incoming": incoming,
             "merged_tree": merge.stdout.splitlines()[0], "conflicts": ["b.txt"], "conflict_count": 1},
            extra_env={test_job_gate.CANONICAL_COLLISION_ENVIRONMENT: os.fspath(request)},
        )
        self.assertEqual(problems, [], lines)
        self.assertEqual(status, test_job_gate.CANONICAL_MOVED_STATUS, lines)
        self.assertEqual(self.ran(), ["kept"], "later must not start once canonical overtook the gate")
        self.assertEqual(self.proofs(), ["kept"], "only the job whose key the merge keeps proves anything")
        self.assertIn("Stopping the jobs that merge changes: changed.", lines)
        self.assertIn("Letting the jobs that merge leaves unchanged finish, so their proofs count after it: kept.",
                      lines)
        self.assertIn("The job gate stopped early: canonical moved while it ran, and this commit no longer merges "
                      "into it. 1 job passed here and keeps its proof; 2 jobs did not finish and stay pending.", lines)

    def test_a_gate_overtaken_before_its_first_job_starts_runs_nothing(self) -> None:
        checkout = self.checkout([job("only", record("only"))], {"a.txt": ["only"]})
        head = checkout.change("a.txt")
        status, lines = self.collide(checkout, self.request(head))
        self.assertEqual(status, test_job_gate.CANONICAL_MOVED_STATUS, lines)
        self.assertEqual(self.ran(), [])
        self.assertEqual(self.proofs(), [])
        self.assertTrue(lines[-1].endswith("1 job did not finish and stays pending."), lines)

    def test_a_request_about_another_commit_changes_nothing(self) -> None:
        checkout = self.checkout([job("only", record("only"))], {"a.txt": ["only"]})
        checkout.change("a.txt")
        status, lines = self.collide(checkout, self.request("0" * 40))
        self.assertEqual(status, 0, lines)
        self.assertEqual(self.ran(), ["only"])
        self.assertTrue(any("cannot be used: it is about commit 000000000000" in line for line in lines), lines)

    def test_without_a_request_the_gate_runs_as_it_always_did(self) -> None:
        checkout = self.checkout([job("only", record("only"))], {"a.txt": ["only"]})
        checkout.change("a.txt")
        status, lines = self.collide(checkout, self.directory / "never-written.json")
        self.assertEqual(status, 0, lines)
        self.assertEqual(self.ran(), ["only"])

    def repository_checkout(self) -> tuple[Checkout, Path, dict[str, str]]:
        """Fixture: SeedDesk (kept reading a.txt) beside an asset repo (check-app-lamp reading
        lamp/data.txt until stopped), both changed on the chat's branch from base.
        """

        checkout = self.checkout([], {})
        lamp_job = job("check-app-lamp", 'echo $$ > "$MARKS/changed-pid"; touch "$MARKS/changed-started"; '  # atomic-write: exempt read only after the later touch of changed-started, which the collision waits for
                       "exec sleep infinity")
        write_files(checkout.root, {
            "TestJobDefinitions.json": {
                "hub_files": [], "groups": {}, "app_facing_jobs": [],
                "app_job_slots": {"check-app-": "kept"},
                "jobs": [job("kept", 'touch "$MARKS/kept-started"; ' + directory_watch.await_command('"$MARKS/release"')
                             + "; " + record("kept"))],
            },
            "a.txt": "a\n",
            ".gitignore": "/.artifacts/\n/target/\n/app-repositories/\n",
            "tjm.json": {".gitignore": {"jobs": []}, "a.txt": {"jobs": ["kept"]}},
        })
        checkout.base = checkout.commit("definitions")
        repo, base = write_asset_repo(
            self.directory / "our-apps",
            {
                "tjm.json": "{}",
                "lamp/seeddesk-app.toml": "",
                "lamp/data.txt": "base\n",
                "lamp/TestJobDefinitions.json": {"jobs": [lamp_job]},
                "lamp/tjm.json": {"seeddesk-app.toml": {"jobs": ["check-app-lamp"]},
                                  "data.txt": {"jobs": ["check-app-lamp"]}},
            },
            commit_message="lamp",
        )
        host_input = write_host_repositories(self.directory / "app-repositories.json", [("our-apps", repo.root, base)])
        return checkout, repo.root, {app_location.HOST_REPOSITORIES_ENVIRONMENT: os.fspath(host_input)}

    def test_a_moved_repository_branch_stops_the_jobs_its_merge_changes_and_the_others_keep_their_proofs(self) -> None:
        checkout, repository, named = self.repository_checkout()
        git(repository, "checkout", "-q", "-b", "chat")
        write_file(repository / "lamp/data.txt", "the chat's side\n")
        chat_commit = commit_all(repository, "chat", allow_empty=False)
        git(repository, "checkout", "-q", "main")
        write_file(repository / "lamp/data.txt", "the repository's side\n")
        incoming = commit_all(repository, "landed", allow_empty=False)
        git(repository, "checkout", "-q", "chat")
        merge = subprocess.run(["git", "-C", os.fspath(repository), "merge-tree", "--write-tree", "--no-messages",
                                chat_commit, incoming], capture_output=True, text=True, check=False)
        self.assertEqual(merge.returncode, 1, "the fixture must actually conflict: " + merge.stdout)
        head = checkout.change("a.txt")
        request = self.directory / "repository-collision.json"
        status, lines, problems = self.run_live_collision(
            checkout, request,
            {"schema": test_job_gate.CANONICAL_COLLISION_SCHEMA, "head": head, "repository": "our-apps",
             "incoming": incoming, "merged_tree": merge.stdout.splitlines()[0],
             "conflicts": ["lamp/data.txt"], "conflict_count": 1},
            extra_env={**named, test_job_gate.REPOSITORY_COLLISION_ENVIRONMENT: os.fspath(request)},
        )
        self.assertEqual(problems, [], lines)
        self.assertEqual(status, test_job_gate.CANONICAL_MOVED_STATUS, lines)
        self.assertEqual(self.ran(), ["kept"])
        self.assertEqual(self.proofs(), ["kept"], "only the job whose key the merge keeps proves anything")
        self.assertIn(f"our-apps's branch moved to {incoming[:12]} while this gate ran, and this chat's work in "
                      "our-apps no longer merges into it (1 file conflicted). No further job starts.", lines)
        self.assertIn("Stopping the jobs that merge changes: check-app-lamp.", lines)
        self.assertIn("The job gate stopped early: our-apps's branch moved while it ran, and this chat's work no "
                      "longer merges into it. 1 job passed here and keeps its proof; 1 job did not finish and stays "
                      "pending.", lines)

    def test_a_request_of_the_wrong_kind_changes_nothing(self) -> None:
        checkout = self.checkout([job("only", record("only"))], {"a.txt": ["only"]})
        head = checkout.change("a.txt")
        # A canonical request naming a repository, and a repository request
        # naming none: neither says which tree the merge wrote.
        canonical = self.directory / "canonical-collision.json"
        atomic_file.write_text(canonical, json.dumps({
            "schema": test_job_gate.CANONICAL_COLLISION_SCHEMA, "head": head, "repository": "our-apps",
            "incoming": "1" * 40, "merged_tree": "2" * 40, "conflicts": [], "conflict_count": 1}) + "\n")
        repository = self.directory / "repository-collision.json"
        atomic_file.write_text(repository, json.dumps({
            "schema": test_job_gate.CANONICAL_COLLISION_SCHEMA, "head": head, "incoming": "1" * 40,
            "merged_tree": "2" * 40, "conflicts": [], "conflict_count": 1}) + "\n")
        with mock.patch.dict(os.environ, {test_job_gate.CANONICAL_COLLISION_ENVIRONMENT: os.fspath(canonical),
                                          test_job_gate.REPOSITORY_COLLISION_ENVIRONMENT: os.fspath(repository)}):
            status, lines = self.gate(checkout)
        self.assertEqual(status, 0, lines)
        self.assertEqual(self.ran(), ["only"])
        self.assertTrue(any("saying canonical moved cannot be used: it describes an asset repository rather than "
                            "canonical" in line for line in lines), lines)
        self.assertTrue(any("saying an asset repository's branch moved cannot be used: it does not name the "
                            "repository it describes" in line for line in lines), lines)


class CancellationTests(GateTestCase):
    def test_a_cancelled_gate_stops_every_running_job_and_leaves_nothing_behind(self) -> None:
        self.cancelled_gate(keep_going=False)

    def test_cancellation_also_stops_a_keep_going_gate(self) -> None:
        self.cancelled_gate(keep_going=True)

    def cancelled_gate(self, *, keep_going: bool) -> None:
        checkout = self.checkout(
            [job("long", 'echo $$ > "$MARKS/pid"; touch "$MARKS/started"; exec sleep infinity')],  # atomic-write: exempt read only after the later touch of started, which the test waits for
            {"a.txt": ["long"]},
        )
        checkout.change("a.txt")
        driver = textwrap.dedent(f"""\
            import sys
            sys.path.insert(0, {os.fspath(SCRIPTS)!r})
            import test_job_gate

            sys.path.insert(0, {os.fspath(ROOT / "tests" / "vm")!r})
            from pool_host_stand_in import StandInSDScheduler

            from process_scope import command_main
            with StandInSDScheduler().install():
                raise SystemExit(command_main(test_job_gate.main, ["run", "--root", {os.fspath(checkout.root)!r}, *{['--keep-going'] if keep_going else []!r}]))
        """)
        environment = {**os.environ, "SEEDDESK_GATE_BASE_OID": checkout.base,
                       STORE_ENVIRONMENT: os.fspath(self.store_directory)}
        process = subprocess.Popen([sys.executable, "-B", "-c", driver], env=environment,
                                   stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True)
        try:
            try:
                directory_watch.wait_until(
                    lambda: (self.marks / "started").exists() or process.poll() is not None,
                    seconds=120, what="the job's start", watching=(self.marks,), exits=(process.pid,))
            except TimeoutError:
                self.fail("the job never started")
            if not (self.marks / "started").exists():
                self.fail("the gate ended before its job started:\n" + process.communicate()[0])
            job_pid = int((self.marks / "pid").read_text())
            process.send_signal(signal.SIGTERM)
            output, _ = process.communicate(timeout=120)
        finally:
            if process.poll() is None:
                process.kill()
                process.wait()
        self.assertEqual(process.returncode, 128 + signal.SIGTERM, output)
        self.assertFalse(Path(f"/proc/{job_pid}").exists(), "the cancelled job's process is still running")
        self.assertEqual(self.proofs(), [])


class CanonicalRefreshTests(GateTestCase):
    """Clean-merge canonical refresh: a merge changing no job keys changes nothing; one changing any
    key stops running jobs, lets the broker merge, and replans from the merge.
    """

    def setUp(self) -> None:
        super().setUp()
        self.refresh = self.directory / "refresh"
        self.refresh.mkdir()

    def wait_for_passed_early_and_running_changed(self) -> None:
        # A command's output precedes reaping and durable proof publication.
        # Offering the merge then can interrupt it and legitimately run it twice.
        # The stand-in names each proven job in a file below the store after it records the proof.
        proven = self.store_directory / PROVEN_JOBS
        proven.mkdir(parents=True, exist_ok=True)
        directory_watch.wait_until(
            lambda: (self.marks / "changed-started").exists() and "early" in self.proofs(),
            seconds=120, what="early proven and changed running",
            watching=(self.marks, self.store_directory, proven))

    def test_a_started_command_does_not_count_as_a_passed_job(self) -> None:
        (self.marks / "changed-started").touch()
        atomic_file.write_text(self.marks / "ran", "early\n")

        def observe(predicate, **fields):
            self.assertEqual(self.ran(), ["early"])
            self.assertFalse(predicate(), "output alone admitted a canonical refresh")
            key = "e" * 64
            OfflineSDScheduler(self.store_directory).run("proofs", "record-job", document={"key": key})
            note_proven_job(self.store_directory, key, "early")
            self.assertTrue(predicate())
            self.assertIn(self.store_directory, fields["watching"])

        with mock.patch.object(directory_watch, "wait_until", side_effect=observe):
            self.wait_for_passed_early_and_running_changed()

    def chat(self, canonical_changes: str = "c.txt") -> tuple[Checkout, str, str]:
        """early reads a.txt (chat-only); changed reads b.txt (chat) and c.txt (canonical, waits
        unless $MARKS/go); other reads d.txt (untouched). main advances on canonical_changes.
        """

        checkout = self.checkout(
            [job("early", record("early")),
             job("changed", 'if [ -e "$MARKS/go" ]; then ' + record("changed")
                 + '; else touch "$MARKS/changed-started"; exec sleep infinity; fi'),
             job("other", record("other"))],
            {"a.txt": ["early"], "b.txt": ["changed"], "c.txt": ["changed"], "d.txt": ["other"]},
        )
        git(checkout.root, "checkout", "-q", "-b", "chat")
        head = checkout.change("a.txt", "b.txt")
        git(checkout.root, "checkout", "-q", "main")
        incoming = checkout.change(canonical_changes)
        git(checkout.root, "checkout", "-q", "chat")
        return checkout, head, incoming

    def offer(self, checkout: Checkout, sequence: int, head: str, incoming: str) -> None:
        tree = git(checkout.root, "merge-tree", "--write-tree", "--no-messages", head, incoming).splitlines()[0]
        atomic_file.write_text(self.refresh / test_job_gate.REFRESH_OFFER, json.dumps({
            "schema": test_job_gate.CANONICAL_REFRESH_SCHEMA, "sequence": sequence, "head": head,
            "incoming": incoming, "merged_tree": tree,
        }) + "\n")

    def answer(self, sequence: int) -> dict:
        path = self.refresh / test_job_gate.REFRESH_ANSWER

        def answered() -> bool:
            try:
                return json.loads(path.read_text()).get("sequence") == sequence
            except (OSError, ValueError):
                return False

        directory_watch.wait_until(answered, seconds=120, what="the gate's answer", watching=(self.refresh,))
        return json.loads(path.read_text())

    def conclude(self, sequence: int, outcome: str, head: str, reason: str = "") -> None:
        atomic_file.write_text(self.refresh / test_job_gate.REFRESH_OUTCOME, json.dumps({
            "schema": test_job_gate.CANONICAL_REFRESH_SCHEMA, "sequence": sequence, "outcome": outcome,
            "head": head, "reason": reason,
        }) + "\n")

    def refresh_gate(self, checkout: Checkout, broker, *, restart: bool = True) -> tuple[int, list[str], list[str]]:

        problems: list[str] = []

        def stand_in() -> None:
            try:
                broker()
            except Exception as error:  # noqa: BLE001 - reported by the test
                problems.append(repr(error))
            finally:
                # Whatever happened, the gate is never left waiting.
                (self.marks / "go").touch()
                if not (self.refresh / test_job_gate.REFRESH_OUTCOME).exists():
                    self.conclude(1, "declined", git(checkout.root, "rev-parse", "HEAD"), "the stand-in failed")

        thread = threading.Thread(target=stand_in)
        thread.start()
        try:
            with mock.patch.dict(os.environ, {test_job_gate.CANONICAL_REFRESH_ENVIRONMENT: os.fspath(self.refresh)}):
                status, lines = self.gate(checkout, mutator_branch="main")
                # Unit exchange tests continue from persisted proofs. The
                # subprocess restart tests separately prove fresh imports and
                # the shell's preflight/handoff continuation.
                while restart and status == test_job_gate.CANONICAL_MERGE_STATUS:
                    status, continued = self.gate(checkout, mutator_branch="main")
                    lines.extend(continued)
        finally:
            (self.marks / "go").touch()
            thread.join()
        return status, lines, problems

    def refresh_ok(self, checkout: Checkout, broker, *, restart: bool = True) -> list[str]:
        status, lines, problems = self.refresh_gate(checkout, broker, restart=restart)
        self.assertEqual(problems, [], lines)
        self.assertEqual(status, 0, lines)
        return lines

    def test_a_merge_that_changes_a_running_job_stops_it_and_the_gate_goes_on_with_the_merge(self) -> None:
        checkout, head, incoming = self.chat()
        answers: list[dict] = []

        def broker() -> None:
            self.wait_for_passed_early_and_running_changed()
            self.offer(checkout, 1, head, incoming)
            answers.append(self.answer(1))
            git(checkout.root, "merge", "-q", "--no-edit", incoming)
            (self.marks / "go").touch()
            self.conclude(1, "merged", git(checkout.root, "rev-parse", "HEAD"))

        trace = self.make_trace()
        with mock.patch.dict(os.environ, {"SEEDDESK_GATE_PROGRESS_DIRECTORY": os.fspath(trace)}):
            lines = self.refresh_ok(checkout, broker)
        events = self.read_trace(trace)
        projections = [event for event in events if event["event"] == "projection"]
        forecasts = [event for event in projections if event["updating"]]
        self.assertTrue(forecasts, "the offered tree is forecast before the merge")
        self.assertEqual(forecasts[0]["jobs"], dict(pending=1, running=0, passed=0, proven=1, failed=0))
        self.assertTrue(forecasts[0]["reset"])
        self.assertFalse(projections[-1]["updating"], "the fresh actual plan replaces the forecast")
        self.assertTrue(projections[-1]["reset"])
        merged = checkout.head
        self.assertEqual(git(checkout.root, "rev-parse", "HEAD^1", "HEAD^2").split(), [head, incoming])
        self.assertEqual([answer["answer"] for answer in answers], ["merge"])
        self.assertEqual(answers[0]["jobs"], ["changed"], "only the job whose key the merge changes")
        self.assertEqual(self.ran(), ["early", "changed"])
        self.assertEqual(self.proofs(), ["changed", "early"])
        self.assertIn("Stopping: changed.", lines)
        self.assertIn(f"Waiting for Mutator to merge canonical at {incoming[:12]} into this chat.", lines)
        self.assertIn(f"Mutator merged canonical at {incoming[:12]} into this chat as {merged[:12]}. The gate goes "
                      f"on with {merged[:12]}, and that merge is the commit it accepts once every pending job "
                      "passed; jobs that passed and that the merge leaves unchanged keep their proofs.", lines)
        self.assertIn(f"Test jobs for {merged[:12]} against its base {incoming[:12]}.", lines)
        self.assertIn("1 of 3 jobs is pending; 1 changed job was proven by earlier gates.", lines)

    def test_an_offer_before_the_first_job_merges_before_anything_runs(self) -> None:
        checkout, head, incoming = self.chat()
        self.offer(checkout, 1, head, incoming)

        def broker() -> None:
            self.answer(1)
            git(checkout.root, "merge", "-q", "--no-edit", incoming)
            (self.marks / "go").touch()
            self.conclude(1, "merged", checkout.head)

        lines = self.refresh_ok(checkout, broker)
        self.assertEqual(sorted(self.ran()), ["changed", "early"], "every job ran once, on the merge")
        self.assertFalse(any(line.startswith("Stopping:") for line in lines), lines)
        self.assertEqual(git(checkout.root, "rev-parse", "HEAD^2"), incoming)

    def test_a_merge_that_changes_none_of_the_gates_jobs_changes_nothing(self) -> None:
        checkout, head, incoming = self.chat(canonical_changes="d.txt")
        (self.marks / "go").touch()
        self.offer(checkout, 1, head, incoming)
        answers: list[dict] = []

        def broker() -> None:
            answers.append(self.answer(1))
            self.conclude(1, "declined", head, "nothing was asked")

        lines = self.refresh_ok(checkout, broker)
        self.assertEqual([answer["answer"] for answer in answers], ["unaffected"])
        self.assertEqual(checkout.head, head)
        self.assertEqual(sorted(self.ran()), ["changed", "early"])
        self.assertIn(f"Canonical moved to {incoming[:12]} while this gate ran, and it merges cleanly into "
                      f"{head[:12]}. The merge changes none of this gate's jobs, so the gate goes on with this "
                      "commit.", lines)

    def test_a_merge_the_broker_declines_leaves_the_gate_on_its_commit(self) -> None:
        checkout, head, incoming = self.chat()

        def broker() -> None:
            self.wait_for_passed_early_and_running_changed()
            self.offer(checkout, 1, head, incoming)
            self.answer(1)
            (self.marks / "go").touch()
            self.conclude(1, "declined", head, "this chat's worktree holds uncommitted changes")

        lines = self.refresh_ok(checkout, broker)
        self.assertEqual(checkout.head, head)
        self.assertEqual(sorted(self.ran()), ["changed", "early"])
        self.assertIn(f"Mutator did not merge canonical at {incoming[:12]} into this chat (this chat's worktree "
                      f"holds uncommitted changes). The gate goes on with {head[:12]}; jobs that passed keep "
                      "their proofs.", lines)

    def test_an_offer_the_gate_cannot_read_changes_nothing(self) -> None:
        checkout, head, _incoming = self.chat()
        (self.marks / "go").touch()
        write_json(self.refresh / test_job_gate.REFRESH_OFFER, {
            "schema": test_job_gate.CANONICAL_REFRESH_SCHEMA, "sequence": "first", "head": head,
        }, indent=None)
        lines = self.refresh_ok(checkout, lambda: None)
        self.assertIn("The broker's offer of a canonical that merges cleanly cannot be used: it does not name the "
                      "merge it offers. The gate goes on with this commit.", lines)
        self.assertFalse((self.refresh / test_job_gate.REFRESH_ANSWER).exists())

    def test_a_clean_merge_stops_only_affected_running_jobs_and_detaches_unaffected_ones(self) -> None:
        checkout, head, incoming = self.chat()
        self.offer(checkout, 1, head, incoming)
        stop_calls: list[tuple[int, list[str], bool]] = []
        cancel_calls: list[int] = []

        def fake_stop_jobs(req_id, jobs, *, stop_admission=False, **_kwargs):
            stop_calls.append((int(req_id), list(jobs), bool(stop_admission)))
            return {"done": True, "id": int(req_id), "stopped_queued": 0}

        def fake_cancel(req_id, **_kwargs):
            cancel_calls.append(int(req_id))
            return {"done": True, "id": int(req_id), "state": "cancelled"}

        def delayed_follow(req_id, *, on_line=None, on_event=None, on_poll=None, **_kwargs):
            del on_line
            self.offer(checkout, 1, head, incoming)
            if on_event is not None:
                on_event({"event": "job_started", "job": "early", "runner": "buildhost"})
                on_event({"event": "job_started", "job": "changed", "runner": "buildhost"})
            action = on_poll() if on_poll is not None else False
            self.assertEqual(action, "detach")
            return test_job_gate.sds.WaitOutcome(
                request_id=int(req_id), state="detached", verdict={}, cancelled_by_poll=True
            )

        def broker() -> None:
            answer = self.answer(1)
            self.assertEqual(answer["answer"], "merge")
            self.assertEqual(answer["jobs"], ["changed"])
            git(checkout.root, "merge", "-q", "--no-edit", incoming)
            self.conclude(1, "merged", git(checkout.root, "rev-parse", "HEAD"))

        # Offer arrives only after both jobs are started inside delayed_follow, so remove the pre-check offer
        # first and write it right before on_poll runs.
        (self.refresh / test_job_gate.REFRESH_OFFER).unlink()
        with patch_attrs(
            test_job_gate.sds,
            submit=lambda *_a, **_kw: {"done": True, "id": 77, "state": "active"},
            stop_jobs=fake_stop_jobs,
            cancel=fake_cancel,
            follow_wait=delayed_follow,
            supports_feature=lambda feat, **_k: feat in (
                "proof_store_owner", "job_events", sds.SELECTION_AUTHORITY_FEATURE),
        ):
            status, lines, problems = self.refresh_gate(checkout, broker, restart=False)

        self.assertEqual(problems, [], lines)
        self.assertEqual(status, test_job_gate.CANONICAL_MERGE_STATUS, lines)
        self.assertEqual(stop_calls, [(77, ["changed"], True)])
        self.assertEqual(cancel_calls, [])
        self.assertIn("Stopping: changed.", lines)
        self.assertIn("Letting the jobs that merge leaves unchanged finish, so their proofs count after it: early.",
                      lines)


# Plays a chat's gate and its broker for `scripts/check.sh`: while the gate
# "runs", it moves the checkout by each of FIXTURE_STEPS in turn, then passes.
# `merge` and `decline` write the broker's outcome as the broker does, whole.
ACCEPTANCE_GATE = textwrap.dedent("""\
    #!/bin/sh
    set -eu
    outcome() {
        [ -n "${SEEDDESK_GATE_CANONICAL_REFRESH:-}" ] || return 0
        file="$SEEDDESK_GATE_CANONICAL_REFRESH/outcome.json"
        printf '{"schema": 1, "sequence": %s, "outcome": "%s", "head": "%s", "reason": ""}\\n' \\
            "$1" "$2" "$(git rev-parse HEAD)" > "$file.new" && mv "$file.new" "$file"
    }
    for step in $FIXTURE_STEPS; do
        case "$step" in
            merge) git merge -q --no-edit "$FIXTURE_INCOMING"; outcome 1 merged ;;
            decline) outcome 2 declined ;;
            agent-merge) git merge -q --no-edit "$FIXTURE_INCOMING" ;;
            commit) git commit -q --allow-empty -m "made while the gate ran" ;;
            edit) echo "edited while the gate ran" >> chat.txt ;;  # atomic-write: exempt check.sh reads it after this stand-in exited
            reset) git reset -q --hard "$FIXTURE_INCOMING"; outcome 1 merged ;;
        esac
    done
""")


class CheckAcceptsTheMergeItsGateWentOnWithTests(unittest.TestCase):
    """Verifies real scripts/check.sh (fingerprint, snapshot check, test_job_gate.py merged) accepts
    a clean mid-gate broker merge while still refusing any other mid-gate checkout change.
    """

    def setUp(self) -> None:
        self.directory = temp_dir(self).resolve()
        self.repo = FixtureRepo(self.directory / "chat", user_name="Acceptance")
        self.root = self.repo.root
        copy_gate_scripts(self.root, "check.sh", stand_ins=("test-all.sh", "flake_gate.py"))
        self.repo.write_files({
            "scripts/test-all.sh": ACCEPTANCE_GATE,
            "scripts/flake_gate.py": "raise SystemExit(0)\n",
            ".gitignore": "/.artifacts/\n/target/\n",
            "chat.txt": "base\n",
            "canonical.txt": "base\n",
        }, executable=("scripts/test-all.sh",))
        self.base = self.repo.commit("base")
        self.repo.write("canonical.txt", "landed\n")
        self.incoming = self.repo.commit("landed on canonical")
        self.repo.checkout("chat", create=True, start_point=self.base)
        self.repo.write("chat.txt", "the chat's work\n")
        self.started = self.repo.commit("the chat's work")
        self.refresh = self.root / ".artifacts/gate-canonical/attempt-refresh"
        self.refresh.mkdir(parents=True)

    def check(self, *steps: str, refresh: bool = True) -> subprocess.CompletedProcess[str]:
        environment = {
            "PATH": "/usr/bin:/bin", "HOME": os.fspath(self.directory), "LANG": "C.UTF-8",
            "TMPDIR": os.fspath(self.directory), "GIT_CONFIG_NOSYSTEM": "1", "GIT_CONFIG_GLOBAL": "/dev/null",
            # The isolated build a chat's broker runs `make check` in.
            "SEEDDESK_MUTATOR_WORKTREE": os.fspath(self.root), "SEEDDESK_MUTATOR_BUILD_BROKER_ACTIVE": "1",
            "SEEDDESK_ISOLATED_VALIDATION": "1",
            "FIXTURE_STEPS": " ".join(steps), "FIXTURE_INCOMING": self.incoming,
        }
        if refresh:
            environment[test_job_gate.CANONICAL_REFRESH_ENVIRONMENT] = os.fspath(self.refresh)
        return subprocess.run([os.fspath(self.root / "scripts/check.sh")], cwd=self.root, env=environment,
                              capture_output=True, text=True, timeout=120)

    def assert_accepted(self, result: subprocess.CompletedProcess[str], head: str) -> None:
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn(f"Mutator revision {head} passed every pending acceptance job.", result.stdout)

    def assert_refused(self, result: subprocess.CompletedProcess[str], refusal: str, why: str = "") -> None:
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn(refusal, result.stderr)
        self.assertIn(why, result.stderr)
        self.assertNotIn("passed every pending acceptance job", result.stdout)

    def test_the_merge_the_gate_went_on_with_is_the_commit_accepted(self) -> None:
        result = self.check("merge")
        merged = git(self.root, "rev-parse", "HEAD")
        self.assertEqual(git(self.root, "rev-parse", "HEAD^1", "HEAD^2").split(), [self.started, self.incoming])
        self.assert_accepted(result, merged)
        self.assertIn(f"Mutator merged into this chat while its gate ran, and the gate went on with that merge: "
                      f"{merged[:12]} is the commit accepted.", result.stdout)

    def test_a_fast_forward_and_a_later_declined_merge_are_accepted_too(self) -> None:
        # The broker merges as the Mutator merges into any chat, so a chat
        # without commits of its own fast-forwards to canonical; and a merge
        # it declines after one it made names that earlier merge.
        git(self.root, "reset", "-q", "--hard", self.base)
        self.assert_accepted(self.check("merge", "decline"), self.incoming)
        self.assertEqual(git(self.root, "rev-parse", "HEAD"), self.incoming)

    def test_every_other_change_while_the_gate_ran_is_refused(self) -> None:
        moved = "The Mutator workspace changed while its acceptance gate was running; refusing to accept an " \
                "incoherent candidate."
        for steps, refresh, refusal, why in (
                (("commit",), True, moved, "Mutator made no merge for this gate"),
                (("agent-merge",), True, moved, "Mutator made no merge for this gate"),
                (("merge",), False, moved, "no merge was offered to this gate"),
                (("merge", "commit"), True, moved, "the last commit Mutator named for this gate to go on with"),
                (("reset",), True, moved, f"it does not contain {self.started[:12]}"),
                (("merge", "edit"), True, "A Mutator candidate must be a clean committed snapshot.", ""),
                (("edit",), True, "The checkout changed while its acceptance gate was running; refusing to "
                                  "publish artifacts from a mixed source state.", "")):
            with self.subTest(steps=steps, refresh=refresh):
                git(self.root, "reset", "-q", "--hard", self.started)
                (self.refresh / test_job_gate.REFRESH_OUTCOME).unlink(missing_ok=True)
                self.assert_refused(self.check(*steps, refresh=refresh), refusal, why)



class StandingClocks:
    """A gate's two clocks in a test (`test_job_gate.gate_clock`, `gate_wall`): time moves only where the test moves it."""

    def __init__(self):
        self.monotonic, self.wall = 100.0, 1794896153.0

    def advance(self, seconds):
        self.monotonic += seconds
        self.wall += seconds

    def patches(self):
        return (mock.patch.object(test_job_gate, "gate_clock", lambda: self.monotonic),
                mock.patch.object(test_job_gate, "gate_wall", lambda: self.wall))


class GateTimesTests(GateTestCase):
    def clocks(self):
        clocks = StandingClocks()
        for patch in clocks.patches():
            patch.start()
            self.addCleanup(patch.stop)
        return clocks

    def test_the_times_of_a_gates_steps_and_the_parts_of_each_acceptance_are_said_once(self):
        clocks = self.clocks()
        times = test_job_gate.GateTimes()
        times.steps["process"] = clocks.wall - 63.0
        times.mark("planning")
        clocks.advance(4.0)
        times.mark("chosen")
        clocks.advance(1.0)
        times.mark("submitted")
        clocks.advance(13.0)
        times.mark("first_start")
        clocks.advance(2.0)
        times.mark("first_start")
        lines = times.lines()
        self.assertEqual(len(lines), 1)
        self.assertIn("Gate steps:", lines[0])

    def test_a_gate_with_nothing_measured_says_nothing(self):
        self.assertEqual(test_job_gate.GateTimes().lines(), [])

    def test_the_diagnostics_tree_check_takes_and_keeps_its_passes_in_the_store_it_is_named(self):
        root, store = self.directory / "checkout", self.directory / "proofs"
        with mock.patch.object(test_job_gate.subprocess, "Popen") as started:
            test_job_gate.TreeCheck(root, store=store)
            test_job_gate.TreeCheck(root)
        named, named_private, unnamed, unnamed_private = (call.args[0] for call in started.call_args_list)
        check = [sys.executable, "-I", "-B", str(root / "scripts/test_jobs.py"), "--root", str(root), "check"]
        self.assertEqual(named, [*check, "--kept", str(store), "--kept-by", "the Full Repository diagnostic"])
        self.assertEqual(unnamed, check)
        # Beside it, keeping nothing whatever the store: no file names a private detail of this computer.
        private = [sys.executable, "-I", "-B", str(root / "scripts/private_terms_check.py"), "--root", str(root)]
        self.assertEqual((named_private, unnamed_private), (private, private))

    def test_a_job_never_sees_the_tree_checks_seconds(self):
        self.assertIn(test_job_gate.TREE_CHECK_ENVIRONMENT, test_job_runner.STRIPPED_ENVIRONMENT)


class SchedulerClientUnitTests(unittest.TestCase):
    def test_selection_queries_carry_their_options_and_read_their_answers(self):
        sent: list[dict] = []

        def fake_send(payload, **_kwargs):
            sent.append(dict(payload))
            if payload["command"] == "proof-status":
                return {"done": True, "proven": {"a" * 64: True, "b" * 64: False}}
            if payload["command"] == "flake-status":
                return {"done": True, "passes": {"c" * 64: 3}}
            if payload["command"] == "repository-acceptance":
                return {"done": True, "accepted_apps": ["clock"]}
            return {"done": True, "pending": []}

        root = temp_dir(self)
        with mock.patch.object(sds, "send_request", side_effect=fake_send):
            sds.plan(root, base="", failed=["check-a"], key_jobs=["build-a"], environments=True, root=root)
            sds.flake_plan(root, base="b" * 40, repairs='{"schema": 1}', gate_base="b" * 40, failed=["check-a"],
                           root=root)
            sds.submit(root, mode="pending", failed=["check-a"], root=root)
            proofs = sds.proof_status(["a" * 64, "b" * 64], root=root)
            flakes = sds.flake_status(["c" * 64, "d" * 64], root=root)
            accepted = sds.repository_acceptance("e" * 40, "our-apps", "f" * 40, ["clock", "dial"], root=root)
        plan, flake, submit = sent[0], sent[1], sent[2]
        self.assertEqual((plan["base"], plan["failed"], plan["key_jobs"], plan["environments"]),
                         ("", ["check-a"], ["build-a"], True))
        self.assertEqual((flake["repairs"], flake["gate_base"], flake["failed"]),
                         ('{"schema": 1}', "b" * 40, ["check-a"]))
        self.assertEqual((submit["mode"], submit["failed"]), ("pending", ["check-a"]))
        self.assertEqual(proofs, {"a" * 64: True, "b" * 64: False})
        self.assertEqual(flakes, {"c" * 64: 3, "d" * 64: 0})
        self.assertEqual(sent[-1]["apps"], ["clock", "dial"])
        self.assertEqual(accepted, {"clock"})

    def test_a_sandbox_that_reaches_no_scheduler_asks_through_its_build_broker(self):
        # A chat's sandbox reaches no SDScheduler socket: a read-only command goes to its build broker's client,
        # which prints the service's reply; a command that changes anything never does, and an error the
        # service gives is the caller's error as before.
        directory = temp_dir(self)
        asked = directory / "asked"
        client = write_script(
            directory / "client",
            "#!/usr/bin/python3\nimport json, sys\n"
            f"assert sys.argv[1:] == [{sds.BROKER_QUERY_ARGUMENT!r}]\n"
            "question = json.load(sys.stdin)\n"
            f"open({os.fspath(asked)!r}, 'a').write(json.dumps(question) + '\\n')\n"
            "if question.get('worktree') == '/elsewhere':\n"
            "    print(json.dumps({'done': True, 'error': 'no checkout of this chat'}))\n"
            "else:\n"
            "    print(json.dumps({'done': True, 'features': ['selection_authority_v2']}))\n",
        )
        broker = {sds.BROKER_CLIENT_ENV: os.fspath(client),
                  sds.BROKER_SOCKET_ENV: os.fspath(directory / "broker.sock"),
                  sds.SOCKET_ENV: os.fspath(directory / "no-scheduler.sock")}
        with mock.patch.dict(os.environ, broker):
            self.assertEqual(sds.status(root=directory, auto_start=True)["features"], ["selection_authority_v2"])
            with self.assertRaisesRegex(sds.SchedulerError, "no checkout of this chat"):
                sds.plan(Path("/elsewhere"), root=directory)
            with self.assertRaises(sds.SchedulerUnavailable):
                sds.cancel(1, root=directory)
        with mock.patch.dict(os.environ, {sds.SOCKET_ENV: os.fspath(directory / "no-scheduler.sock")}):
            os.environ.pop(sds.BROKER_CLIENT_ENV, None)
            with self.assertRaises(sds.SchedulerUnavailable):
                sds.status(root=directory, auto_start=False)
        self.assertEqual([json.loads(line)["command"] for line in asked.read_text().splitlines()],
                         ["status", "plan"])

    def test_the_admin_socket_lies_where_sdscheduler_puts_it(self) -> None:
        # SDScheduler's own configuration is the one authority on where its host-only admin socket and sandbox
        # socket second name lie; the Python client and the Rust copy (sdscheduler_ipc.rs) both follow it.
        checkout = Checkout(temp_dir(self), [job("check-a", record("check-a"))], {"a.txt": ["check-a"]})
        environment = {name: value for name, value in os.environ.items() if not name.startswith("SDSCHEDULER_")}
        completed = subprocess.run(
            [os.fspath(sdscheduler_program()), "--no-config", "--repo", os.fspath(checkout.root), "config", "--json"],
            capture_output=True, text=True, check=True, env=environment)
        configuration = json.loads(completed.stdout)
        admin = Path(configuration["admin_socket"]).resolve()
        socket = Path(configuration["socket"]).resolve()
        sandbox = Path(configuration["sandbox_socket"]).resolve()
        self.assertEqual(admin, sds.admin_socket_path(root=checkout.root, env={}).resolve())
        self.assertEqual(socket, sds.socket_path(root=checkout.root, env={}).resolve())
        rust = (ROOT / "crates/seeddesk-workflow/src/sdscheduler_ipc.rs").read_text(encoding="utf-8")
        constants = dict(re.findall(
            r'^pub const (ADMIN_SUBDIRECTORY|ADMIN_SOCKET_NAME|SOCKET_NAME|SANDBOX_SUBDIRECTORY): &str = "([^"]+)";$',
            rust, re.MULTILINE))
        self.assertEqual(set(constants),
                         {"ADMIN_SUBDIRECTORY", "ADMIN_SOCKET_NAME", "SOCKET_NAME", "SANDBOX_SUBDIRECTORY"})
        self.assertEqual(admin, socket.parent / constants["ADMIN_SUBDIRECTORY"] / constants["ADMIN_SOCKET_NAME"])
        self.assertEqual(sandbox, socket.parent / constants["SANDBOX_SUBDIRECTORY"] / constants["SOCKET_NAME"])

    def test_client_standing_priority_keep_going_socket_and_timeout(self) -> None:
        directory = temp_dir(self)
        # Fresh per-chat standing file is re-read on every submit without restart.
        standing_file = directory / "standing.json"
        write_json(standing_file, {"schema_version": 1, "queue": "main", "priority": [0, 0, -3]}, indent=None)
        self.assertEqual(sds.default_standing({sds.STANDING_FILE_ENV: os.fspath(standing_file)}), ("main", [0, 0, -3]))
        write_json(standing_file, {"schema_version": 1, "queue": "side", "priority": [0, 100, -1, -4]}, indent=None)
        self.assertEqual(sds.default_standing({sds.STANDING_FILE_ENV: os.fspath(standing_file)}),
                         ("side", [0, 100, -1, -4]))

        checkout = Checkout(directory, [job("check-a", record("check-a"))], {"a.txt": ["check-a"]})
        custom_state = directory / "custom-sds-state"
        self.assertEqual(
            sds.socket_path(checkout.root, {"SDSCHEDULER_STATE_DIR": os.fspath(custom_state)}),
            custom_state.resolve() / "socket",
        )

        sent_payloads: list[tuple[dict, float | None]] = []

        def fake_send(payload, *, timeout=30.0, **_kwargs):
            sent_payloads.append((dict(payload), timeout))
            return {"done": True, "id": 7, "state": "active"}

        with mock.patch.object(sds, "send_request", side_effect=fake_send):
            sds.submit(checkout.root, jobs=["check-a"], keep_going=False, root=checkout.root)
            sds.cancel(7, root=checkout.root, timeout=3.5)
        self.assertTrue(sent_payloads[0][0].get("stop_on_failure"), sent_payloads[0][0])
        self.assertEqual(sent_payloads[1][1], 3.5)

        standing_payloads: list[dict] = []

        def fake_standing_send(payload, **_kwargs):
            standing_payloads.append(dict(payload))
            return {"done": True, "id": len(standing_payloads), "state": "active"}

        with mock.patch.dict(os.environ, {sds.STANDING_FILE_ENV: os.fspath(standing_file)}), \
                mock.patch.object(sds, "send_request", side_effect=fake_standing_send):
            write_json(standing_file, {"schema_version": 1, "queue": "main", "priority": [0, 0, -2]}, indent=None)
            sds.submit(checkout.root, jobs=["check-a"], root=checkout.root)
            write_json(standing_file, {"schema_version": 1, "queue": "side", "priority": [0, 100, -1, -3]}, indent=None)
            sds.submit(checkout.root, jobs=["check-a"], root=checkout.root)
        self.assertEqual((standing_payloads[0]["queue"], standing_payloads[0]["priority"]), ("main", [0, 0, -2]))
        self.assertEqual((standing_payloads[1]["queue"], standing_payloads[1]["priority"]), ("side", [0, 100, -1, -3]))

        seen_roots: list[Path | None] = []
        with mock.patch.dict(os.environ, {sds.PLACED_ENV: ""}), patch_attrs(
            sds,
            inside_scheduler_job=lambda: False,
            run_adhoc=lambda *a, **kw: {"id": 9},
            follow_wait=lambda *a, **kw: sds.WaitOutcome(request_id=9, state="failed"),
            status=lambda *a, **kw: {"id": 9, "jobs": []},
            _print_job_log=lambda st, *, on_pass_full=True, root=None: seen_roots.append(root),
        ):
            rc = sds.main(["run", "--root", os.fspath(checkout.root), "--", "true"])
        self.assertEqual(rc, 1)
        self.assertEqual(seen_roots, [checkout.root.resolve()])

        # Guest planning input preparation uses a valid space-free SDScheduler label and history key.
        adhoc_calls: list[dict] = []
        with mock.patch.dict(os.environ, {sds.PLACED_ENV: ""}), patch_attrs(
            sds,
            inside_scheduler_job=lambda: False,
            run_adhoc=lambda *a, **kw: (adhoc_calls.append(dict(kw)), {"id": 1})[1],
            follow_wait=lambda *a, **kw: sds.WaitOutcome(request_id=1, state="passed"),
        ):
            self.assertTrue(test_job_gate.prepare_guest_planning_inputs(checkout.root, lambda _line: None))
        self.assertEqual(len(adhoc_calls), 1)
        self.assertNotIn(" ", adhoc_calls[0].get("label", ""))
        self.assertEqual(adhoc_calls[0].get("history_key"), "guest-planning-inputs")

        # `run --history-key` forwards the key to run_adhoc, which sends it only when set.
        run_payloads: list[dict] = []
        with mock.patch.dict(os.environ, {sds.PLACED_ENV: ""}), patch_attrs(
            sds,
            inside_scheduler_job=lambda: False,
            send_request=lambda msg, **kw: (run_payloads.append(dict(msg)), {"done": True, "id": 11})[1],
            follow_wait=lambda *a, **kw: sds.WaitOutcome(request_id=11, state="passed"),
        ):
            self.assertEqual(
                sds.main(["run", "--root", os.fspath(checkout.root), "--label", "vm-lab-setup",
                          "--history-key", "vm-lab-setup", "--", "true"]),
                0,
            )
            self.assertEqual(
                sds.main(["run", "--root", os.fspath(checkout.root), "--label", "focused", "--", "true"]),
                0,
            )
        self.assertEqual(run_payloads[0].get("history_key"), "vm-lab-setup")
        self.assertNotIn("history_key", run_payloads[1])


class DiagnosticEvidenceExportTests(unittest.TestCase):
    """Brokered diagnostics run outside the chat's sandbox (possibly remotely); .artifacts/ and
    failed VM artifacts must return bounded as evidence-only regardless of outcome, and only from a
    service that adds to .artifacts/ instead of replacing it.
    """

    RECORDING_CLIENT = (
        "import json, os, sys\n"
        "with open(os.environ['RECORD'], 'a', encoding='utf-8') as log:\n"
        "    log.write(json.dumps(sys.argv[1:]) + '\\n')\n"
    )

    def run_cli(self, root: Path, arguments: list[str], *, features: list[str],
                state: str = "passed", jobs: list[dict] | None = None) -> tuple[int, list[dict], list[dict], str]:
        submitted: list[dict] = []
        sent: list[dict] = []

        def fake_send(payload, **_kwargs):
            sent.append(dict(payload))
            if payload["command"] == "status" and "id" not in payload:
                return {"done": True, "features": features}
            if payload["command"] == "status":
                return {"done": True, "id": 9, "jobs": jobs or []}
            if payload["command"] == "fetch-artifacts":
                return {"done": True, "path": payload.get("dest"), "omitted_files": 1, "omitted_bytes": 7,
                        "omitted": [{"path": "guest.qcow2", "size": 7}]}
            return {"done": True}

        output = io.StringIO()
        with mock.patch.dict(os.environ, {sds.PLACED_ENV: ""}), patch_attrs(
            sds,
            inside_scheduler_job=lambda: False,
            send_request=fake_send,
            run_adhoc=lambda *a, **kw: (submitted.append(kw), {"id": 9})[1],
            follow_wait=lambda *a, **kw: sds.WaitOutcome(request_id=9, state=state),
            _print_job_log=lambda *a, **kw: None,
        ), redirect_stdout(output):
            status = sds.main(["run", "--root", os.fspath(root), *arguments, "--", "true"])
        return status, submitted, sent, output.getvalue()

    def test_a_diagnostic_brings_its_evidence_back_only_from_a_service_that_bounds_it(self) -> None:
        root = temp_dir(self).resolve()
        status, submitted, _sent, _output = self.run_cli(
            root, ["--export-evidence"], features=[sds.EVIDENCE_EXPORTS_FEATURE])
        self.assertEqual(status, 0)
        self.assertEqual(submitted[0]["export_paths"], [".artifacts"])
        self.assertEqual(submitted[0]["export_dir"], root)
        self.assertIs(submitted[0]["export_evidence_only"], True)
        self.assertEqual(tuple(submitted[0]["export_exclude"]), sds.DIAGNOSTIC_EVIDENCE_EXCLUDES)
        self.assertIn(".artifacts/fault-target", sds.DIAGNOSTIC_EVIDENCE_EXCLUDES)

        # An older service would replace the checkout's whole .artifacts and export only after a pass.
        status, submitted, _sent, output = self.run_cli(root, ["--export-evidence"], features=["read_log"])
        self.assertEqual(status, 0)
        self.assertEqual(submitted[0]["export_paths"], [])
        self.assertIs(submitted[0]["export_evidence_only"], False)
        self.assertIn("Restart SeedDesk", output)

        with redirect_stderr(io.StringIO()):
            status, submitted, _sent, _output = self.run_cli(
                root, ["--export-evidence", "--export", "target/release"],
                features=[sds.EVIDENCE_EXPORTS_FEATURE])
        self.assertEqual((status, submitted), (2, []))

        # The service's message names the request's fields; the client sends exclusions only with evidence.
        sent: list[dict] = []
        with mock.patch.object(sds, "send_request",
                               side_effect=lambda payload, **_kw: (sent.append(dict(payload)), {"id": 1})[1]), \
                mock.patch.object(sds, "require_background_work_for_heavy_job"):
            sds.run_adhoc(root, "true", export_paths=[".artifacts"], export_dir=root,
                          export_evidence_only=True, export_exclude=[".artifacts/fault-target"])
            sds.run_adhoc(root, "true", export_paths=["target/release"], export_dir=root,
                          export_exclude=[".artifacts/fault-target"])
        self.assertEqual(sent[0]["export_exclude"], [".artifacts/fault-target"])
        self.assertNotIn("export_exclude", sent[1])

    def test_a_commit_runs_alone_and_only_on_a_service_that_can(self) -> None:
        root = temp_dir(self).resolve()
        commit = "a" * 40
        evidence = root / ".artifacts/run"
        status, submitted, _sent, _output = self.run_cli(
            root, ["--commit", commit, "--export-evidence", "--export-dir", os.fspath(evidence)],
            features=[sds.EVIDENCE_EXPORTS_FEATURE, sds.RUN_COMMIT_FEATURE])
        self.assertEqual(status, 0)
        # The commit stands alone: clean, without this checkout's asset worktrees, its evidence where asked.
        self.assertEqual((submitted[0]["commit"], submitted[0]["dirty"], submitted[0]["assets"]), (commit, False, []))
        self.assertEqual(submitted[0]["export_dir"], evidence)

        # An older service would run the checkout instead; a short name or a dirty run is no commit.
        for arguments, features, message in (
                (["--commit", commit], [sds.EVIDENCE_EXPORTS_FEATURE], "Restart SeedDesk"),
                (["--commit", "abc123"], [sds.RUN_COMMIT_FEATURE], "full commit object name"),
                (["--commit", commit, "--dirty"], [sds.RUN_COMMIT_FEATURE], "--dirty")):
            error = io.StringIO()
            with self.subTest(arguments=arguments), redirect_stderr(error):
                status, submitted, _sent, _output = self.run_cli(root, arguments, features=features)
            self.assertEqual((status, submitted), (2, []))
            self.assertIn(message, error.getvalue())

        # Inside a job the command would run this checkout, not the commit: it is refused, never run.
        error = io.StringIO()
        with mock.patch.object(sds, "inside_scheduler_job", lambda: True), \
                mock.patch.object(sds.subprocess, "run") as run, redirect_stderr(error):
            status = sds.main(["run", "--root", os.fspath(root), "--commit", commit, "--", "true"])
        self.assertEqual(status, 2)
        run.assert_not_called()

        sent: list[dict] = []
        with mock.patch.object(sds, "send_request",
                               side_effect=lambda payload, **_kw: (sent.append(dict(payload)), {"id": 1})[1]), \
                mock.patch.object(sds, "require_background_work_for_heavy_job"):
            sds.run_adhoc(root, "true", commit=commit)
        self.assertEqual((sent[0]["commit"], sent[0]["dirty"]), (commit, False))

    def test_a_result_comes_back_whole_beside_the_evidence_only_from_a_service_that_can(self) -> None:
        root = temp_dir(self).resolve()
        take = ".artifacts/footage/take-1"
        status, submitted, _sent, _output = self.run_cli(
            root, ["--export-evidence", "--export-result", take],
            features=[sds.EVIDENCE_EXPORTS_FEATURE, sds.RESULT_EXPORTS_FEATURE], state="failed")
        self.assertEqual(status, 1)
        self.assertEqual(submitted[0]["export_results"], [take])
        self.assertEqual(submitted[0]["export_paths"], [".artifacts"])
        self.assertEqual(submitted[0]["export_dir"], root)
        self.assertIs(submitted[0]["export_evidence_only"], True)

        # An older service would drop the result with its workspace: nothing is submitted.
        error = io.StringIO()
        with redirect_stderr(error):
            status, submitted, _sent, _output = self.run_cli(
                root, ["--export-evidence", "--export-result", take], features=[sds.EVIDENCE_EXPORTS_FEATURE])
        self.assertEqual((status, submitted), (2, []))
        self.assertIn(f"cannot bring back {take} whole", error.getvalue())
        self.assertIn("Restart SeedDesk", error.getvalue())

        # The request names the results beside an evidence export, and results alone need their destination.
        sent: list[dict] = []
        with mock.patch.object(sds, "send_request",
                               side_effect=lambda payload, **_kw: (sent.append(dict(payload)), {"id": 1})[1]), \
                mock.patch.object(sds, "require_background_work_for_heavy_job"):
            sds.run_adhoc(root, "true", export_paths=[".artifacts"], export_dir=root, export_evidence_only=True,
                          export_results=[take])
            sds.run_adhoc(root, "true", export_dir=root, export_results=[take])
            with self.assertRaises(ValueError):
                sds.run_adhoc(root, "true", export_results=[take])
        self.assertEqual(sent[0]["export_results"], [take])
        self.assertIs(sent[0]["export_evidence_only"], True)
        self.assertEqual(sent[1]["export_results"], [take])
        self.assertEqual(sent[1]["export_dir"], os.fspath(root))
        self.assertNotIn("export_paths", sent[1])

    def test_a_failed_vm_jobs_kept_artifacts_come_back_bounded(self) -> None:
        root = temp_dir(self).resolve()
        jobs = [{"id": "adhoc vm", "state": "failed", "runner": "server-1", "vm_artifacts": "/kept/a"},
                {"id": "passed", "state": "passed", "vm_artifacts": "/kept/b"},
                {"id": "no-artifacts", "state": "failed"}]
        status, _submitted, sent, output = self.run_cli(
            root, ["--export-evidence"], features=[sds.EVIDENCE_EXPORTS_FEATURE], state="failed", jobs=jobs)
        self.assertEqual(status, 1)
        fetches = [payload for payload in sent if payload["command"] == "fetch-artifacts"]
        self.assertEqual([payload["job"] for payload in fetches], ["adhoc vm"])
        self.assertEqual(fetches[0]["dest"], os.fspath(root / ".artifacts/vm-failures/req-9-adhoc_vm"))
        self.assertEqual(fetches[0]["max_bytes"], sds.EVIDENCE_FETCH_MAX_BYTES)
        self.assertIn("Left 1 larger file(s) of them, 7 bytes, on server-1: guest.qcow2", output)

        # From an older service the fetch is the unbounded one it always was.
        _status, _submitted, sent, _output = self.run_cli(
            root / "older", [], features=["read_log"], state="failed", jobs=jobs[:1])
        fetches = [payload for payload in sent if payload["command"] == "fetch-artifacts"]
        self.assertEqual(len(fetches), 1)
        self.assertNotIn("max_bytes", fetches[0])

    def test_a_failed_gate_jobs_kept_artifacts_come_back_bounded(self) -> None:
        sent: list[dict] = []
        said: list[str] = []

        def send(payload, **_kwargs):
            sent.append(dict(payload))
            return {"done": True, "path": payload.get("dest"), "omitted_files": 1, "omitted_bytes": 7,
                    "omitted": [{"path": "guest.qcow2", "size": 7}]}

        root = temp_dir(self).resolve()
        with mock.patch.object(sds, "read_failed_log_text", return_value=(None, "")), \
                mock.patch.object(sds, "send_request", side_effect=send):
            test_job_gate._emit_gate_failure_diagnostics(
                root, "vm job", "vm-job", req_id=9,
                entry={"id": "vm-job", "state": "failed", "runner": "server-1", "vm_artifacts": "/kept/a"},
                log_tail_text=None, dest_dir=root / "runs", say=said.append)
        self.assertEqual([payload["command"] for payload in sent], ["fetch-artifacts"])
        self.assertEqual(sent[0]["dest"], os.fspath(root / "runs/vm-job/vm-artifacts"))
        self.assertEqual(sent[0]["max_bytes"], sds.EVIDENCE_FETCH_MAX_BYTES)
        self.assertIn("Left 1 larger file(s) of them, 7 bytes, on server-1: guest.qcow2", said)

    def test_a_failed_rust_jobs_kept_failure_evidence_comes_back_to_failure_evidence_dir(self) -> None:
        sent: list[dict] = []
        said: list[str] = []

        def send(payload, **_kwargs):
            sent.append(dict(payload))
            return {"done": True, "path": payload.get("dest"), "files": 2, "bytes": 128,
                    "omitted_files": 0, "omitted_bytes": 0, "omitted": []}

        root = temp_dir(self).resolve()
        with mock.patch.object(sds, "read_failed_log_text", return_value=(None, "")), \
                mock.patch.object(sds, "send_request", side_effect=send):
            test_job_gate._emit_gate_failure_diagnostics(
                root, "footage tests", "tests-root-footage-clients", req_id=11,
                entry={"id": "tests-root-footage-clients", "state": "failed", "runner": "server-1",
                       "vm_artifacts": "/kept/evidence-20261217-120000-run-1"},
                log_tail_text=None, dest_dir=root / "runs", say=said.append)
        self.assertEqual([payload["command"] for payload in sent], ["fetch-artifacts"])
        expected_dest = os.fspath(root / "runs/tests-root-footage-clients/failure-evidence")
        self.assertEqual(sent[0]["dest"], expected_dest)
        self.assertEqual(sent[0]["max_bytes"], sds.EVIDENCE_FETCH_MAX_BYTES)
        self.assertIn(f"Fetched failure artifacts of footage tests to {expected_dest}.", said)

    def test_a_refused_fetch_of_a_gate_jobs_kept_artifacts_is_said(self) -> None:
        said: list[str] = []
        root = temp_dir(self).resolve()
        with mock.patch.object(sds, "read_failed_log_text", return_value=(None, "")), \
                mock.patch.object(sds, "send_request", side_effect=sds.SchedulerError("refused for the test")):
            test_job_gate._emit_gate_failure_diagnostics(
                root, "vm job", "vm-job", req_id=9,
                entry={"id": "vm-job", "state": "failed", "runner": "server-1", "vm_artifacts": "/kept/a"},
                log_tail_text=None, dest_dir=root / "runs", say=said.append)
        self.assertIn("Could not fetch the kept failure artifacts of vm job: refused for the test", said)

    def test_focused_and_test_vm_ask_for_their_evidence(self) -> None:
        root = temp_dir(self).resolve()
        record = root.parent / (root.name + "-record.jsonl")
        self.addCleanup(lambda: record.unlink(missing_ok=True))
        copy_gate_scripts(root, "focused.sh", "test-vm.sh",
                          stand_ins=("sdscheduler_client.py", "cargo.sh", "app_catalog.py",
                                     "xwayland_server.py", "fault_runtime.py"))
        atomic_file.write_text(root / "scripts/sdscheduler_client.py", self.RECORDING_CLIENT)
        environment = {"PATH": "/usr/bin:/bin", "HOME": os.fspath(root), "LANG": "C.UTF-8",
                       "RECORD": os.fspath(record)}
        focused = subprocess.run(["/bin/sh", "scripts/focused.sh", "true"], cwd=root, env=environment,
                                 capture_output=True, text=True, timeout=60)
        self.assertEqual(focused.returncode, 0, focused.stderr)
        vm = subprocess.run(["/bin/sh", "scripts/test-vm.sh"], cwd=root, capture_output=True, text=True,
                            timeout=60, env={**environment, "VM_MODE": "full",
                                             "SEEDDESK_MUTATOR_WORKTREE": os.fspath(root),
                                             "SEEDDESK_MUTATOR_BUILD_BROKER_ACTIVE": "1",
                                             "SEEDDESK_ISOLATED_VALIDATION": "1"})
        self.assertEqual(vm.returncode, 0, vm.stderr)
        calls = [json.loads(line) for line in record.read_text().splitlines()]
        self.assertEqual([call[0] for call in calls], ["run", "run"])
        for call in calls:
            self.assertIn("--export-evidence", call)
            self.assertEqual(call[call.index("--root") + 1], os.fspath(root))


def _clean_sds_env(case: unittest.TestCase) -> None:
    enter_clean_environ(
        case,
        drop_names=(*sds.ATTEMPT_ID_ENVS, "SEEDDESK_GATE_LANDING"),
        drop_prefixes=("SEEDDESK_SDSCHEDULER_",),
    )


class RenamedQueueFieldTests(unittest.TestCase):
    """The queues were once named by an older field, which a service, a Mutator or another branch's client from
    before the rename still uses until nothing older runs ("Renamed queue fields" in
    docs/agents/reference/GATE_RESOURCE_SCHEDULING.md). No request may lose its queue or priority meanwhile."""

    def setUp(self) -> None:
        self.root = temp_dir(self)
        _clean_sds_env(self)

    def standing(self, document: dict) -> tuple[str, list[int]]:
        path = self.root / "standing.json"
        atomic_file.write_text(path, json.dumps(document))
        return sds.default_standing({sds.STANDING_FILE_ENV: os.fspath(path)})

    def test_an_older_mutators_standing_file_keeps_its_queue_and_place(self) -> None:
        self.assertEqual(self.standing({"schema_version": 1, sds.LEGACY_QUEUE_FIELD: "side", "priority": [0, 0, -4]}),
                         ("side", [0, 0, -4]))
        # Today's Mutator writes both; the current field decides.
        self.assertEqual(self.standing({"schema_version": 1, "queue": "main", sds.LEGACY_QUEUE_FIELD: "side",
                                        "priority": [0, 100, -1]}), ("main", [0, 100, -1]))

    def test_every_submit_run_and_prioritize_names_the_queue_under_both_fields(self) -> None:
        payloads: list[dict] = []

        def answer(payload, **_keywords):
            payloads.append(dict(payload))
            return {"id": len(payloads), "jobs": 1, "state": "waiting", "done": True}

        with mock.patch.object(sds, "send_request", side_effect=answer):
            sds.submit(self.root, jobs=["check-a"], root=self.root, queue="side", priority=[0, 0, -2])
            sds.run_adhoc(self.root, "true", kind="tests", label="probe", root=self.root, queue="side")
            sds.prioritize([{"id": 7, "queue": "side"}, {"id": 8, "priority": [0, 0, -1]}], root=self.root)
        submitted, ran, prioritized = payloads
        for message in (submitted, ran):
            self.assertEqual((message["queue"], message[sds.LEGACY_QUEUE_FIELD]), ("side", "side"))
        self.assertEqual(prioritized["updates"], [{"id": 7, "queue": "side", sds.LEGACY_QUEUE_FIELD: "side"},
                                                  {"id": 8, "priority": [0, 0, -1]}])

    def test_a_request_summary_names_its_queue_under_either_field(self) -> None:
        self.assertEqual(sds.request_queue({"queue": "side"}), "side")
        self.assertEqual(sds.request_queue({sds.LEGACY_QUEUE_FIELD: "side"}), "side")
        self.assertEqual(sds.request_queue({"queue": "main", sds.LEGACY_QUEUE_FIELD: "side"}), "main")
        self.assertIsNone(sds.request_queue({}))


class RuntimeBuildRequestTests(unittest.TestCase):

    def setUp(self) -> None:
        self.root = temp_dir(self) / "checkout"
        init_git_repo(self.root, user_name=None, user_email=None)
        # Only what a test names: no standing, attempt, chat or landing of the shell that runs it.
        _clean_sds_env(self)

    def test_make_build_asks_for_the_runtime_at_high_priority(self) -> None:
        # The shell asking for it may be a chat's or a gate's; the runtime build is neither's.
        unrelated = {sds.PRIORITY_ENV: "0,0,-16", sds.CHAT_ID_ENV: "a" * 32, sds.REQUEST_KIND_ENV: "gate",
                     "SEEDDESK_GATE_ATTEMPT_ID": "attempt-1"}
        for dirty in (False, True):
            with self.subTest(dirty=dirty):
                payloads: list[dict] = []

                def answer(payload, **_keywords):
                    payloads.append(dict(payload))
                    return {"id": len(payloads), "jobs": 1, "state": "waiting"}

                arguments = ["build-runtime", "--root", os.fspath(self.root), *(["--dirty"] if dirty else [])]
                with mock.patch.dict(os.environ, unrelated), \
                        mock.patch.object(sds, "send_request", side_effect=answer), \
                        mock.patch.object(sds, "follow_wait",
                                          return_value=sds.WaitOutcome(request_id=1, state="passed")), \
                        redirect_stdout(io.StringIO()):
                    self.assertEqual(sds.main(arguments), 0)
                self.assertEqual(len(payloads), 1)
                asked = payloads[0]
                self.assertEqual(asked["command"], "submit")
                self.assertEqual(asked["jobs"], ["build-runtime"])
                self.assertEqual((asked["queue"], asked["priority"]), ("main", [0, sds.TIER_HIGH_PRIORITY]))
                self.assertTrue(asked["ignore_proofs"])
                self.assertEqual(asked.get("dirty", False), dirty)
                self.assertEqual(asked.get("record_proofs", True), not dirty)
                self.assertEqual(asked["export_paths"], ["target/release"])
                self.assertEqual(asked["export_dir"], os.fspath(self.root.resolve()))
                for absent in ("category", "attempt_id", "chat_id", "request_kind"):
                    self.assertNotIn(absent, asked)

    def test_a_runtime_build_reports_how_it_ended(self) -> None:
        for state, status in (("passed", 0), ("failed", 1), ("cancelled", 2)):
            with self.subTest(state=state), \
                    mock.patch.object(sds, "send_request", return_value={"id": 3, "jobs": 1, "state": "waiting"}), \
                    mock.patch.object(sds, "follow_wait", return_value=sds.WaitOutcome(request_id=3, state=state)), \
                    mock.patch.object(sds, "status", return_value={"id": 3, "jobs": []}), \
                    redirect_stdout(io.StringIO()) as printed:
                self.assertEqual(sds.main(["build-runtime", "--root", os.fspath(self.root)]), status)
                self.assertIn(f"Request 3 {state}", printed.getvalue())
        with mock.patch.object(sds, "send_request", side_effect=sds.SchedulerUnavailable("no service")), \
                redirect_stderr(io.StringIO()) as complaint:
            self.assertEqual(sds.main(["build-runtime", "--root", os.fspath(self.root)]), 4)
        self.assertIn("no service", complaint.getvalue())


class GateIntegrationRegressionTests(GateTestCase):
    def status_lost_after_planning(self, req_id=None, **kwargs) -> dict:
        """SDScheduler answers what it supports, then its socket is gone for every request's status."""

        if req_id is None and not kwargs.get("attempt_id"):
            return self.scheduler.status(**kwargs)
        raise sds.SchedulerUnavailable("socket gone")

    def test_gate_exports_hand_over_dirty_assets_label_and_fail_closed_proofs(self) -> None:
        checkout = self.checkout(
            [job("check-a", record("check-a")),
             job(test_job_gate.RUNTIME_JOB, record("runtime"), kind="build", skip_hashing=True)],
            {"a.txt": ["check-a"], "runtime.txt": [test_job_gate.RUNTIME_JOB]},
        )
        atomic_file.write_text(checkout.root / ".gitignore", "/.artifacts/\n/target/\n/app-repositories/\n")
        checkout.base = checkout.commit("ignore app-repositories")
        checkout.change("a.txt", "runtime.txt")

        status, lines = self.gate(checkout, hand_over="runtime")
        self.assertEqual(status, 0, lines)
        self.assertEqual(len(self.scheduler.submissions), 2)
        self.assertEqual(self.scheduler.submissions[0]["export_paths"], ())
        self.assertIn("target/release", self.scheduler.submissions[1]["export_paths"])
        self.assertEqual(self.scheduler.submissions[1]["export_dir"], checkout.root)
        self.assertTrue(self.scheduler.submissions[1]["local_only"])

        repo, asset_base = write_asset_repo(self.directory / "dirty-asset-repo", {"tjm.json": "{}\n"}, user_name="Asset")
        repo.write("uncommitted.txt", "dirty\n")
        host_input = write_host_repositories(self.directory / "dirty-assets.json", [("dirty-apps", repo.root, asset_base)])
        checkout.change("a.txt")
        self.scheduler.submissions.clear()
        with mock.patch.dict(os.environ, {app_location.HOST_REPOSITORIES_ENVIRONMENT: os.fspath(host_input)}):
            status, lines = self.gate(checkout, store=False)
        self.assertEqual(status, 0, lines)
        self.assertTrue(self.scheduler.submissions[0]["dirty"], self.scheduler.submissions[0])

        # 4. Transient sds.status error must NOT fabricate "proven" or write proofs for waiting jobs.
        def fresh_checkout(name: str, jobs: list[dict], names: dict[str, list[str]]) -> Checkout:
            shutil.rmtree(self.store_directory, ignore_errors=True)
            sub = self.directory / name
            sub.mkdir()
            return Checkout(sub, jobs, names)

        checkout2 = fresh_checkout("sub2", [job("check-a", record("check-a"))], {"a.txt": ["check-a"]})
        checkout2.change("a.txt")
        with patch_attrs(sds, submit=lambda *a, **kw: {"id": 41, "state": "active"},
                         follow_wait=lambda *a, **kw: sds.WaitOutcome(request_id=41, state="passed"),
                         status=self.status_lost_after_planning):
            status, lines = self.gate(checkout2)
        self.assertEqual(self.proofs(), [], f"transient status error must not record unverified proof: {lines}")

        # 6. final_status entry exit==78 classifies host-unavailable even without failed_exits line.
        checkout4 = fresh_checkout("sub4", [job("check-a", "true")], {"a.txt": ["check-a"]})
        checkout4.change("a.txt")
        with patch_attrs(
            sds,
            submit=lambda *a, **kw: {"id": 42, "state": "active"},
            follow_wait=lambda *a, **kw: sds.WaitOutcome(request_id=42, state="failed"),
            status=lambda req_id=None, **kwargs: self.scheduler.status(**kwargs)
            if req_id is None else {"id": 42, "state": "failed",
                                    "jobs": [{"id": "check-a", "state": "failed", "exit": 78}]},
        ):
            status, lines = self.gate(checkout4)
        self.assertEqual(status, test_job_gate.HOST_UNAVAILABLE_STATUS, lines)

        ensure_text = (SCRIPTS / "sdscheduler-ensure.sh").read_text(encoding="utf-8")
        self.assertNotIn("--unit=sdscheduler.service", ensure_text)
        self.assertIn("flock", ensure_text)

        # 8. SDScheduler records every pass's proof, never one of a live-world check (skip_hashing, no build).
        checkout5 = fresh_checkout(
            "sub5",
            [job("osv-live", record("osv-live"), kind="check", skip_hashing=True),
             job("check-owned", record("check-owned"))],
            {"a.txt": ["osv-live", "check-owned"]},
        )
        checkout5.change("a.txt")
        status, lines = self.gate(checkout5)
        self.assertEqual(status, 0, lines)
        self.assertEqual(self.proofs(), ["check-owned"],
                         f"live-world skip_hashing check must never record a proof: {lines}")


class FollowWaitRecoveryTests(unittest.TestCase):
    def _serve_unix(self, sock_path: Path, handler):
        import socket as _socket
        import threading

        server = _socket.socket(_socket.AF_UNIX, _socket.SOCK_STREAM)
        server.bind(os.fspath(sock_path))
        server.listen(8)
        errors: list[BaseException] = []

        def _loop() -> None:
            try:
                handler(server)
            except BaseException as exc:
                errors.append(exc)
            finally:
                server.close()

        thread = threading.Thread(target=_loop, daemon=True)
        thread.start()
        return thread, errors

    def _run_scripted_wait(
        self, sock_path: Path, req_id: int, exchanges: list[tuple[str | None, dict | None, list[dict]]],
        *, on_line=None, on_event=None, reconnect_delays: tuple[float, ...] | None = (0.0, 0.01),
    ):
        def serve(server) -> None:
            for expected_cmd, expected_fields, messages in exchanges:
                conn, _ = server.accept()
                with conn:
                    req = json.loads(conn.makefile("rb").readline())
                    if expected_cmd is not None:
                        self.assertEqual(req["command"], expected_cmd)
                    for key, value in (expected_fields or {}).items():
                        self.assertEqual(req[key], value)
                    for msg in messages:
                        conn.sendall((json.dumps(msg) + "\n").encode("utf-8"))

        thread, errors = self._serve_unix(sock_path, serve)
        kwargs: dict[str, object] = {"sock_path": sock_path, "cancel_on_signal": False}
        if on_line is not None:
            kwargs["on_line"] = on_line
        if on_event is not None:
            kwargs["on_event"] = on_event
        if reconnect_delays is not None:
            kwargs["_reconnect_delays"] = reconnect_delays
        try:
            return sds.follow_wait(req_id, **kwargs)
        finally:
            thread.join(timeout=5.0)
            self.assertEqual(errors, [])

    def test_follow_wait_reconnects_deduplicates_replay_and_recovers_persisted_verdict(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)

            # 1. Mid-stream EOF while request is still active: follow_wait reconnects, skips duplicate
            #    replayed events, and finishes cleanly on the final verdict.
            seen_events: list[dict] = []
            seen_lines: list[str] = []
            outcome = self._run_scripted_wait(
                directory / "active.sock", 11,
                [
                    ("wait", None, [
                        {"line": "Request 11 is active: 1 running, 1 queued"},
                        {"event": "job_started", "job": "build-a", "runner": "local", "line": "Starting build-a on local"},
                        {"event": "job_finished", "job": "build-a", "state": "passed", "exit": 0, "runner": "local",
                         "line": "Finished build-a (exit 0, 1.2 s)"},
                    ]),
                    ("wait", None, [
                        {"line": "Request 11 is active: 1 passed, 1 running"},
                        {"event": "job_finished", "job": "build-a", "state": "passed", "exit": 0, "runner": "local",
                         "replay": True, "line": "Finished build-a (exit 0)"},
                        {"event": "job_started", "job": "tests-a", "runner": "local", "replay": True,
                         "line": "Running tests-a on local"},
                        {"event": "job_finished", "job": "tests-a", "state": "passed", "exit": 0, "runner": "local",
                         "line": "Finished tests-a (exit 0, 0.5 s)"},
                        {"done": True, "id": 11, "state": "passed"},
                    ]),
                ],
                on_line=seen_lines.append, on_event=seen_events.append,
            )
            self.assertEqual(outcome.state, "passed")
            finished_jobs = [ev["job"] for ev in seen_events if ev.get("event") == "job_finished"]
            self.assertEqual(finished_jobs, ["build-a", "tests-a"])
            self.assertEqual(sum(1 for ln in seen_lines if ln.startswith("Request 11 is ")), 1)

            # 2. Mid-stream EOF after which request already ended: reconnect receives persisted verdict,
            #    fetches status(req_id), and synthesizes unseen failed prerequisite + blocked jobs without
            #    duplicating already-seen jobs.
            ended_events: list[dict] = []
            ended_outcome = self._run_scripted_wait(
                directory / "ended.sock", 542,
                [
                    (None, None, [{
                        "event": "job_finished", "job": "build-first", "state": "failed", "exit": 1,
                        "runner": "local", "log_tail": "first error\n",
                        "line": "Failed build-first (exit 1, 2.0 s)",
                    }]),
                    ("wait", None, [{"done": True, "id": 542, "state": "failed"}]),
                    ("status", {"id": 542}, [{
                        "done": True, "id": 542, "state": "failed",
                        "jobs": [
                            {"id": "build-first", "state": "failed", "exit": 1, "runner": "local", "log_tail": "first error\n"},
                            {"id": "build-second", "state": "failed", "exit": 2, "runner": "remote-1", "log_tail": "second error\n"},
                            {"id": "tests-dep#run-1", "state": "blocked", "runner": ""},
                        ],
                    }]),
                ],
                on_event=ended_events.append,
            )
            self.assertEqual(ended_outcome.state, "failed")
            self.assertEqual(ended_outcome.failed_exits, {"build-first": 1, "build-second": 2})
            self.assertIn("tests-dep#run-1", ended_outcome.blocked_reasons)
            by_job = [(ev.get("event"), ev.get("job"), ev.get("log_tail", "")) for ev in ended_events]
            self.assertEqual(by_job, [
                ("job_finished", "build-first", "first error\n"),
                ("job_finished", "build-second", "second error\n"),
                ("job_blocked", "tests-dep#run-1", ""),
            ])

            with self.assertRaises(sds.SchedulerUnavailable):
                self._run_scripted_wait(directory / "gone.sock", 999, [(None, None, [])])

            with self.assertRaises(sds.SchedulerError) as ctx:
                self._run_scripted_wait(
                    directory / "unknown.sock", 777,
                    [(None, None, []), (None, None, [{"error": "There is no request 777", "unknown": True}])],
                )
            self.assertIn("777", str(ctx.exception))

            # 4. Job-level error fields on `job_finished` events (cancellation, OOM, time limit)
            #    must be delivered as ordinary events rather than raising SchedulerError as if the
            #    wait stream had a protocol failure.
            cancel_events: list[dict] = []
            cancel_outcome = self._run_scripted_wait(
                directory / "job-error.sock", 701,
                [("wait", None, [
                    {"line": "Cancelling"},
                    {"event": "job_finished", "job": "build-app-calculator", "state": "failed", "exit": 1,
                     "runner": "remote-1", "error": "Unit stopped on cancellation",
                     "line": "Failed build-app-calculator (exit 1, 2.0 s)"},
                    {"done": True, "id": 701, "state": "cancelled"},
                ])],
                on_event=cancel_events.append, reconnect_delays=None,
            )
            self.assertEqual(cancel_outcome.state, "cancelled")
            self.assertEqual(len(cancel_events), 1)
            self.assertEqual(cancel_events[0].get("error"), "Unit stopped on cancellation")

            # 5. Reconnect status reconciliation with a job-level `error` field must also
            #    synthesize cleanly without raising SchedulerError.
            recon_events: list[dict] = []
            recon_outcome = self._run_scripted_wait(
                directory / "recon-error.sock", 702,
                [
                    (None, None, []),
                    (None, None, [{"done": True, "id": 702, "state": "failed"}]),
                    ("status", None, [{
                        "done": True, "id": 702, "state": "failed",
                        "jobs": [{"id": "tests-oom", "state": "failed", "exit": 137, "runner": "local",
                                  "error": "tests-oom reached its memory ceiling of 1 GiB"}],
                    }]),
                ],
                on_event=recon_events.append,
            )
            self.assertEqual(recon_outcome.state, "failed")
            self.assertEqual(len(recon_events), 1)
            self.assertIn("memory ceiling", str(recon_events[0].get("error", "")))

    def test_line_regexes_match_replay_and_scientific(self) -> None:
        m_running = sds._STARTING_RE.match("Running vm-desktop-services on buildhost@192.0.2.10")
        self.assertIsNotNone(m_running)
        self.assertEqual(m_running.groups(), ("vm-desktop-services", "buildhost@192.0.2.10"))
        m_sci = sds._FINISHED_RE.match("Finished py-quick (exit 0, 5.2e-05 s)")
        self.assertIsNotNone(m_sci)
        self.assertAlmostEqual(float(m_sci.group(2)), 5.2e-05)

        captured: list[dict] = []

        def fake_send(payload, **_kwargs):
            captured.append(dict(payload))
            return {"done": True, "id": 99, "state": "active"}

        with mock.patch.dict(os.environ, {"SEEDDESK_GATE_ATTEMPT_ID": "attempt-abc-123"}, clear=False), \
                mock.patch.object(sds, "send_request", side_effect=fake_send):
            sds.submit(Path("/tmp"), jobs=["check-a"])
            sds.run_adhoc(Path("/tmp"), "true")
            sds.cancel(99, wait=False)
        self.assertEqual(captured[0]["attempt_id"], "attempt-abc-123")
        self.assertEqual(captured[1]["attempt_id"], "attempt-abc-123")
        self.assertEqual(captured[2], {"command": "cancel", "id": 99, "wait": False})

    def test_diagnostics_compiler_blocks_zero_byte_fallback_and_remote_pass_output(self) -> None:
        from test_failure_diagnostics import FailureLog

        clippy_sample = (
            "   Compiling seeddesk-core v0.1.0\n"
            "error[E0425]: cannot find type `PathBuf` in this scope\n"
            "    --> crates/seeddesk-core/src/dbus.rs:4142:43\n"
            "     |\n"
            "4142 | pub fn socket_of(address: &str) -> Result<PathBuf> {\n"
            "     |                                           ^^^^^^^\n"
            "\n"
            "error: could not compile `seeddesk-core` (lib) due to 1 previous error\n"
            "Compiler cache evidence: {\"huge\": true}\n"
        )
        diag = FailureLog.from_text(clippy_sample, Path("clippy.log"))
        blocks = diag.blocks("clippy-seeddesk-desktop")
        self.assertEqual(len(blocks), 1)
        self.assertIn("Failed test diagnostic: rustc E0425:", blocks[0])
        self.assertIn("crates/seeddesk-core/src/dbus.rs:4142:43", blocks[0])
        self.assertNotIn("Compiler cache evidence", blocks[0])

        cpp_sample = (
            "Diff in /mnt/sds/worktree/src/main.rs at line 12:\n"
            "-fn old() {}\n"
            "+fn new() {}\n\n"
            "[FAIL] sdscheduler::sample_case: expected 1 == 2\n"
        )
        cpp_diag = FailureLog.from_text(cpp_sample, Path("fmt-cpp.log"))
        cpp_blocks = cpp_diag.blocks("mixed")
        self.assertEqual(len(cpp_blocks), 2)
        self.assertIn("rustfmt diff:", cpp_blocks[0])
        self.assertIn("sdscheduler::sample_case", cpp_blocks[1])

        # 2. read_failed_log_text skips 0-byte local_log files and prefers read_log() (256 KiB) over log_tail.
        root = temp_dir(self)
        zero_log = write_file(root / "zero.log", b"")
        with mock.patch.object(sds, "read_log", return_value="full 256k log from read-log\nerror[E0425]: PathBuf\n") as read_mock:
            path, text = sds.read_failed_log_text(
                root,
                "clippy-demo",
                req_id=749,
                entry={"local_log": str(zero_log), "runner": "buildhost", "log_tail": "short fallback"},
            )
        read_mock.assert_called_once()
        self.assertIsNotNone(path)
        self.assertNotEqual(path, zero_log)
        self.assertIn("full 256k log from read-log", text)

        # 3. _print_job_log prints FULL remote passed output (no 200-line truncation).
        big_pass_output = "\n".join(f"pass-line-{i}" for i in range(260)) + "\n"
        out = io.StringIO()
        with mock.patch.object(sds, "read_log", return_value=big_pass_output), redirect_stdout(out):
            sds._print_job_log(
                {"id": 753, "jobs": [{"id": "focused", "state": "passed", "runner": "buildhost", "log": "/remote/x.log"}]},
                on_pass_full=True,
                root=root,
            )
        printed = out.getvalue()
        self.assertIn("pass-line-0\n", printed)
        self.assertIn("pass-line-259\n", printed)

        # 4. Sandboxed _deposit_component never prints false "could not be kept" on an empty caller worktree.
        store_dir = root / "comp-store"
        store_dir.mkdir()
        words = test_job_gate._deposit_component(
            root, "build-xserver", "a" * 64, "0" * 40, store_dir, None, sandboxed=True
        )
        self.assertEqual(words, "")


class SdSchedulerEnsureRaceTests(unittest.TestCase):
    def _make_fake_repo(self, root: Path, binary_source: str) -> tuple[Path, Path]:
        repo = root / "repo"
        (repo / "scripts").mkdir(parents=True)
        (repo / "target" / "release").mkdir(parents=True)
        (repo / ".git" / "seeddesk" / "sdscheduler").mkdir(parents=True)
        for name in ("sdscheduler-ensure.sh", "wait_until.py", "process_scope.py"):
            shutil.copy2(SCRIPTS / name, repo / "scripts" / name)
        # Copy the rest of scripts needed by wait_until.py imports.
        for helper in SCRIPTS.glob("*.py"):
            target = repo / "scripts" / helper.name
            if not target.exists():
                shutil.copy2(helper, target)
        binary = write_script(repo / "target/release/sdscheduler", binary_source)
        return repo, binary

    def _base_env(self, root: Path, repo: Path, **extra: str) -> dict[str, str]:
        runtime = root / "runtime"
        state = root / "state"
        runtime.mkdir(exist_ok=True)
        state.mkdir(exist_ok=True)
        env = {
            "PATH": os.environ.get("PATH", "/usr/bin:/bin"),
            "HOME": str(root),
            "XDG_STATE_HOME": str(state),
            "SDSCHEDULER_USER_RUNTIME": str(runtime),
            "SDSCHEDULER_INSTALLED_USER_BIN": "",
            "SDSCHEDULER_INSTALLED_SYSTEM_BIN": "",
            "SDSCHEDULER_SOCKET": str(repo / ".git/seeddesk/sdscheduler/socket"),
            "SDSCHEDULER_ENSURE_READY_TIMEOUT": "0.3",
        }
        env.update(extra)
        return env

    @staticmethod
    def _run_ensure(repo: Path, env: dict[str, str]) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            [str(repo / "scripts/sdscheduler-ensure.sh"), "--repo", str(repo)],
            env=env, capture_output=True, text=True, check=False,
        )

    def test_does_not_drain_daemon_matching_installed_runtime_binary(self) -> None:
        import fcntl
        import hashlib
        import select
        import socket as _socket

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            installed = write_script(root / "installed-sdscheduler", "#!/bin/sh\n# installed runtime binary\n")
            installed_sha = hashlib.sha256(installed.read_bytes()).hexdigest()

            drain_marker = root / "drained"
            socket_file = root / "repo/.git/seeddesk/sdscheduler/socket"
            service_pids = root / "service-pids"
            service_pids.mkdir()
            exit_gate = root / "service-exit-gate.lock"
            # Hold the fake daemon alive after it sends READY=1 until the test pins its pidfd,
            # releases the gate, and waits for its exit so the detached child never outlives the test.
            fake_bin = f"""#!/usr/bin/env python3
import fcntl, json, os, sys
from pathlib import Path
args = sys.argv[1:]
sock = Path({str(socket_file)!r})
drained = Path({str(drain_marker)!r})
if "status" in args:
    if not sock.exists():
        raise SystemExit(1)
    print(json.dumps({{
        "protocol_version": 1, "binary_sha256": {installed_sha!r},
        "draining": False, "active": [], "waiting": [], "runs": [],
    }}))
    raise SystemExit(0)
if "drain" in args:
    tmp = drained.with_name(drained.name + ".new")
    tmp.write_text("drained\\n", encoding="utf-8")
    tmp.replace(drained)
    sock.unlink(missing_ok=True)
    raise SystemExit(0)
if "--service" in args:
    pid_file = Path({str(service_pids)!r}) / f"{{os.getpid()}}.pid"
    tmp = pid_file.with_name(pid_file.name + ".new")
    tmp.write_text(f"{{os.getpid()}}\\n", encoding="utf-8")
    tmp.replace(pid_file)
    notify = os.environ.get("NOTIFY_SOCKET")
    if notify:
        import socket
        s = socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM)
        s.sendto(b"READY=1", notify)
        s.close()
    gate = os.open({str(exit_gate)!r}, os.O_CREAT | os.O_RDWR, 0o600)
    try:
        fcntl.flock(gate, fcntl.LOCK_EX)
    finally:
        os.close(gate)
    raise SystemExit(0)
raise SystemExit(2)
"""
            repo, binary = self._make_fake_repo(root, fake_bin)
            gate_fd = os.open(exit_gate, os.O_CREAT | os.O_RDWR, 0o600)
            fcntl.flock(gate_fd, fcntl.LOCK_EX)
            srv = _socket.socket(_socket.AF_UNIX, _socket.SOCK_STREAM)
            try:
                srv.bind(str(socket_file))
                srv.listen(1)
                # 1. With SDSCHEDULER_INSTALLED_USER_BIN matching the running daemon's SHA,
                #    sdscheduler-ensure.sh must NOT drain it even though target/release/sdscheduler differs.
                result = self._run_ensure(repo, self._base_env(root, repo, SDSCHEDULER_INSTALLED_USER_BIN=str(installed)))
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(result.stdout.strip(), str(binary))
                self.assertFalse(drain_marker.exists(), "must not drain daemon matching installed binary")

                result2 = self._run_ensure(repo, self._base_env(root, repo))
                self.assertEqual(result2.returncode, 0, result2.stderr)
                self.assertTrue(drain_marker.exists(), "must drain stale idle daemon when no installed binary matches")
                self.assertEqual(len(list(service_pids.glob("*.pid"))), 1)
            finally:
                srv.close()
                handles: list[int] = []
                try:
                    for entry in sorted(service_pids.glob("*.pid")):
                        handles.append(pin_process(int(entry.read_text(encoding="utf-8").strip())))
                finally:
                    os.close(gate_fd)
                try:
                    pending = list(handles)
                    while pending:
                        ready, _, _ = select.select(pending, [], [])
                        for handle in ready:
                            pending.remove(handle)
                finally:
                    for handle in handles:
                        os.close(handle)

    def test_refreshes_own_bootstrap_build_and_replaces_its_stale_idle_daemon(self) -> None:
        """A checkout's first launch builds SDScheduler into target/sdscheduler-build. A later pull that changes
        SDScheduler's sources must reach the next launch: the bootstrap build is brought up to date and the idle
        daemon still running the old build is replaced. An unchanged checkout rebuilds and replaces nothing."""
        import fcntl
        import hashlib
        import select
        import socket as _socket

        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            socket_file = root / "repo/.git/seeddesk/sdscheduler/socket"
            running_sha = root / "running-sha"
            drains = root / "drains"
            service_pids = root / "service-pids"
            service_pids.mkdir()
            exit_gate = root / "service-exit-gate.lock"

            def fake_scheduler(version: str) -> str:
                return f"""#!/usr/bin/env python3
# {version}
import fcntl, hashlib, json, os, socket, sys
from pathlib import Path
args = sys.argv[1:]
sock = Path({str(socket_file)!r})
running = Path({str(running_sha)!r})
if "status" in args:
    if not sock.exists():
        raise SystemExit(1)
    print(json.dumps({{
        "protocol_version": 1, "binary_sha256": running.read_text(encoding="utf-8").strip(),
        "draining": False, "active": [], "waiting": [], "runs": [],
    }}))
    raise SystemExit(0)
if "drain" in args:
    with open({str(drains)!r}, "a", encoding="utf-8") as record:
        record.write("drained\\n")
    sock.unlink(missing_ok=True)
    raise SystemExit(0)
if "--service" in args:
    own = hashlib.sha256(Path(sys.argv[0]).read_bytes()).hexdigest()
    tmp = running.with_name(running.name + ".new")
    tmp.write_text(own + "\\n", encoding="utf-8")
    tmp.replace(running)
    pid_file = Path({str(service_pids)!r}) / f"{{os.getpid()}}.pid"
    tmp = pid_file.with_name(pid_file.name + ".new")
    tmp.write_text(f"{{os.getpid()}}\\n", encoding="utf-8")
    tmp.replace(pid_file)
    listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    listener.bind(str(sock))
    listener.listen(1)
    notify = os.environ.get("NOTIFY_SOCKET")
    if notify:
        s = socket.socket(socket.AF_UNIX, socket.SOCK_DGRAM)
        s.sendto(b"READY=1", notify)
        s.close()
    gate = os.open({str(exit_gate)!r}, os.O_CREAT | os.O_RDWR, 0o600)
    try:
        fcntl.flock(gate, fcntl.LOCK_EX)
    finally:
        os.close(gate)
    raise SystemExit(0)
raise SystemExit(2)
"""

            old_source = fake_scheduler("old build")
            new_source = fake_scheduler("pulled build")
            repo, release_binary = self._make_fake_repo(root, old_source)
            release_binary.unlink()
            bootstrap = repo / "target/sdscheduler-build/SDScheduler"
            write_script(bootstrap, old_source)
            write_file(repo / "sdscheduler/Makefile",
                       "BUILD_DIR ?= build\n"
                       "$(BUILD_DIR)/SDScheduler: src/main.cpp\n"
                       "\tcp src/main.cpp $@\n"
                       "\tchmod 755 $@\n")
            write_file(repo / "sdscheduler/src/main.cpp", new_source)
            os.utime(bootstrap, (1_000_000, 1_000_000))
            os.utime(repo / "sdscheduler/src/main.cpp", (2_000_000, 2_000_000))
            write_file(running_sha, hashlib.sha256(old_source.encode("utf-8")).hexdigest() + "\n")

            gate_fd = os.open(exit_gate, os.O_CREAT | os.O_RDWR, 0o600)
            fcntl.flock(gate_fd, fcntl.LOCK_EX)
            srv = _socket.socket(_socket.AF_UNIX, _socket.SOCK_STREAM)
            try:
                srv.bind(str(socket_file))
                srv.listen(1)
                env = self._base_env(root, repo)

                result = self._run_ensure(repo, env)
                self.assertEqual(result.returncode, 0, result.stderr)
                self.assertEqual(result.stdout.strip(), str(bootstrap))
                self.assertIn("Building SDScheduler", result.stderr)
                self.assertEqual(bootstrap.read_text(encoding="utf-8"), new_source)
                self.assertEqual(drains.read_text(encoding="utf-8"), "drained\n")
                self.assertEqual(len(list(service_pids.glob("*.pid"))), 1)
                self.assertEqual(running_sha.read_text(encoding="utf-8").strip(),
                                 hashlib.sha256(new_source.encode("utf-8")).hexdigest())

                again = self._run_ensure(repo, env)
                self.assertEqual(again.returncode, 0, again.stderr)
                self.assertEqual(again.stdout.strip(), str(bootstrap))
                self.assertNotIn("Building SDScheduler", again.stderr)
                self.assertEqual(drains.read_text(encoding="utf-8"), "drained\n")
                self.assertEqual(len(list(service_pids.glob("*.pid"))), 1)
            finally:
                srv.close()
                handles: list[int] = []
                try:
                    for entry in sorted(service_pids.glob("*.pid")):
                        handles.append(pin_process(int(entry.read_text(encoding="utf-8").strip())))
                finally:
                    os.close(gate_fd)
                try:
                    pending = list(handles)
                    while pending:
                        ready, _, _ = select.select(pending, [], [])
                        for handle in ready:
                            pending.remove(handle)
                finally:
                    for handle in handles:
                        os.close(handle)

    def test_recovers_when_another_supervisor_wins_start_lock_and_fails_when_none_serves(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            socket_file = root / "repo/.git/seeddesk/sdscheduler/socket"
            ready_flag = root / "ready"
            fake_bin = f"""#!/usr/bin/env python3
import json, sys
from pathlib import Path
args = sys.argv[1:]
sock = Path({str(socket_file)!r})
ready = Path({str(ready_flag)!r})
if "status" in args:
    if sock.exists() and ready.exists():
        print(json.dumps({{"protocol_version": 1, "active": [], "waiting": [], "runs": [], "draining": False}}))
        raise SystemExit(0)
    raise SystemExit(1)
if "--service" in args:
    sys.stderr.write("SDScheduler is already running (lock)\\n")
    if Path({str(root / 'bind_on_race')!r}).exists():
        import socket
        s = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
        s.bind(str(sock))
        s.listen(1)
        tmp = ready.with_name(ready.name + ".new")
        tmp.write_text("ok\\n", encoding="utf-8")
        tmp.replace(ready)
        s.close()
    raise SystemExit(1)
raise SystemExit(2)
"""
            repo, binary = self._make_fake_repo(root, fake_bin)
            env = self._base_env(root, repo)

            # 1. Simulate another supervisor (e.g. Mutator Guardian) winning the lock and publishing the socket
            #    while our direct fallback exits 1: sdscheduler-ensure.sh must recover and exit 0.
            write_file(root / "bind_on_race", "1")
            result = self._run_ensure(repo, env)
            self.assertEqual(result.returncode, 0, result.stderr)
            self.assertEqual(result.stdout.strip(), str(binary))
            self.assertNotIn("exited before becoming ready", result.stderr)

            # 2. When nobody starts the daemon and --service exits 1, sdscheduler-ensure.sh still fails visibly.
            socket_file.unlink(missing_ok=True)
            ready_flag.unlink(missing_ok=True)
            (root / "bind_on_race").unlink(missing_ok=True)
            failed = self._run_ensure(repo, env)
            self.assertNotEqual(failed.returncode, 0)
            self.assertIn("exited before becoming ready", failed.stderr)


class SdSchedulerConnectQueueTests(unittest.TestCase):
    """A running SDScheduler whose accept queue is full for a moment is busy, not gone: connecting waits for a free
    slot within the caller's timeout instead of failing at once with EAGAIN, which once failed a whole gate."""

    @contextmanager
    def _full_listener(self):
        import socket

        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "socket"
            listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            queued: list[socket.socket] = []
            try:
                listener.bind(os.fspath(path))
                listener.listen(0)
                while True:
                    client = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
                    client.setblocking(False)
                    try:
                        client.connect(os.fspath(path))
                    except BlockingIOError:
                        client.close()
                        break
                    queued.append(client)
                yield path, listener
            finally:
                for client in queued:
                    client.close()
                listener.close()

    def test_a_full_queue_is_waited_for_until_the_timeout_rather_than_refused_at_once(self) -> None:
        with self._full_listener() as (path, _listener):
            began = time.monotonic()
            with self.assertRaises(sds.SchedulerUnavailable) as raised:
                sds._connect_raw(path, timeout=0.05)
            waited = time.monotonic() - began
        self.assertIn("its connection queue stayed full for 0.05 seconds", str(raised.exception))
        self.assertGreaterEqual(waited, 0.05)

    def test_a_connection_waiting_for_a_full_queue_is_taken_once_the_listener_accepts(self) -> None:
        with self._full_listener() as (path, listener):
            connecting = threading.Event()
            outcome: dict[str, object] = {}

            def connect() -> None:
                connecting.set()
                try:
                    outcome["socket"] = sds._connect_raw(path, timeout=30.0)
                except sds.SchedulerUnavailable as error:
                    outcome["error"] = error

            thread = threading.Thread(target=connect)
            thread.start()
            connecting.wait()
            accepted, _ = listener.accept()
            thread.join()
            accepted.close()
            connected = outcome.get("socket")
            self.assertIsNotNone(connected, outcome.get("error"))
            assert connected is not None
            try:
                self.assertEqual(connected.gettimeout(), 30.0)
            finally:
                connected.close()



class AttemptReporterTests(unittest.TestCase):
    """A gate holds its attempt in SDScheduler over one connection: the opening names who it is with its first
    report, every later report follows whole on the same connection, and a broken connection is opened again with
    the latest report, so SDScheduler restarting under a gate loses nothing it reported."""

    @contextmanager
    def _scheduler(self, *, refuse: bool = False, drop_after_opening: int = 0,
                   refusal: str = "Unknown command attempt"):
        """A listener standing in for SDScheduler's socket: every line each connection sends, by connection, in
        `lines`; the first `drop_after_opening` connections are closed right after their opening is answered."""

        import queue
        import socket

        lines: "queue.Queue[tuple[int, dict | None]]" = queue.Queue()
        with tempfile.TemporaryDirectory() as tmp:
            path = Path(tmp) / "socket"
            listener = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
            listener.bind(os.fspath(path))
            listener.listen(4)

            def serve() -> None:
                connection_number = 0
                while True:
                    try:
                        connection, _ = listener.accept()
                    except OSError:
                        return
                    connection_number += 1
                    with connection, connection.makefile("rb") as reader:
                        opening = reader.readline()
                        if opening:
                            lines.put((connection_number, json.loads(opening)))
                            reply = {"error": refusal} if refuse else {"done": True, "started_unix_ms": 1234}
                            connection.sendall((json.dumps(reply) + "\n").encode())
                            if not refuse and connection_number > drop_after_opening:
                                for line in reader:
                                    lines.put((connection_number, json.loads(line)))
                    # Put only once the connection is closed: a test that waits for it knows the next write fails.
                    lines.put((connection_number, None))

            server = threading.Thread(target=serve, daemon=True)
            server.start()
            try:
                yield path, lines
            finally:
                listener.shutdown(socket.SHUT_RDWR)
                listener.close()
                server.join(timeout=10)

    def test_an_attempt_opens_with_its_identity_and_follows_with_whole_reports(self) -> None:
        with self._scheduler() as (path, lines):
            reporter = sds.AttemptReporter("attempt-1", root=None, sock_path=path, request_kind="authoritative_gate",
                                           chat_id="0123456789abcdef0123456789abcdef", worktree="/w",
                                           started_unix_ms=1000)
            reporter.report(phase="planning", proven_earlier=4)
            self.assertEqual(lines.get(timeout=30), (1, {
                "command": "attempt", "attempt_id": "attempt-1", "request_kind": "authoritative_gate",
                "chat_id": "0123456789abcdef0123456789abcdef", "worktree": "/w", "started_unix_ms": 1000,
                "phase": "planning", "proven_earlier": 4}))
            reporter.report(phase="running", request_id=7, proven_earlier=4)
            # Unchanged, so not sent again.
            reporter.report(phase="running", request_id=7, proven_earlier=4)
            reporter.report(phase="finished", proven_earlier=4, judged_failed=1, outcome="failed")
            reporter.close()
            self.assertEqual(lines.get(timeout=30), (1, {"phase": "running", "request_id": 7, "proven_earlier": 4}))
            self.assertEqual(lines.get(timeout=30), (1, {"phase": "finished", "proven_earlier": 4,
                                                         "judged_failed": 1, "outcome": "failed"}))
            self.assertEqual(lines.get(timeout=30), (1, None), "closing the reporter ends the connection")

    def test_a_broken_connection_is_opened_again_with_the_latest_report(self) -> None:
        with self._scheduler(drop_after_opening=1) as (path, lines):
            reporter = sds.AttemptReporter("attempt-2", root=None, sock_path=path, started_unix_ms=1000)
            reporter.report(phase="planning")
            self.assertEqual(lines.get(timeout=30)[0], 1)
            self.assertEqual(lines.get(timeout=30), (1, None), "the service went away after it answered")
            # The next report finds the connection broken and opens the attempt again, naming the start
            # SDScheduler answered with and the whole latest report.
            reporter.report(phase="running", request_id=9)
            self.assertEqual(lines.get(timeout=30), (2, {"command": "attempt", "attempt_id": "attempt-2",
                                                         "started_unix_ms": 1234, "phase": "running",
                                                         "request_id": 9}))
            reporter.close()
            self.assertEqual(lines.get(timeout=30), (2, None))

    def test_a_scheduler_that_holds_no_attempts_is_left_alone(self) -> None:
        with self._scheduler(refuse=True) as (path, lines):
            reporter = sds.AttemptReporter("attempt-3", root=None, sock_path=path)
            reporter.report(phase="planning")
            self.assertEqual(lines.get(timeout=30)[0], 1)
            self.assertEqual(lines.get(timeout=30), (1, None))
            self.assertFalse(reporter.supported)
            reporter.report(phase="running", request_id=3)
            reporter.close()
            self.assertTrue(lines.empty(), "no second opening")

    def test_a_stopping_scheduler_is_asked_again_by_the_next_report(self) -> None:
        with self._scheduler(refuse=True, refusal="SDScheduler is stopping and takes no new commands") as (path, lines):
            reporter = sds.AttemptReporter("attempt-5", root=None, sock_path=path)
            reporter.RETRY_SECONDS = 0
            reporter.report(phase="planning")
            self.assertEqual(lines.get(timeout=30)[0], 1)
            self.assertEqual(lines.get(timeout=30), (1, None))
            self.assertTrue(reporter.supported, "a service that is stopping still holds attempts once it is back")
            reporter.report(phase="running", request_id=3)
            self.assertEqual(lines.get(timeout=30), (2, {"command": "attempt", "attempt_id": "attempt-5",
                                                         "phase": "running", "request_id": 3}))
            reporter.close()

    def test_an_unreachable_scheduler_costs_the_gate_nothing(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            reporter = sds.AttemptReporter("attempt-4", root=None, sock_path=Path(tmp) / "absent")
            reporter.report(phase="planning")
            reporter.report(phase="running", request_id=1)
            self.assertTrue(reporter.supported)
            reporter.close()


if __name__ == "__main__":
    unittest.main()
