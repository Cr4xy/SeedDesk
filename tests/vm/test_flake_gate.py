"""
Flake Gate tests (5 runs each) using shell-command fixtures, real job runners, and a fast/idle
PlaceholderHost.
Tree-check keys use tests/vm/kept_pass_fixture.py rather than the checkout because other gate jobs
write the checkout concurrently.
"""

from __future__ import annotations

from gate_script_fixture import copy_gate_scripts
import kept_pass_fixture
from kept_pass_fixture import setUpModule, tearDownModule  # noqa: F401

from contextlib import ExitStack, redirect_stdout
import io
import json
import os
from pathlib import Path
import signal
import subprocess
import sys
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

import flake_gate  # noqa: E402
import gate_history  # noqa: E402
from gate_plan import STORE_ENVIRONMENT  # noqa: E402
from pool_host_stand_in import OfflineSDScheduler, StandInSDScheduler  # noqa: E402
from process_scope import cancellation_scope, descendant_scope, subreaper  # noqa: E402
from repo_test_support import (  # noqa: E402
    FixtureRepo,
    PlaceholderHost,
    RAN_ONE_TEST,
    add_worktree,
    capture_streams,
    clean_environ,
    enter_clean_environ,
    git,
    init_git_repo,
    job_def,
    patch_attrs,
    read_json,
    temp_dir,
    write_asset_repo,
    write_file,
    write_host_repositories,
    write_job_definitions,
    write_json,
    write_script,
)
import sdscheduler_client as sds  # noqa: E402
import test_job_gate  # noqa: E402
import test_job_model  # noqa: E402
import test_jobs  # noqa: E402

# Variables of an enclosing gate, job or Mutator that no fixture may inherit.
OUTER = (
    STORE_ENVIRONMENT, "SEEDDESK_TREE_CHECK_CACHE", "SEEDDESK_GATE_PROGRESS_DIRECTORY", "SEEDDESK_GATE_PROGRESS_PARENT",
    "SEEDDESK_GATE_BASE_OID", "SEEDDESK_MUTATOR_WORKTREE", "SEEDDESK_MUTATOR_BASE_OID",
    "SEEDDESK_MUTATOR_BASE_BRANCH", "SEEDDESK_ISOLATED_VALIDATION", gate_history.ENVIRONMENT_ENV,
    gate_history.FILE_ENV,
    "SEEDDESK_VALIDATION_GATE_LOCK", "SEEDDESK_GATE_SHARED_STATE", "SEEDDESK_TEST_WORKER_CPUS",
    "SEEDDESK_TEST_WORKER_SINCE", "SEEDDESK_GATE_LANDING",
    "SEEDDESK_BACKGROUND_WORK_SOCKET", "SEEDDESK_TEST_WORKER_CGROUP",
    "SDSCHEDULER_SOCKET", "SDSCHEDULER_STATE_DIR", "SEEDDESK_SDSCHEDULER_PLACED",
    flake_gate.REPAIRS_ENV, flake_gate.ATTEMPT_ENV,
    # A VM layer's declared machine, which a hand-run qualification may export.
    "SEEDDESK_VM_MACHINE_PROFILE", "SEEDDESK_VM_MACHINE_SEED",
    # The host's list of asset repositories and the chat workspace an agent's
    # own tools compare it with.
    "SEEDDESK_APP_REPOSITORIES", "SEEDDESK_MUTATOR_WORKSPACE",
)

FastHost = PlaceholderHost


def job(identifier: str, command: str, kind: str, **fields) -> dict:
    return job_def(identifier, command, kind=kind, **fields)


def recorded(name: str) -> str:
    """A test job that records each run and executes one check. While a
    `fail-once` token lies in the marks directory, exactly one run takes it
    and fails: runs may overlap, and a rename has one winner."""

    return (f'echo {name} >> "$MARKS/ran"; '  # atomic-write: exempt a run log appended by every run; ran() reads it after the gate returns
            f'echo "{name} $SEEDDESK_LOCK_CONTENTION_SEED" >> "$MARKS/seeds"; '  # atomic-write: exempt appended by every run; seeds() reads it after the gate returns
            'if mv "$MARKS/fail-once" "$MARKS/failed-$$" 2>/dev/null; then echo "this run failed"; exit 3; fi; '
            + RAN_ONE_TEST)


ALPHA = """import unittest


class T(unittest.TestCase):
    def test_one(self):
        run(timeout={timeout})
"""
VM_COMMAND = 'echo vm-fake >> "$MARKS/ran"; ' + RAN_ONE_TEST  # atomic-write: exempt a run log appended by every run; ran() reads it after the gate returns
CASE = "CASE_TIMEOUT_SECONDS = {timeout}\n"


class Checkout(FixtureRepo):

    def __init__(self, directory: Path):
        super().__init__(
            directory / "checkout",
            user_name="Flake Gate",
            gitignore="/.artifacts/\n/target/\n",
            files={
                "test_alpha.py": ALPHA.format(timeout=5),
                "helper.py": "HELPER = 1\n",
                "test_beta.py": "BETA = 1\n",
                "case_fake.py": CASE.format(timeout=5),
                "build.sh": "true\n",
            },
        )
        self.jobs = [
            job("build-thing", 'echo build-thing >> "$MARKS/ran"', "build", skip_hashing=True),  # atomic-write: exempt a run log appended by every run; ran() reads it after the gate returns
            job("tests-alpha", recorded("tests-alpha"), "tests", depends_on=["build-thing"]),
            job("check-lint", 'echo check-lint >> "$MARKS/ran"', "check"),  # atomic-write: exempt a run log appended by every run; ran() reads it after the gate returns
            job("vm-fake", VM_COMMAND, "vm", depends_on=["build-thing"]),
        ]
        self.mapping = {
            ".gitignore": {"jobs": []},
            "test_alpha.py": {"jobs": ["tests-alpha", "check-lint"], "flake": True},
            "test_beta.py": {"jobs": ["tests-alpha"], "flake": True},
            "helper.py": {"jobs": ["tests-alpha"]},
            "case_fake.py": {"jobs": ["vm-fake"], "flake": True},
            "build.sh": {"jobs": ["build-thing"]},
        }
        self.write_definitions()
        self.write_mapping()
        self.base = self.commit("base")

    def write_definitions(self, **kwargs) -> None:
        write_job_definitions(self.root, self.jobs, **kwargs)

    def write_mapping(self) -> None:
        self.write_json("tjm.json", self.mapping)

    def change(self, name: str, text: str = "changed\n") -> str:
        return super().change(name, text=f"# {text}", message=f"change {name}")


#: Where SDScheduler keeps the flake proofs: one line of the flake key per passing run, beside `proofs.txt`.
FLAKE_PROOFS = "proofs_flake.txt"


class Records:

    def __init__(self, directory: Path):
        self.directory = directory
        self.offline = OfflineSDScheduler(directory)

    def passes(self, key: str) -> int:
        return int(self.offline.run("proofs", "flake-status", document={"keys": [key]})["passes"][key])

    def proven(self, key: str) -> bool:
        return self.passes(key) >= flake_gate.REQUIRED_RUNS

    def has(self, key: str) -> bool:
        return bool(self.offline.run("proofs", "status", document={"keys": [key]})["proven"][key])

    def write(self, key: str, **_fields) -> bool:
        return self.offline.run("proofs", "record-job", document={"key": key})["recorded"]

    def record_flake_pass(self, key: str, **_fields) -> int:
        return self.offline.run("proofs", "record-flake-pass", document={"key": key})["passes"]

    def fail_flake(self, key: str, **_fields) -> int:
        return self.offline.run("proofs", "fail-flake", document={"key": key})["removed"]

    def sign_off_flake(self, key: str, **_fields) -> bool:
        return self.offline.run("proofs", "sign-off-flake", document={"key": key})["signed_off"]

    def sign_off_flake_run(self, key: str, **_fields) -> bool:
        return self.offline.run("proofs", "sign-off-flake-run", document={"key": key})["signed_off"]


class FlakeGateTestCase(unittest.TestCase):
    def setUp(self) -> None:
        kept_pass_fixture.require(self)
        self.directory = temp_dir(self)
        self.enterContext(subreaper())
        self.enterContext(descendant_scope())
        self.marks = self.directory / "marks"
        self.marks.mkdir()
        self.store_directory = self.directory / "store"
        enter_clean_environ(
            self,
            drop_names=OUTER,
            extra={
                "MARKS": os.fspath(self.marks),
                "SDSCHEDULER_STATE_DIR": os.fspath(self.directory / "sdscheduler-state"),
            },
        )
        self.scheduler = StandInSDScheduler()
        self.enterContext(self.scheduler.install())
        self.addCleanup(self.scheduler.shutdown)

    def checkout(self, **fields) -> Checkout:
        return Checkout(self.directory, **fields)

    def variables(self, checkout: Checkout, *, store: bool = True, base: str | None = None,
                  declared: bool = True, tree_cache: Path | None = None,
                  extra: dict[str, str] | None = None) -> dict[str, str]:
        # A linked worktree's own gate declares no base: it finds its own.
        variables = {"SEEDDESK_GATE_BASE_OID": base or checkout.base} if declared else {}
        if store:
            # The gate's stores, named as scripts/flake-gate.sh names them; this fixture's tree-check cache is
            # the same directory unless a test names another.
            variables[STORE_ENVIRONMENT] = os.fspath(self.store_directory)
            variables["SEEDDESK_TREE_CHECK_CACHE"] = os.fspath(tree_cache or self.store_directory)
        if extra:
            variables.update(extra)
        return variables

    def operate(self, operation: str, checkout: Checkout, *, inventory: bool = False, keep_going: bool = False,
                root: Path | None = None, accepts: str | None = None, after_gate: bool = False,
                merged_from: str | None = None, **fields) -> tuple[int, list[str]]:
        lines: list[str] = []
        root = checkout.root if root is None else root
        with mock.patch.dict(os.environ, self.variables(checkout, **fields)), cancellation_scope():
            if operation in ("run", "ensure"):
                # Scheduling fixtures use shell stand-ins instead of Python/Rust runners or a VM
                # registry, so mock only inventory_problems while keeping real mapping/source
                # checks; TreeCheckTests passes inventory=True for full validation.
                with ExitStack() as checks:
                    if not inventory:
                        checks.enter_context(mock.patch.object(test_jobs, "inventory_problems", return_value=[]))
                    output = checks.enter_context(redirect_stdout(io.StringIO()))
                    if operation == "run":
                        status = flake_gate.run(root, lines.append, host=FastHost(), keep_going=keep_going)
                    elif merged_from is not None:
                        # A chat's make check restarted on Mutator's mid-gate merge.
                        status = flake_gate.ensure_after_merge(root, lines.append, host=FastHost(),
                                                               keep_going=keep_going, merged_from=merged_from)
                    else:
                        # make check's word that it gates exactly this commit, when it is the caller.
                        status = flake_gate.ensure(root, lines.append, host=FastHost(), keep_going=keep_going,
                                                   **({"accepts": accepts} if accepts else {}))
                lines[:0] = output.getvalue().splitlines()
            elif operation == "check":
                status = flake_gate.check(root, lines.append, **({"after_gate": True} if after_gate else {}))
            else:
                status = flake_gate.status(root, lines.append)
        return status, lines

    def ran(self) -> list[str]:
        path = self.marks / "ran"
        return path.read_text().split() if path.exists() else []

    def seeds(self) -> list[tuple[str, str]]:
        path = self.marks / "seeds"
        return [tuple(line.split(" ", 1)) for line in path.read_text().splitlines()] if path.exists() else []

    def store(self) -> Records:
        return Records(self.store_directory)

    def flake_key(self, checkout: Checkout, job_id: str, name: str, root: Path | None = None) -> str:
        planned = self.scheduler.flake_plan(checkout.root if root is None else root, base=checkout.base)
        return next(entry["key"] for entry in planned["entries"] if entry["job"] == job_id and entry["path"] == name)

    def select(self, checkout: Checkout, *, root: Path | None = None, **fields):
        with mock.patch.dict(os.environ, self.variables(checkout, **fields)):
            return flake_gate.select(checkout.root if root is None else root)

    def planned(self, checkout: Checkout, selection) -> list:
        with mock.patch.dict(os.environ, self.variables(checkout)):
            flake_gate.refresh(checkout.root, selection)
            return flake_gate.plan_runs(selection)

    def projection(self, checkout: Checkout) -> dict:
        return read_json(checkout.root / flake_gate.DIRECTORY / flake_gate.STATE_FILE)

    def patch_follow_events(self, transform, *, before_follow=None):
        """Patch `sds.follow_wait` so each event passes through `transform(msg)` (None drops it)."""
        real_follow = self.scheduler.follow_wait

        def wrapped(req_id, *args, on_event=None, **kwargs):
            if before_follow is not None:
                before_follow(req_id)

            def forward(msg):
                updated = transform(msg)
                if updated is not None and on_event is not None:
                    on_event(updated)

            return real_follow(req_id, *args, on_event=forward, **kwargs)

        return mock.patch.object(sds, "follow_wait", side_effect=wrapped)


class LintFirstTests(FlakeGateTestCase):
    def lint_checkout(self, *, failure: str | None = None) -> Checkout:
        checkout = self.checkout()
        for identifier, kind in (("fmt-fixture", "format"), ("clippy-fixture", "check")):
            command = f'echo {identifier} >> "$MARKS/ran"'  # atomic-write: exempt an append-only run log read after the gate returns
            if identifier == failure:
                command += '; echo "fixture lint error"; exit 2'
            checkout.jobs.append(job(identifier, command, kind))
        checkout.mapping["test_alpha.py"]["jobs"] += ["clippy-fixture", "fmt-fixture"]
        checkout.mapping["test_beta.py"]["jobs"] += ["clippy-fixture", "fmt-fixture"]
        checkout.write_definitions()
        checkout.write_mapping()
        checkout.base = checkout.commit("lint jobs named by flagged files")
        checkout.change("test_alpha.py")
        return checkout

    def add_lint_build_dependency(self, checkout: Checkout, *, map_alpha: bool = False) -> None:
        checkout.jobs.insert(0, job("build-lint", 'echo build-lint >> "$MARKS/ran"', "build", skip_hashing=True))  # atomic-write: exempt an append-only run log read after the gate returns
        next(entry for entry in checkout.jobs if entry["id"] == "clippy-fixture")["depends_on"] = ["build-lint"]
        if map_alpha:
            checkout.mapping["test_alpha.py"]["jobs"].append("build-lint")
            checkout.write_mapping()
        checkout.write_definitions()
        checkout.commit("lint build dependency")

    def test_failing_clippy_starts_no_test_build_or_repetition(self) -> None:
        checkout = self.lint_checkout(failure="clippy-fixture")
        # Earlier completed repetitions survive a lint failure.
        key = self.flake_key(checkout, "tests-alpha", "test_alpha.py")
        self.store().record_flake_pass(key, job="tests-alpha", path="test_alpha.py", blob=None,
                                       environment=None, run=1, started=0.0, commit=checkout.base)
        status, lines = self.operate("run", checkout)
        self.assertEqual(status, 1, "\n".join(lines))
        self.assertIn("clippy-fixture", self.ran())
        self.assertNotIn("build-thing", self.ran())
        self.assertNotIn("tests-alpha", self.ran())
        self.assertIn("fixture lint error", "\n".join(lines))
        self.assertIn("No test repetitions started", "\n".join(lines))
        self.assertEqual(self.store().passes(key), 1)
        self.assertFalse(self.store().proven(key))

    def test_failing_format_starts_no_test_build_or_repetition(self) -> None:
        checkout = self.lint_checkout(failure="fmt-fixture")
        status, lines = self.operate("run", checkout)
        self.assertEqual(status, 1, "\n".join(lines))
        self.assertIn("fmt-fixture", self.ran())
        self.assertNotIn("build-thing", self.ran())
        self.assertNotIn("tests-alpha", self.ran())

    def test_lints_run_once_before_tests_and_the_next_gate_reuses_their_proofs(self) -> None:
        checkout = self.lint_checkout()
        checkout.change("test_beta.py")
        status, lines = self.operate("run", checkout)
        self.assertEqual(status, 0, "\n".join(lines))
        ran = self.ran()
        for identifier in ("clippy-fixture", "fmt-fixture"):
            self.assertEqual(ran.count(identifier), 1)
            self.assertLess(ran.index(identifier), ran.index("build-thing"))
        self.assertEqual(ran.count("tests-alpha"), 5)
        self.assertNotIn("check-lint", ran, "other mapped checks remain for make check")
        with mock.patch.dict(os.environ, self.variables(checkout)), cancellation_scope():
            plan = test_job_gate.plan_gate(checkout.root, full_repository=False, store=self.store(), failed=())
            self.assertTrue({"clippy-fixture", "fmt-fixture"}.issubset(plan.proven))
            self.assertNotIn("tests-alpha", plan.proven, "repetitions never write ordinary test-job proofs")
            status = test_job_gate.run(checkout.root, hand_over=None, full_repository=False,
                                       say=lines.append, host=FastHost())
        self.assertEqual(status, 0, "\n".join(lines))
        for identifier in ("clippy-fixture", "fmt-fixture"):
            self.assertEqual(self.ran().count(identifier), 1, "the following gate must not repeat a proven lint")
        self.assertEqual(self.ran().count("tests-alpha"), 6, "make check still runs its ordinary test job")
        self.assertIn("check-lint", self.ran())

    def test_status_lists_pending_lints_without_running_them(self) -> None:
        checkout = self.lint_checkout()
        status, lines = self.operate("status", checkout)
        self.assertEqual(status, 0, "\n".join(lines))
        self.assertIn("Before repetitions, pending lint checks and their dependencies: fmt-fixture, clippy-fixture.",
                      "\n".join(lines))
        self.assertEqual(self.ran(), [])

    def test_lint_dependencies_run_first_and_a_build_proves_its_own_key(self) -> None:
        checkout = self.lint_checkout()
        self.add_lint_build_dependency(checkout)
        status, lines = self.operate("run", checkout)
        self.assertEqual(status, 0, "\n".join(lines))
        ran = self.ran()
        self.assertEqual(ran.count("build-lint"), 1)
        self.assertLess(ran.index("build-lint"), ran.index("clippy-fixture"))
        self.assertLess(ran.index("clippy-fixture"), ran.index("tests-alpha"))
        with mock.patch.dict(os.environ, self.variables(checkout)):
            keys = self.scheduler.plan(checkout.root, ignore_proofs=True, key_jobs=["build-lint"])["named_keys"]
        # Its pass proves its key, so make check starts it again only for a job
        # that reads it; its outputs, which a reader needs, are never a proof.
        self.assertTrue(self.store().has(keys["build-lint"]))

    def test_repository_app_lint_failure_starts_no_repetitions(self) -> None:
        checkout = self.checkout()
        checkout.write_definitions(extra={"app_job_slots": {"clippy-app-": "check-lint", "tests-app-": "tests-alpha"}})
        checkout.base = checkout.commit("repository app job slots")
        base_source = ALPHA.format(timeout=5)
        repo, base = write_asset_repo(
            self.directory / "asset-repository",
            {
                "lamp/seeddesk-app.toml": "",
                "lamp/TestJobDefinitions.json": {"jobs": [
                    job("clippy-app-lamp", 'echo clippy-app-lamp >> "$MARKS/ran"; echo "app lint error"; exit 2', "check"),  # atomic-write: exempt an append-only run log read after the gate returns
                    job("tests-app-lamp", recorded("tests-app-lamp"), "tests"),
                ]},
                "lamp/tjm.json": {
                    "seeddesk-app.toml": {"jobs": []},
                    "test_alpha.py": {"jobs": ["clippy-app-lamp", "tests-app-lamp"], "flake": True},
                },
                "lamp/test_alpha.py": base_source,
            },
            user_name="Flake Gate",
        )
        repo.commit_file("lamp/test_alpha.py", ALPHA.format(timeout=4), "change flagged app test")
        listed = write_host_repositories(self.directory / "host-input.json", [("our-apps", repo.root, base)])
        with mock.patch.dict(os.environ, {"SEEDDESK_APP_REPOSITORIES": os.fspath(listed)}):
            status, lines = self.operate("run", checkout)
        self.assertEqual(status, 1, "\n".join(lines))
        self.assertEqual(self.ran(), ["clippy-app-lamp"])
        self.assertIn("app lint error", "\n".join(lines))

    def test_only_changed_flagged_files_select_lints_including_mapping_groups(self) -> None:
        checkout = self.lint_checkout()
        checkout.jobs.append(job("clippy-unflagged", "exit 2", "check"))
        checkout.jobs.append(job("clippy-unchanged", "exit 2", "check"))
        checkout.mapping["helper.py"]["jobs"].append("clippy-unflagged")
        # The unchanged file gives every check a direct source mapping;
        # the changed file below reaches its lints only through the group.
        checkout.mapping["test_beta.py"]["jobs"] = [
            "clippy-unchanged", "check-lint", "clippy-fixture", "fmt-fixture"]
        checkout.mapping["test_alpha.py"]["jobs"] = ["tests-alpha", "@lint"]
        checkout.write_mapping()
        checkout.write_definitions(groups={"lint": ["clippy-fixture", "fmt-fixture"]}, hub_files=["test_alpha.py"])
        checkout.base = checkout.commit("group and unrelated lint mappings")
        checkout.change("test_alpha.py")
        checkout.change("helper.py")
        status, lines = self.operate("run", checkout)
        self.assertEqual(status, 0, "\n".join(lines))
        self.assertEqual(self.ran().count("clippy-fixture"), 1)
        self.assertNotIn("clippy-unflagged", self.ran())
        self.assertNotIn("clippy-unchanged", self.ran())

    def test_already_proven_lints_and_their_builds_are_not_run(self) -> None:
        checkout = self.lint_checkout()
        self.add_lint_build_dependency(checkout, map_alpha=True)
        with mock.patch.dict(os.environ, self.variables(checkout)):
            selection = flake_gate.select(checkout.root)
            plan = flake_gate.plan_lints(checkout.root, selection)
            for item in plan.jobs:
                if item.key is not None:
                    planned = self.scheduler.plan(checkout.root, ignore_proofs=True, key_jobs=[item.id])
                    self.store().write(item.key, job=item.id, commit=plan.head,
                                       environment=planned["named_environments"][item.id])
        status, lines = self.operate("run", checkout)
        self.assertEqual(status, 0, "\n".join(lines))
        self.assertEqual(self.ran().count("tests-alpha"), 5)
        for identifier in ("clippy-fixture", "fmt-fixture", "build-lint"):
            self.assertNotIn(identifier, self.ran())


class TreeCheckTests(FlakeGateTestCase):
    def checked_checkout(self) -> Checkout:
        checkout = self.checkout()
        # No VM stand-in: the real inventory checks an empty fixture registry.
        checkout.jobs = [entry for entry in checkout.jobs if entry["id"] != "vm-fake"]
        del checkout.mapping["case_fake.py"]
        checkout.delete("case_fake.py")
        checkout.write_files({
            "tests/vm/vm_acceptance/__init__.py": "",
            "tests/vm/vm_acceptance/registry.py": "VM_SCENARIO_GRAPHS = {}\n",
            "tests/vm/vm_acceptance/tjm.json": {"__init__.py": {"jobs": []}, "registry.py": {"jobs": []}},
        })
        checkout.write_definitions()
        checkout.write_mapping()
        checkout.base = checkout.commit("complete tree-check fixture")
        return checkout

    def test_invalid_flagged_source_or_mapping_starts_no_build_or_repetition(self) -> None:
        checkout = self.checked_checkout()
        baseline = checkout.read_text("test_alpha.py")
        for defect in ("plain-write", "embedded-write", "missing-mapping"):
            with self.subTest(defect=defect):
                source = baseline
                checkout.mapping["test_alpha.py"] = {"jobs": ["tests-alpha", "check-lint"], "flake": True}
                if defect == "plain-write":
                    source += '\nfrom pathlib import Path\nPath("fixture").write_text("partial")\n'  # atomic-write: exempt intentionally forbidden source; never executed, must be refused by the fixture tree check
                    expected = "before filling it"
                elif defect == "embedded-write":
                    source += '\nPROGRAM = \'#!/usr/bin/python3\\nfrom pathlib import Path\\nPath("fixture").write_text("partial")\\n\'\n'  # atomic-write: exempt intentionally forbidden embedded source; never executed, must be refused by the fixture tree check
                    expected = "before filling it"
                else:
                    del checkout.mapping["test_alpha.py"]
                    expected = "test_alpha.py has no entry"
                checkout.write("test_alpha.py", source)
                checkout.write_mapping()
                checkout.commit(defect)
                with mock.patch.object(sds, "submit") as admitted:
                    status, lines = self.operate("run", checkout, inventory=True)
                self.assertEqual(status, flake_gate.ERROR_EXIT, lines)
                self.assertIn(expected, "\n".join(lines))
                self.assertIn("No Flake Gate build or repetition started", "\n".join(lines))
                admitted.assert_not_called()
                self.assertEqual(self.ran(), [])
                self.assertFalse(self.store_directory.exists())
                self.assertFalse((checkout.root / flake_gate.DIRECTORY / flake_gate.STATE_FILE).exists())

    def test_tree_checks_run_again_without_retiring_existing_passes(self) -> None:
        checkout = self.checked_checkout()
        checkout.change("test_alpha.py")
        key = self.flake_key(checkout, "tests-alpha", "test_alpha.py")
        status, lines = self.operate("run", checkout, inventory=True)
        self.assertEqual(status, 0, lines)
        self.assertEqual(self.ran().count("tests-alpha"), 5)
        record = self.store().passes(key)
        checkout.commit_file(
            "helper.py",
            'from pathlib import Path\nPath("fixture").write_text("partial")\n',  # atomic-write: exempt forbidden helper source is scanned, never executed
            "invalid unflagged helper after proof",
        )
        with mock.patch.object(sds, "submit") as admitted:
            status, lines = self.operate("run", checkout, inventory=True)
        self.assertEqual(status, flake_gate.ERROR_EXIT, lines)
        admitted.assert_not_called()
        self.assertEqual(self.ran().count("tests-alpha"), 5)
        self.assertEqual(self.store().passes(key), record)
        checkout.commit_file("helper.py", "HELPER = 2\n", "repair unflagged helper")
        status, lines = self.operate("run", checkout, inventory=True)
        self.assertEqual(status, 0, lines)
        self.assertEqual(self.ran().count("tests-alpha"), 5)
        self.assertEqual(self.store().passes(key), record)

    def test_the_tree_check_takes_a_pass_a_gate_kept_and_keeps_none_of_its_own(self) -> None:
        # Flake Gate takes a pass from the shared tree-check cache (scripts/tree_check_memo.py) but
        # keeps none of its own because its guard requires clean git and all flake proofs.
        # In-process runs stand in for scripts/flake_gate.py startup measurements and key on the
        # module's private checker, not the checkout that other jobs mutate.
        import tree_check_memo
        checkout = self.checked_checkout()
        checkout.change("test_alpha.py")
        kept = self.store_directory / "tree-checks"

        def said(lines: list[str]) -> list[str]:
            return [line for line in lines if line.startswith("Tree check: kept pass")]

        with mock.patch.object(tree_check_memo, "_code_refused", return_value=None, create=True), \
                mock.patch.object(tree_check_memo, "_changed_since_start", return_value=None, create=True), \
                mock.patch.object(tree_check_memo, "_inputs_refused", return_value=None, create=True):
            status, lines = self.operate("run", checkout, inventory=True)
            self.assertEqual(status, 0, lines)
            self.assertEqual(said(lines), [])
            self.assertEqual(list(kept.glob("*.json")), [], "a Flake Gate keeps no pass of its own")
            with mock.patch.dict(os.environ, self.variables(checkout)), redirect_stdout(io.StringIO()):
                gate = tree_check_memo.KeptPasses(self.store_directory, by="a gate")
                self.assertEqual(test_jobs.check(checkout.root, kept=gate), 0)
            self.assertEqual(len(list(kept.glob("*.json"))), 1)
            status, lines = self.operate("run", checkout, inventory=True)
            self.assertEqual(status, 0, lines)
            self.assertEqual(len(said(lines)), 1, lines)
            elsewhere = self.store_directory.parent / "no-kept-passes"
            elsewhere.mkdir()
            status, lines = self.operate("run", checkout, inventory=True, tree_cache=elsewhere)
            self.assertEqual(status, 0, lines)
            self.assertEqual(said(lines), [])

    def test_a_flake_gate_test_run_without_the_fixture_fails_before_it_begins(self) -> None:
        # A test case of this module subclassed in a module without the fixture would key the job's own checkout,
        # whatever that module names: its setUp fails before the test begins.
        ran = []

        class Elsewhere(FlakeGateTestCase):
            def test_run(self) -> None:
                ran.append(self.id())

        Elsewhere.__module__ = "a_module_without_the_fixture"
        self.addCleanup(kept_pass_fixture.setUpModule)
        kept_pass_fixture.tearDownModule()
        result = unittest.TestResult()
        Elsewhere("test_run").run(result)
        self.assertEqual(ran, [])
        self.assertEqual([len(result.failures), len(result.errors)], [1, 0], result.errors)
        self.assertIn("tests/vm/kept_pass_fixture.py", result.failures[0][1])


class SelectionTests(FlakeGateTestCase):
    def test_a_changed_flagged_file_needs_its_tests_jobs_only(self) -> None:
        checkout = self.checkout()
        checkout.change("test_alpha.py")
        selection = self.select(checkout)
        self.assertEqual([(proof.job.id, proof.path) for proof in selection.proofs],
                         [("tests-alpha", "test_alpha.py")],
                         "the flagged file also names check-lint, which a Flake Gate never repeats")
        self.assertEqual(selection.proofs[0].key, self.flake_key(checkout, "tests-alpha", "test_alpha.py"))

    def test_an_unflagged_or_unchanged_file_needs_nothing(self) -> None:
        checkout = self.checkout()
        checkout.change("helper.py")
        self.assertEqual(self.select(checkout).proofs, [])

    def test_a_checkout_without_a_base_selects_nothing(self) -> None:
        checkout = self.checkout()
        checkout.change("test_alpha.py")
        selection = self.select(checkout, declared=False)
        self.assertIsNone(selection.base)
        self.assertEqual(selection.proofs, [])

    def test_the_key_follows_the_flagged_content_and_nothing_else_of_the_job(self) -> None:
        checkout = self.checkout()
        checkout.change("test_alpha.py")
        before = self.select(checkout).proofs[0].key
        # Another input of the same job changes: the runs already made stand.
        checkout.change("helper.py")
        self.assertEqual(self.select(checkout).proofs[0].key, before)
        # The flagged file itself changes again: its runs are owed afresh.
        checkout.change("test_alpha.py", "again\n")
        self.assertNotEqual(self.select(checkout).proofs[0].key, before)

    def test_a_deleted_flagged_file_needs_no_runs(self) -> None:
        checkout = self.checkout()
        checkout.delete("test_alpha.py")
        del checkout.mapping["test_alpha.py"]
        checkout.write_mapping()
        checkout.commit("remove the test")
        self.assertEqual(self.select(checkout).proofs, [])


class RunTests(FlakeGateTestCase):
    def test_public_flake_gate_runs_five_passes_through_sdscheduler(self) -> None:
        checkout = self.checkout()
        checkout.change("test_alpha.py")
        status, lines = self.operate("run", checkout)
        self.assertEqual(status, 0, lines)
        self.assertEqual(len(self.scheduler.submissions), 1)
        specs = self.scheduler.submissions[0]["job_specs"]
        self.assertEqual(len(specs), 5)
        self.assertEqual([spec["pass"] for spec in specs], [1, 2, 3, 4, 5])
        self.assertTrue(all("required" not in target for spec in specs for target in spec["flake_targets"]),
                        "how many runs make a proof is SDScheduler's number, never the request's")
        self.assertTrue(self.store().proven(self.flake_key(checkout, "tests-alpha", "test_alpha.py")))

    def test_a_checkout_that_changed_under_the_flake_gate_is_what_its_last_line_names(self) -> None:
        checkout = self.checkout()
        checkout.change("test_alpha.py")
        original = flake_gate.checkout_is_clean
        calls = [0]

        def dirty_mid_run(root):
            calls[0] += 1
            return original(root) if calls[0] <= 1 else False

        with mock.patch.object(flake_gate, "checkout_is_clean", side_effect=dirty_mid_run):
            with self.assertRaisesRegex(flake_gate.FlakeGateError, "checkout changed"):
                self.operate("run", checkout)

    def test_a_scheduler_refusal_with_no_failed_run_is_said_as_that_not_as_a_failed_run(self) -> None:
        checkout = self.checkout()
        checkout.jobs[1] = job("tests-alpha", "echo 'SeedDesk host unusable: fixture refusal'; exit 78",
                               "tests", depends_on=["build-thing"])
        checkout.write_definitions()
        checkout.base = checkout.commit("host unusable test")
        checkout.change("test_alpha.py")
        status, lines = self.operate("run", checkout)
        self.assertEqual(status, flake_gate.HOST_UNAVAILABLE_STATUS, lines)
        self.assertFalse(any("failed:" in line or "run failed" in line for line in lines if "no run failed" not in line),
                         "\n".join(lines))
        self.assertTrue(any("The Flake Gate did not finish, and no run failed:" in line
                            for line in lines), "\n".join(lines))

    def test_failed_prerequisite_build_materializes_log_tail_when_host_path_is_unreadable(self) -> None:
        checkout = self.checkout()
        checkout.jobs[0] = job(
            "build-thing",
            'echo "error[E0433]: cannot find crate seeddesk_app_ui"; exit 101',
            "build",
            skip_hashing=True,
        )
        checkout.write_definitions()
        checkout.base = checkout.commit("failing build prerequisite")
        checkout.change("test_alpha.py")

        # Simulate a Mutator chat sandbox where the host log path reported by SDScheduler
        # does not exist on disk inside the sandbox, leaving only IPC log_tail delivery.
        def mask_failed_log(msg):
            if msg.get("event") == "job_finished" and msg.get("state") == "failed":
                return dict(msg, log="/host-only/unreadable.log", local_log="/host-only/unreadable.log")
            return msg

        with self.patch_follow_events(mask_failed_log):
            status, lines = self.operate("run", checkout)
        self.assertEqual(status, flake_gate.ERROR_EXIT, "\n".join(lines))
        joined = "\n".join(lines)
        self.assertIn("error[E0433]: cannot find crate seeddesk_app_ui", joined)
        self.assertIn("build-thing failed", joined)
        materialized = checkout.root / ".artifacts" / "test-jobs" / "runs" / "build-thing" / "output.log"
        self.assertTrue(materialized.is_file(), f"expected sandbox-readable log at {materialized}")
        self.assertIn("error[E0433]: cannot find crate seeddesk_app_ui", materialized.read_text())

    def test_five_passing_runs_establish_the_proof_after_the_build_they_need(self) -> None:
        checkout = self.checkout()
        checkout.change("test_alpha.py")
        status, lines = self.operate("run", checkout)
        self.assertEqual(status, 0, "\n".join(lines))
        self.assertEqual(self.ran().count("tests-alpha"), 5)
        self.assertEqual(self.ran().count("build-thing"), 1)
        self.assertLess(self.ran().index("build-thing"), self.ran().index("tests-alpha"))
        self.assertNotIn("check-lint", self.ran())
        self.assertTrue(self.store().proven(self.flake_key(checkout, "tests-alpha", "test_alpha.py")))
        self.assertIn("Flake Gate satisfied. Run make check to validate this commit.", lines)
        self.assertEqual(len(self.scheduler.submissions), 1)
        specs = self.scheduler.submissions[0]["job_specs"]
        self.assertEqual(len(specs), 5)
        self.assertFalse(self.scheduler.submissions[0]["record_proofs"])
        self.assertTrue(all(spec["focus"] == ["test_alpha"] for spec in specs), specs)
        self.assertNotIn("after_occurrences", specs[0])
        self.assertTrue(all(spec.get("after_occurrences") == ["tests-alpha#run-1"] for spec in specs[1:]), specs)
        # Only background work may wait while a job's other runs start beside its first.
        floor = self.scheduler.submissions[0]["early_occurrences_over"]
        self.assertEqual(floor, [0, -49])
        for holds_back, tiers in (
                (True, (sds.TIER_HIGH_PRIORITY, sds.TIER_MERGE_MANAGER, sds.TIER_NORMAL)),
                (False, (sds.TIER_APP_REBUILD, sds.TIER_FLAKE_HUNT))):
            for tier in tiers:
                self.assertEqual([sds.APP_TIER_MUTATOR, tier] >= floor, holds_back, tier)
        before = len(self.ran())
        status, lines = self.operate("run", checkout)
        self.assertEqual(status, 0)
        self.assertEqual(len(self.ran()), before)
        self.assertEqual(self.operate("check", checkout)[0], 0)

    def test_an_interruption_keeps_its_passes_and_only_the_missing_runs_are_made(self) -> None:
        checkout = self.checkout()
        checkout.change("test_alpha.py")
        key = self.flake_key(checkout, "tests-alpha", "test_alpha.py")
        for run in (1, 2, 3):
            self.store().record_flake_pass(key, job="tests-alpha", path="test_alpha.py", blob=None,
                                           environment=None, run=run, started=0.0 + run, commit=checkout.base)
        status, lines = self.operate("run", checkout)
        self.assertEqual(status, 0, "\n".join(lines))
        self.assertEqual(self.ran().count("tests-alpha"), 2)
        self.assertTrue(self.store().proven(key))

    def test_a_failed_run_deletes_every_pass_of_its_key_and_five_passes_prove_it(self) -> None:
        key = "f" * 64
        other = "e" * 64
        store = self.store()
        for passes in range(1, 4):
            self.assertEqual(store.record_flake_pass(key), passes)
        store.record_flake_pass(other)
        self.assertFalse(store.proven(key))
        self.assertEqual(store.fail_flake(key), 3)
        self.assertEqual((store.passes(key), store.passes(other)), (0, 1))
        for passes in range(1, 5):
            self.assertEqual(store.record_flake_pass(key), passes)
            self.assertFalse(store.proven(key))
        self.assertEqual(store.record_flake_pass(key), 5)
        self.assertTrue(store.proven(key))
        self.assertEqual(store.record_flake_pass(key), 5)
        self.assertEqual((self.store_directory / FLAKE_PROOFS).read_text().splitlines().count(key), 5)

    def test_a_failed_run_clears_the_passes_so_the_five_start_again(self) -> None:
        checkout = self.checkout()
        write_file(self.marks / "fail-once", "")
        checkout.change("test_alpha.py")
        key = self.flake_key(checkout, "tests-alpha", "test_alpha.py")
        status, lines = self.operate("run", checkout)
        self.assertEqual(status, flake_gate.ERROR_EXIT, "\n".join(lines))
        # Every pass recorded before the failure is deleted, and a run that
        # passed after it had started before it: none of them counts.
        self.assertEqual(self.store().passes(key), 0)
        standing = self.projection(checkout)["checks"][0]["standing"]
        self.assertEqual(standing["standing"], "failed")
        self.assertIn(standing["attempted"], range(1, 6))
        self.assertTrue(standing["detail"].startswith("The failed run's log is "), standing)
        self.assertEqual(self.operate("check", checkout)[0], flake_gate.REQUIRED_EXIT)
        write_file(self.marks / "ran", "")
        status, lines = self.operate("run", checkout)
        self.assertEqual(status, 0, "\n".join(lines))
        self.assertEqual(self.ran().count("tests-alpha"), 5)
        self.assertTrue(self.store().proven(key))

    def failing_beside_an_independent_job(self) -> Checkout:
        """
        tests-alpha waits for gamma-started before failing, and build-gamma finishes only once the
        projection shows that failure, so keep-going is decided before tests-gamma starts.
        This avoids tests-alpha failing before build-gamma is running, since the gate starts one job
        per tick.
        """

        checkout = self.checkout()
        state = checkout.root / flake_gate.DIRECTORY / flake_gate.STATE_FILE
        checkout.jobs[1] = job("tests-alpha", 'i=0; until [ -e "$MARKS/gamma-started" ]; do i=$((i+1)); '
                               '[ $i -lt 600 ] || exit 4; sleep 0.1; done; '  # sleep: exempt bounded wait for build-gamma's start mark, which no event announces to a shell job
                               'echo tests-alpha >> "$MARKS/ran"; echo "this run failed"; exit 3',  # atomic-write: exempt a run log appended by every run; ran() reads it after the gate returns
                               "tests", depends_on=["build-thing"])
        checkout.jobs += [
            job("build-gamma", 'touch "$MARKS/gamma-started"; '
                f"i=0; until grep -qs '\"standing\": \"failed\"' '{state}'; do i=$((i+1)); "
                "[ $i -lt 600 ] || exit 4; sleep 0.1; done; "  # sleep: exempt bounded wait for the gate's own failure in its projection, which no event announces to a shell job
                'echo build-gamma >> "$MARKS/ran"', "build", skip_hashing=True),  # atomic-write: exempt a run log appended by every run; ran() reads it after the gate returns
            job("tests-gamma", recorded("tests-gamma"), "tests", depends_on=["build-gamma"]),
        ]
        checkout.write_definitions()
        checkout.mapping["test_gamma.py"] = {"jobs": ["tests-gamma"], "flake": True}
        checkout.write_mapping()
        checkout.write("test_gamma.py", "GAMMA = 1\n")
        checkout.base = checkout.commit("an independent test job")
        checkout.change("test_alpha.py")
        checkout.change("test_gamma.py")
        return checkout

    def test_by_default_a_failed_run_stops_new_starts(self) -> None:
        checkout = self.failing_beside_an_independent_job()
        status, lines = self.operate("run", checkout)
        self.assertEqual(status, flake_gate.ERROR_EXIT, "\n".join(lines))
        self.assertEqual(self.ran().count("tests-alpha"), 1)
        self.assertEqual(self.ran().count("build-gamma"), 1, "a job already running finishes")
        self.assertNotIn("tests-gamma", self.ran(), "nothing starts after the first failure")
        self.assertTrue(any("No further job starts" in line for line in lines), "\n".join(lines))
        self.assertFalse(self.store().proven(self.flake_key(checkout, "tests-gamma", "test_gamma.py")))
        self.assertTrue(any(line.startswith("The Flake Gate failed: tests-alpha run 1 failed; 9 jobs did not start")
                            for line in lines), "\n".join(lines))

    def test_keep_going_runs_every_independent_run_and_still_fails(self) -> None:
        checkout = self.failing_beside_an_independent_job()
        status, lines = self.operate("run", checkout, keep_going=True)
        self.assertEqual(status, flake_gate.ERROR_EXIT, "\n".join(lines))
        self.assertIn("KEEP_GOING=1: independent runs continue after failures; any failed run fails the "
                      "Flake Gate. Passing runs stay recorded.", lines)
        self.assertEqual(self.ran().count("tests-gamma"), 5)
        self.assertTrue(self.store().proven(self.flake_key(checkout, "tests-gamma", "test_gamma.py")))
        # The failed proof's remaining runs stayed pending: a pass now would
        # count toward the five its repair starts again.
        self.assertEqual(self.ran().count("tests-alpha"), 1)
        self.assertEqual(self.store().passes(self.flake_key(checkout, "tests-alpha", "test_alpha.py")), 0)
        alpha = next(row for row in self.projection(checkout)["checks"] if row["path"] == "test_alpha.py")
        self.assertEqual((alpha["standing"]["standing"], alpha["standing"]["attempted"]), ("failed", 1))
        self.assertTrue(any("Independent runs continue; the remaining runs of its flake proofs" in line
                            for line in lines), "\n".join(lines))
        self.assertFalse(any("No further job starts" in line for line in lines), "\n".join(lines))
        self.assertIn("The Flake Gate failed: tests-alpha run 1 failed; 4 jobs did not start and stay pending. "
                      "Runs that passed are kept, and a failed run starts its flake proofs' runs again once it "
                      "is repaired.", lines)
        self.assertTrue(any(line.startswith("tests-alpha run 1: FAILED: ") for line in lines), "\n".join(lines))
        self.assertEqual(self.operate("check", checkout)[0], flake_gate.REQUIRED_EXIT)

    def test_runs_started_beside_a_failing_first_run_finish_and_count_for_nothing(self) -> None:
        for keep_going in (False, True):
            with self.subTest(keep_going=keep_going):
                self.runs_beside_a_failing_first_run(keep_going)

    def runs_beside_a_failing_first_run(self, keep_going: bool) -> None:
        """Runs 1 and 3 fail once all five have started; the others pass after that failure shows."""

        directory = temp_dir(self, dir=self.directory)
        checkout = Checkout(directory)
        state = checkout.root / flake_gate.DIRECTORY / flake_gate.STATE_FILE
        started = f"{self.marks}/{directory.name}-started"
        os.mkdir(started)
        wait = 'i=0; until {}; do i=$((i+1)); [ $i -lt 600 ] || exit 4; sleep 0.1; done; '  # sleep: exempt bounded wait for the other runs' start marks and the gate's projection, which no event announces to a shell job
        seed = "$SEEDDESK_LOCK_CONTENTION_SEED"
        failing = " || ".join(f'[ "{seed}" = {flake_gate.pass_seed(run)} ]' for run in (1, 3))
        checkout.jobs[1] = job(
            "tests-alpha",
            f'touch "{started}/{seed}"; ' + wait.format(f'[ "$(ls "{started}" | wc -l)" -ge 5 ]')
            + f'if {failing}; then echo "this run failed"; exit 3; fi; '
            + wait.format(f"grep -qs '\"standing\": \"failed\"' '{state}'") + RAN_ONE_TEST,
            "tests", depends_on=["build-thing"])
        checkout.write_definitions()
        checkout.base = checkout.commit("runs that meet each other")
        checkout.change("test_alpha.py", directory.name)
        self.scheduler.nothing_else_queued = True
        self.scheduler.max_workers = 5
        status, lines = self.operate("run", checkout, keep_going=keep_going)
        output = "\n".join(lines)
        self.assertEqual(status, flake_gate.ERROR_EXIT, output)
        self.assertEqual(len(os.listdir(started)), 5, "every run started beside the first")
        self.assertEqual(self.store().passes(self.flake_key(checkout, "tests-alpha", "test_alpha.py")), 0)
        self.assertTrue(any(line.startswith("The Flake Gate failed: tests-alpha runs 1 and 3 failed. ")
                            for line in lines), output)
        self.assertIn("tests-alpha: runs 1 and 3 failed and runs 2, 4 and 5 passed on this same commit.", lines)
        uncounted = [line for line in lines if line.endswith(
            "; it started before another run of the same content failed, so it does not count.")]
        self.assertEqual(sorted(line.split(" passed in ")[0] for line in uncounted),
                         [f"tests-alpha run {run}" for run in (2, 4, 5)], output)
        self.assertEqual(sum(": FAILED: " in line for line in lines), 1, output)

    def test_keep_going_is_an_option_of_run_only(self) -> None:
        with capture_streams():
            for operation in ("check", "status"):
                with self.subTest(operation=operation), self.assertRaises(SystemExit) as refused:
                    flake_gate.main(["--root", os.fspath(self.directory), operation, "--keep-going"])
                self.assertEqual(refused.exception.code, 2)

    def two_job_checkout(self) -> Checkout:
        checkout = self.checkout()
        checkout.jobs.append(job("tests-beta", recorded("tests-beta"), "tests", depends_on=["build-thing"]))
        checkout.write_definitions()
        checkout.mapping["test_beta.py"] = {"jobs": ["tests-beta"], "flake": True}
        checkout.write_mapping()
        checkout.base = checkout.commit("a second test job")
        checkout.change("test_alpha.py")
        checkout.change("test_beta.py")
        return checkout

    def test_the_runs_are_planned_pass_by_pass(self) -> None:
        checkout = self.two_job_checkout()
        selection = self.select(checkout)
        # Run 1 of tests-alpha already passed: it is not made again, and
        # the pass it belongs to still runs before anyone's second run.
        self.store().record_flake_pass(selection.proofs[0].key, job="tests-alpha", path="test_alpha.py",
                                       blob=None, environment=None, run=1, started=1.0,
                                       commit=checkout.base)
        planned = self.planned(checkout, selection)
        self.assertEqual([job.id for job in planned if not isinstance(job, flake_gate.FlakeRun)], ["build-thing"])
        self.assertEqual(
            [(run.job.id, run.run) for run in planned if isinstance(run, flake_gate.FlakeRun)],
            [("tests-beta", 1),
             ("tests-alpha", 2), ("tests-beta", 2),
             ("tests-alpha", 3), ("tests-beta", 3),
             ("tests-alpha", 4), ("tests-beta", 4),
             ("tests-alpha", 5), ("tests-beta", 5)],
            "every job's first run comes before any job's second, so a broken test fails in the first pass")

    def test_runs_repeat_only_the_tests_of_the_changed_test_files(self) -> None:
        checkout = self.checkout()
        checkout.mapping["fixture_helper.py"] = {"jobs": ["tests-alpha"], "flake": True}
        checkout.write_mapping()
        checkout.write("fixture_helper.py", "helper = 1\n")
        checkout.base = checkout.commit("a shared helper beside the test module")
        checkout.change("test_alpha.py")
        planned = self.planned(checkout, self.select(checkout))
        runs = [run for run in planned if isinstance(run, flake_gate.FlakeRun)]
        self.assertEqual({run.focus for run in runs}, {("test_alpha",)},
                         "a changed test module's runs repeat its own tests, not the whole job")
        self.assertEqual({run.candidate_identity() for run in runs}, {("tests-alpha", "tests")},
                         "admitted on the whole job's estimate, which can only overstate a focused run")
        checkout.change("fixture_helper.py")
        planned = self.planned(checkout, self.select(checkout))
        self.assertEqual({run.focus for run in planned if isinstance(run, flake_gate.FlakeRun)}, {()},
                         "a changed helper may affect any test, so its job's runs repeat the whole job")

    def test_a_changed_file_names_the_tests_it_holds(self) -> None:
        files = {"crates/app/Cargo.toml": "a", "Cargo.toml": "b"}
        for path, focus in (("tests/vm/test_flake_gate.py", ("test_flake_gate",)),
                            ("tests/vm/flake_helper.py", None),
                            ("crates/app/src/frontend/tests/hosted.rs", ("frontend::tests::hosted",)),
                            ("crates/app/src/frontend/tests/mod.rs", ("frontend::tests",)),
                            ("src/compositor/tests.rs", ("compositor::tests",)),
                            ("crates/app/src/lib.rs", None), ("crates/app/src/bin/tool/main.rs", None),
                            ("crates/app/tests/integration.rs", None), ("lonely/src/a.rs", None),
                            ("crates/app/fixtures/data.json", None)):
            with self.subTest(path=path):
                self.assertEqual(flake_gate.file_focus(path, files), focus)

    def test_a_rust_file_names_its_test_functions_wherever_it_is_brought_in(self) -> None:
        import test_job_rust

        files = {"crates/app/Cargo.toml": "a"}
        # Included into `desktop::tests` with include!, as the desktop's test files are.
        source = textwrap.dedent("""\
            #[test]
            fn a_typed_start_menu_keeps_its_keys() {}

            #[test]
            #[should_panic]
            pub(crate) fn a_closed_menu_refuses_input() {}

            fn helper() {}
        """).encode()
        focus = flake_gate.file_focus("crates/app/src/tests/start_menu.rs", files, source)
        self.assertEqual(focus, ("tests::start_menu", "::a_typed_start_menu_keeps_its_keys",
                                 "::a_closed_menu_refuses_input"))
        listed = ["desktop::tests::a_typed_start_menu_keeps_its_keys", "desktop::tests::a_closed_menu_refuses_input",
                  "desktop::tests::an_unrelated_test", "desktop::state::tests::helper_is_no_test"]
        self.assertEqual(test_job_rust.narrowed(listed, list(focus)), listed[:2],
                         "the file's own tests where include! put them, and no other")
        # `#[path = "fonts_tests.rs"] mod tests;` lies in fonts::tests, not fonts_tests.
        self.assertEqual(flake_gate.file_focus("crates/app/src/text_layout/fonts_tests.rs", files,
                                               b"#[test]\nfn shapes() {}\n"),
                         ("text_layout::fonts_tests", "::shapes"))
        self.assertEqual(test_job_rust.narrowed(["text_layout::fonts::tests::shapes"], ["text_layout::fonts_tests",
                                                                                        "::shapes"]),
                         ["text_layout::fonts::tests::shapes"])
        # Tests a macro generates, or an attribute this reading cannot follow,
        # leave only the module: a focus that names nothing runs the whole job.
        for unreadable in (b"macro_rules! cases { () => { #[test] fn generated() {} } }\ncases!();\n",
                           b'#[test]\n#[should_panic(expected = "a [b]")]\nfn bracketed() {}\n'):
            with self.subTest(source=unreadable[:20]):
                self.assertEqual(flake_gate.file_focus("crates/app/src/tests/cases.rs", files, unreadable),
                                 ("tests::cases",))

    def test_required_occurrences_name_their_run_and_content_and_stay_after_a_failure(self):
        # SDScheduler keeps no failure: a failed run deletes its key's passes and the runs are numbered again
        # from those still held, so the same run of the same content keeps its identity.
        checkout = self.checkout()
        checkout.change('test_alpha.py')
        selection = self.select(checkout)
        before = self.planned(checkout, selection)
        again = self.planned(checkout, selection)
        self.assertEqual([run.execution_id for run in before], [run.execution_id for run in again])
        proof = selection.proofs[0]
        self.store().fail_flake(proof.key)
        after = self.planned(checkout, selection)
        old = {run.execution_id for run in before if isinstance(run, flake_gate.FlakeRun)}
        new = {run.execution_id for run in after if isinstance(run, flake_gate.FlakeRun)}
        self.assertEqual(len(new), 5)
        self.assertEqual(old, new)
        self.assertEqual([run.contention_seed for run in before if isinstance(run, flake_gate.FlakeRun)],
                         [run.contention_seed for run in after if isinstance(run, flake_gate.FlakeRun)])

    def test_each_pass_meets_lock_contention_on_a_seed_of_its_own(self) -> None:
        # Five runs on one schedule of injected lock holders would be five
        # chances at one interleaving; each pass is handed a seed of its own,
        # and every job of one pass the same one.
        checkout = self.two_job_checkout()
        with mock.patch.object(flake_gate, "CONTENTION_SEED_BASE", (1 << 64) - 3):
            status, lines = self.operate("run", checkout)
        self.assertEqual(status, 0, "\n".join(lines))
        expected = [str(flake_gate.pass_seed(run, (1 << 64) - 3)) for run in range(1, 6)]
        self.assertEqual(expected, ["18446744073709551614", "18446744073709551615", "0", "1", "2"])
        for name in ("tests-alpha", "tests-beta"):
            self.assertEqual(sorted(seed for ran, seed in self.seeds() if ran == name), sorted(expected), name)
        self.assertIn("Each pass meets lock contention on a seed of its own (pass 1: 18446744073709551614, "
                      "pass 2: 18446744073709551615, pass 3: 0, pass 4: 1, pass 5: 2)", "\n".join(lines))

    def test_one_run_counts_for_every_changed_flagged_file_naming_the_job(self) -> None:
        checkout = self.checkout()
        checkout.write_files({"test_beta.py": "def test_two():\n    pass\n", "test_alpha.py": ALPHA.format(timeout=4)})
        checkout.mapping["test_beta.py"] = {"jobs": ["tests-alpha"], "flake": True}
        checkout.write_mapping()
        checkout.commit("change one test file and add another")
        status, lines = self.operate("run", checkout)
        self.assertEqual(status, 0, "\n".join(lines))
        self.assertEqual(self.ran().count("tests-alpha"), 5, "five runs serve both files")
        for name in ("test_alpha.py", "test_beta.py"):
            self.assertTrue(self.store().proven(self.flake_key(checkout, "tests-alpha", name)))

    def test_the_flake_gate_refuses_an_uncommitted_checkout(self) -> None:
        checkout = self.checkout()
        checkout.change("test_alpha.py")
        checkout.write("test_alpha.py", "edited\n")
        with self.assertRaisesRegex(flake_gate.FlakeGateError, "Commit the intended changes"):
            self.operate("run", checkout)

    def test_a_changed_vm_case_body_takes_no_runs_but_its_widened_budgets_are_reported(self) -> None:
        checkout = self.checkout()
        checkout.commit_file("case_fake.py", CASE.format(timeout=50), "widen a VM case deadline")
        self.assertEqual(self.select(checkout).proofs, [],
                         "a VM job's flakes are the flake hunt's and ordinary gates' to find")
        widened = ("case_fake.py: (module) states CASE_TIMEOUT_SECONDS as 50, which this candidate "
                   "widened from 5.")
        for operation in ("status", "run"):
            with self.subTest(operation=operation):
                status, lines = self.operate(operation, checkout)
                self.assertEqual(status, 0, "\n".join(lines))
                self.assertTrue(any(widened in line for line in lines), "\n".join(lines))
        self.assertEqual(self.operate("check", checkout)[0], 0)
        self.assertEqual(self.ran(), [], "no VM job and no build ran for a VM case body")


class PrivateWorktreeGateTests(FlakeGateTestCase):
    """A linked worktree's own `make check` runs the Flake Gate its commit
    still needs before its jobs (`flake_gate.ensure`), against the base it
    finds itself: where HEAD meets the branch the primary checkout stands on."""

    def linked(self, checkout: Checkout) -> Path:
        return add_worktree(checkout.root, self.directory / "linked", branch="work")

    @staticmethod
    def change_in(linked: Path, name: str) -> str:
        with (linked / name).open("a") as stream:
            stream.write("# changed in the linked worktree\n")
        git(linked, "commit", "-q", "-am", f"change {name}")
        return git(linked, "rev-parse", "HEAD")

    def linked_change(self, name: str = "test_alpha.py") -> tuple[Checkout, Path, str]:
        checkout = self.checkout()
        linked = self.linked(checkout)
        return checkout, linked, self.change_in(linked, name)

    def test_a_linked_worktree_selects_its_own_changes_without_a_declaration(self) -> None:
        checkout, linked, head = self.linked_change()
        selection = self.select(checkout, root=linked, declared=False)
        self.assertEqual((selection.head, selection.base), (head, checkout.base))
        self.assertEqual([(proof.job.id, proof.path) for proof in selection.proofs],
                         [("tests-alpha", "test_alpha.py")])
        self.assertIsNone(self.select(checkout, declared=False).base)

    def test_outstanding_flake_proofs_are_run_before_the_gate_goes_on(self) -> None:
        checkout, linked, _ = self.linked_change()
        status, lines = self.operate("check", checkout, root=linked, declared=False)
        self.assertEqual(status, flake_gate.REQUIRED_EXIT, "\n".join(lines))
        status, lines = self.operate("ensure", checkout, root=linked, declared=False)
        self.assertEqual(status, 0, "\n".join(lines))
        self.assertEqual(self.ran().count("tests-alpha"), flake_gate.REQUIRED_RUNS)
        self.assertTrue(any("runs the Flake Gate first" in line for line in lines), "\n".join(lines))
        # Inside make check it names what the gate does next, not a command to type.
        self.assertIn("Flake Gate satisfied. This gate goes on with its jobs.", lines)
        self.assertFalse([line for line in lines if "Run make check" in line], "\n".join(lines))
        self.assertTrue(self.store().proven(self.flake_key(checkout, "tests-alpha", "test_alpha.py", root=linked)),
                        "a private gate's runs are kept in the shared store under the content's own key")
        self.assertEqual(self.operate("check", checkout, root=linked, declared=False)[0], 0)

    def test_nothing_is_run_or_checked_again_while_every_flake_proof_stands(self) -> None:
        checkout = self.checkout()
        linked = self.linked(checkout)
        for name in ("helper.py", "test_alpha.py"):
            with self.subTest(name=name):
                self.change_in(linked, name)
                self.assertEqual(self.operate("ensure", checkout, root=linked, declared=False)[0], 0)
        ran = self.ran()
        # Every flake proof stands now: the gate's own tree check already ran,
        # so nothing is checked or run again.
        with mock.patch.object(test_jobs, "main", side_effect=AssertionError("a second tree check")):
            status, lines = self.operate("ensure", checkout, root=linked, declared=False)
        self.assertEqual(status, 0, "\n".join(lines))
        self.assertEqual(self.ran(), ran)

    def test_uncommitted_edits_owe_no_runs_so_the_dirty_diagnostic_runs(self) -> None:
        """
        make test-all on a dirty tree runs a diagnostic without reading/writing proofs or accepting
        anything.
        Because it owes no Flake Gate runs, ensure makes none and refuses nothing, and make
        gate-info reports ready.
        """
        import gate_readiness

        checkout, linked, _ = self.linked_change()
        write_file(linked / "notes.txt", "uncommitted\n")
        with mock.patch.object(test_jobs, "main", side_effect=AssertionError("a tree check")):
            status, lines = self.operate("ensure", checkout, root=linked, declared=False)
        self.assertEqual(status, 0, "\n".join(lines))
        self.assertEqual(self.ran(), [])
        self.assertTrue(any("uncommitted changes" in line and "runs every job without reading or writing a proof"
                            in line for line in lines), "\n".join(lines))
        readiness = gate_readiness.inspect(linked, worktree=None, environment={})
        self.assertTrue(readiness.test_all.ready, readiness)
        self.assertFalse(readiness.check.ready, "make check still asks for the commit first")

    def test_a_stopped_flake_gate_names_the_command_that_resumes_it(self) -> None:
        """A Flake Gate that stops inside a linked worktree's own gate names
        the command that runs that gate again: make check inside make check,
        make test-all inside make test-all, never make flake-gate."""
        checkout, linked, head = self.linked_change()
        cancelled = sds.WaitOutcome(state="cancelled", request_id=1, verdict={}, signal_number=signal.SIGINT)
        def interrupt_wait(req_id, **_kwargs):
            self.scheduler.cancel(req_id)
            return cancelled

        for name, patch in (("tree check", mock.patch.object(test_jobs, "main", return_value=1)),
                            ("interrupt", mock.patch.object(sds, "follow_wait", side_effect=interrupt_wait))):
            for command, accepts in (("make check", head), ("make test-all", None)):
                with self.subTest(name=name, command=command):
                    with patch:
                        status, lines = self.operate("ensure", checkout, root=linked, declared=False, accepts=accepts)
                    self.assertNotEqual(status, 0, "\n".join(lines))
                    self.assertTrue(any(f"{command} again" in line for line in lines), "\n".join(lines))
                    self.assertFalse([line for line in lines if "make flake-gate" in line], "\n".join(lines))

    def test_inside_make_check_a_checkout_changed_since_it_started_is_refused(self) -> None:
        """
        make check gates the clean commit it started on: any mid-run file edit or HEAD move is
        refused before Flake Gate runs.
        Otherwise a transient change could be undone before make check's closing checks.
        """
        checkout, linked, head = self.linked_change()
        write_file(linked / "notes.txt", "written while make check ran\n")
        with self.assertRaisesRegex(flake_gate.FlakeGateError, "changed after make check started"):
            self.operate("ensure", checkout, root=linked, declared=False, accepts=head)
        (linked / "notes.txt").unlink()
        with self.assertRaisesRegex(flake_gate.FlakeGateError, "changed after make check started"):
            self.operate("ensure", checkout, root=linked, declared=False, accepts=checkout.base)
        self.assertEqual(self.ran(), [])
        self.assertEqual(self.operate("ensure", checkout, root=linked, declared=False, accepts=head)[0], 0)
        self.assertEqual(self.ran().count("tests-alpha"), flake_gate.REQUIRED_RUNS)

    def test_inside_make_check_the_job_gate_refuses_to_plan_a_dirty_diagnostic(self) -> None:
        """A gate refuses, never diagnoses: under make check's word the job
        gate plans only the clean commit make check started on. Plain make
        test-all keeps its dirty diagnostic."""
        checkout, linked, head = self.linked_change("helper.py")
        write_file(linked / "notes.txt", "written while make check ran\n")
        lines: list[str] = []
        with mock.patch.dict(os.environ, self.variables(checkout, declared=False)), cancellation_scope():
            diagnostic = test_job_gate.plan_gate(linked, full_repository=False, store=self.store(), failed=())
            self.assertIn("uncommitted changes", diagnostic.note)
            with self.assertRaisesRegex(test_job_gate.GateError, "changed after make check started"):
                test_job_gate.plan_gate(linked, full_repository=False, store=self.store(), failed=(), accepts=head)
            status = test_job_gate.run(linked, hand_over=None, full_repository=False, say=lines.append,
                                       host=FastHost(), accepts=head)
            self.assertNotEqual(status, 0, "\n".join(lines))
            self.assertTrue(any("changed after make check started" in line for line in lines), "\n".join(lines))
            self.assertEqual(self.ran(), [], "nothing runs for a checkout make check did not start on")
            (linked / "notes.txt").unlink()
            with self.assertRaisesRegex(test_job_gate.GateError, "changed after make check started"):
                test_job_gate.plan_gate(linked, full_repository=False, store=self.store(), failed=(),
                                        accepts=checkout.base)
            plan = test_job_gate.plan_gate(linked, full_repository=False, store=self.store(), failed=(), accepts=head)
        self.assertEqual((plan.head, plan.base), (head, checkout.base))

    def test_after_the_gate_an_outstanding_flake_proof_still_refuses_acceptance(self) -> None:
        """make check's last word on flake proofs: whatever happened to its
        Flake Gate step, a commit with a flake proof outstanding is not
        accepted."""
        checkout, linked, _ = self.linked_change()
        status, lines = self.operate("check", checkout, root=linked, declared=False, after_gate=True)
        self.assertEqual(status, flake_gate.REQUIRED_EXIT, "\n".join(lines))
        self.assertTrue(any("accepts nothing" in line for line in lines), "\n".join(lines))
        self.assertFalse([line for line in lines if "has not started" in line], "\n".join(lines))
        self.assertEqual(self.operate("ensure", checkout, root=linked, declared=False)[0], 0)
        self.assertEqual(self.operate("check", checkout, root=linked, declared=False, after_gate=True)[0], 0)

    def test_a_failed_run_fails_the_private_gate_before_its_jobs(self) -> None:
        checkout, linked, _ = self.linked_change()
        write_file(self.marks / "fail-once", "")
        status, lines = self.operate("ensure", checkout, root=linked, declared=False)
        self.assertNotIn(status, (0, flake_gate.REQUIRED_EXIT), "\n".join(lines))
        self.assertEqual(self.operate("check", checkout, root=linked, declared=False)[0], flake_gate.REQUIRED_EXIT,
                         "a failed run leaves its flake proof outstanding")


class MergedGateTests(FlakeGateTestCase):
    """
    Tests flake_gate.ensure_after_merge after a mid-gate Mutator merge of main into a chat branch:
    in the same attempt it runs only flake proofs the merge made owed, and refuses anything else.
    Both branches modify test_alpha.py in non-conflicting places, and the broker outcome names the
    merge.
    """

    ATTEMPT = "a" * 32

    def setUp(self) -> None:
        super().setUp()
        self.refresh = self.directory / "refresh"
        self.refresh.mkdir()

    def chat(self, checkout: Checkout, name: str = "test_alpha.py") -> str:
        """The chat's own commit, proven by its own Flake Gate as make check requires before it starts."""
        checkout.checkout("chat", create=True)
        head = checkout.change(name, "the chat's change\n")
        self.assertEqual(self.operate("run", checkout)[0], 0)
        self.assertEqual(self.operate("check", checkout)[0], 0)
        self.ran_before_merge = len(self.ran())
        return head

    def canonical(self, checkout: Checkout, name: str = "test_alpha.py") -> str:
        """Canonical moves on with its own change to `name`, at the top so it merges with the chat's."""
        checkout.checkout("main")
        incoming = checkout.commit_file(name, "# canonical's change\n" + checkout.read_text(name),
                                        f"canonical changes {name}")
        checkout.checkout("chat")
        return incoming

    def merge(self, checkout: Checkout, incoming: str, *, outcome: bool = True) -> str:
        """What Mutator does for the gate: merge, then name the merge as the commit the gate goes on with."""
        merged = checkout.merge(incoming)
        if outcome:
            write_json(self.refresh / "outcome.json", {
                "schema": 1, "sequence": 1, "outcome": "merged", "head": merged, "reason": ""})
        return merged

    def merged_scenario(self, *, canonical_file: str = "test_alpha.py", outcome: bool = True) -> tuple[Checkout, str, str]:
        checkout = self.checkout()
        started = self.chat(checkout)
        incoming = self.canonical(checkout, canonical_file)
        self.merge(checkout, incoming, outcome=outcome)
        return checkout, started, incoming

    def after_merge(self, checkout: Checkout, started: str, incoming: str) -> tuple[int, list[str]]:
        with mock.patch.dict(os.environ, {test_job_gate.CANONICAL_REFRESH_ENVIRONMENT: os.fspath(self.refresh),
                                          flake_gate.ATTEMPT_ENV: self.ATTEMPT}):
            # The merged chat's base is canonical as it merged.
            return self.operate("ensure", checkout, merged_from=started, base=incoming)

    def test_a_merge_that_changed_a_flagged_file_makes_its_five_runs_and_goes_on(self) -> None:
        checkout, started, incoming = self.merged_scenario()
        with mock.patch.dict(os.environ, {test_job_gate.CANONICAL_REFRESH_ENVIRONMENT: os.fspath(self.refresh)}):
            status, lines = self.operate("check", checkout, base=incoming)
        self.assertEqual(status, flake_gate.REQUIRED_EXIT,
                         "the merged content is owed: without this step make check would refuse here")
        status, lines = self.after_merge(checkout, started, incoming)
        self.assertEqual(status, 0, "\n".join(lines))
        self.assertTrue(any("Mutator's merge into this gate" in line and "test_alpha.py" in line
                            for line in lines), "\n".join(lines))
        self.assertIn("Flake Gate satisfied. This gate goes on with its jobs.", lines)
        self.assertFalse([line for line in lines if "Run make check" in line or "Run make flake-gate" in line],
                         "\n".join(lines))
        self.assertEqual(self.ran()[self.ran_before_merge:].count("tests-alpha"), flake_gate.REQUIRED_RUNS)
        key = self.flake_key(checkout, "tests-alpha", "test_alpha.py")
        self.assertTrue(self.store().proven(key), "five passing runs of the merged content stand in the store")
        projection = self.projection(checkout)
        self.assertEqual((projection["operation"], projection["attempt"]),
                         (flake_gate.IN_GATE_OPERATION, self.ATTEMPT),
                         "the Mutator shows the runs as this gate's own")
        self.assertIsNone(projection["running"])
        with mock.patch.dict(os.environ, {test_job_gate.CANONICAL_REFRESH_ENVIRONMENT: os.fspath(self.refresh)}):
            self.assertEqual(self.operate("check", checkout, base=incoming)[0], 0)

    def test_a_failed_run_of_the_merged_content_stops_the_gate_and_keeps_the_proof_owed(self) -> None:
        checkout, started, incoming = self.merged_scenario()
        write_file(self.marks / "fail-once", "")
        status, lines = self.after_merge(checkout, started, incoming)
        self.assertNotIn(status, (0, flake_gate.REQUIRED_EXIT), "\n".join(lines))
        self.assertTrue(any(line.startswith("The Flake Gate failed: tests-alpha") for line in lines),
                        "\n".join(lines))
        self.assertEqual(self.operate("check", checkout, base=incoming)[0], flake_gate.REQUIRED_EXIT,
                         "a failed run leaves the merged content's flake proof outstanding")

    def test_a_proof_the_merge_did_not_make_owed_still_refuses(self) -> None:
        """The merge changed a flagged file of this chat's, but another of the
        chat's own flagged files was never repeated: the gate refuses rather
        than make runs the chat's own commits owe."""
        checkout = self.checkout()
        started = self.chat(checkout)
        started = checkout.change("test_beta.py", "the chat's unrepeated change\n")
        incoming = self.canonical(checkout)
        self.merge(checkout, incoming)
        before = len(self.ran())
        status, lines = self.after_merge(checkout, started, incoming)
        self.assertEqual(status, flake_gate.REQUIRED_EXIT, "\n".join(lines))
        self.assertTrue(any("left as it was" in line and "test_beta.py" in line for line in lines),
                        "\n".join(lines))
        self.assertIn("The merged commit's jobs have not started. Run make flake-gate, then run make check again.",
                      lines)
        self.assertEqual(len(self.ran()), before, "the refusal runs nothing")

    def test_a_merge_mutator_did_not_name_makes_no_runs(self) -> None:
        checkout, started, incoming = self.merged_scenario(outcome=False)
        before = len(self.ran())
        status, lines = self.after_merge(checkout, started, incoming)
        self.assertEqual(status, flake_gate.REQUIRED_EXIT, "\n".join(lines))
        self.assertTrue(any("cannot confirm" in line for line in lines), "\n".join(lines))
        self.assertEqual(len(self.ran()), before)

    def test_a_merge_that_left_every_flagged_file_alone_runs_nothing(self) -> None:
        checkout, started, incoming = self.merged_scenario(canonical_file="helper.py")
        before = len(self.ran())
        status, lines = self.after_merge(checkout, started, incoming)
        self.assertEqual(status, 0, "\n".join(lines))
        self.assertEqual(len(self.ran()), before)


class CheckAndSignOffTests(FlakeGateTestCase):
    def test_check_refuses_while_a_flake_proof_is_outstanding_and_names_it(self) -> None:
        checkout = self.checkout()
        checkout.change("test_alpha.py")
        status, lines = self.operate("check", checkout)
        self.assertEqual(status, flake_gate.REQUIRED_EXIT)
        self.assertIn("Flake Gate required: 1 flake proof is still outstanding.", lines)
        self.assertTrue(any("tests-alpha for test_alpha.py" in line for line in lines))
        self.assertEqual(self.ran(), [], "the refusal runs nothing")
        projection = self.projection(checkout)
        self.assertEqual(projection["operation"], "check")
        row = projection["checks"][0]
        self.assertEqual((row["identity"], row["name"], row["container"], row["fingerprint"], row["tier"]),
                         ("tests-alpha:test_alpha.py", "test_alpha.py", "tests-alpha",
                          self.flake_key(checkout, "tests-alpha", "test_alpha.py"), "tests-job"))
        self.assertEqual(row["standing"], {"standing": "outstanding"})

    def test_check_counts_the_passing_runs_held_and_the_gate_makes_the_rest(self) -> None:
        checkout = self.checkout()
        checkout.change("test_alpha.py")
        key = self.flake_key(checkout, "tests-alpha", "test_alpha.py")
        self.assertEqual(self.store().record_flake_pass(key), 1)
        status, lines = self.operate("check", checkout)
        self.assertEqual(status, flake_gate.REQUIRED_EXIT, "\n".join(lines))
        self.assertTrue(any("1 of 5 runs passed so far" in line for line in lines), lines)
        self.assertEqual(self.projection(checkout)["checks"][0]["standing"], {"standing": "outstanding"})
        status, lines = self.operate("run", checkout)
        self.assertEqual(status, 0, lines)
        self.assertEqual(self.ran().count("tests-alpha"), 4, "any five passes count: the one held and four more")
        self.assertEqual(self.store().passes(key), flake_gate.REQUIRED_RUNS)
        self.assertEqual(self.operate("check", checkout)[0], 0)

    def test_a_sign_off_writes_the_passing_runs_the_proof_lacks(self) -> None:
        checkout = self.checkout()
        checkout.change("test_alpha.py")
        key = self.flake_key(checkout, "tests-alpha", "test_alpha.py")
        self.store().record_flake_pass(key)
        self.store().record_flake_pass(key)
        self.assertTrue(self.store().sign_off_flake(key))
        self.assertEqual(self.store().passes(key), flake_gate.REQUIRED_RUNS)
        self.assertFalse(self.store().sign_off_flake(key), "a proven key needs nothing more")
        self.assertEqual(self.operate("check", checkout)[0], 0)
        row = self.projection(checkout)["checks"][0]
        self.assertEqual((row["standing"], row["passed_runs"]), ({"standing": "repeated"}, 5))
        status, _ = self.operate("run", checkout)
        self.assertEqual(status, 0)
        self.assertEqual(self.ran(), [], "a signed-off test is not repeated")

    def test_signing_off_one_pass_takes_one_run_off_the_proof(self) -> None:
        checkout = self.checkout()
        checkout.change("test_alpha.py")
        key = self.flake_key(checkout, "tests-alpha", "test_alpha.py")
        self.store().record_flake_pass(key)
        self.store().record_flake_pass(key)
        self.assertTrue(self.store().sign_off_flake_run(key))
        status, lines = self.operate("status", checkout)
        self.assertIn("tests-alpha for test_alpha.py: 3 of 5 runs passed so far", "\n".join(lines))
        self.assertEqual(self.projection(checkout)["checks"][0]["passed_runs"], 3)
        # A run the Flake Gate already planned is settled by it and skipped.
        selection = self.select(checkout)
        planned = [job for job in flake_gate.plan_runs(selection) if isinstance(job, flake_gate.FlakeRun)]
        self.assertEqual([run.run for run in planned], [4, 5])
        self.assertTrue(flake_gate._run_settled(selection, planned[0].proofs, 3))
        self.assertFalse(flake_gate._run_settled(selection, planned[0].proofs, 4))
        status, lines = self.operate("run", checkout)
        self.assertEqual(status, 0, "\n".join(lines))
        self.assertEqual(self.ran().count("tests-alpha"), 2, "runs 4 and 5 only")
        self.assertTrue(self.store().proven(key))
        status, lines = self.operate("status", checkout)
        self.assertIn("tests-alpha for test_alpha.py: repeated 5 times", "\n".join(lines))
        self.assertEqual(self.operate("check", checkout)[0], 0)

    def test_runs_signed_off_to_the_end_establish_the_proof_without_a_pass(self) -> None:
        checkout = self.checkout()
        checkout.change("test_alpha.py")
        key = self.flake_key(checkout, "tests-alpha", "test_alpha.py")
        for _ in range(flake_gate.REQUIRED_RUNS):
            self.assertTrue(self.store().sign_off_flake_run(key))
        self.assertFalse(self.store().sign_off_flake_run(key), "a proven key takes no sixth line")
        self.assertEqual(self.operate("check", checkout)[0], 0)
        row = self.projection(checkout)["checks"][0]
        self.assertEqual((row["standing"]["standing"], row["passed_runs"]), ("repeated", 5))
        self.assertEqual(self.operate("run", checkout)[0], 0)
        self.assertEqual(self.ran(), [], "nothing is left to repeat")

    def test_status_lists_every_proof_and_the_budgets_the_candidate_widened(self) -> None:
        checkout = self.checkout()
        checkout.commit_file("test_alpha.py", ALPHA.format(timeout=50), "widen a deadline")
        status, lines = self.operate("status", checkout)
        self.assertEqual(status, 0)
        text = "\n".join(lines)
        self.assertIn("1 flake proof: 0 established, 1 outstanding.", text)
        self.assertIn("test_alpha.py: test_alpha.T.test_one states T.test_one(timeout) as 50, which this "
                      "candidate widened from 5.", text)
        self.assertEqual(self.ran(), [])

    def test_status_says_which_asset_repositories_it_composed(self) -> None:
        checkout = self.checkout()
        checkout.change("test_alpha.py")
        status, lines = self.operate("status", checkout)
        self.assertEqual(status, 0, "\n".join(lines))
        self.assertEqual(lines[1], "No list of asset repositories was handed to this command "
                                   "(SEEDDESK_APP_REPOSITORIES is not set), so it composed SeedDesk alone.")
        # A chat opened a worktree in a repository with no commit yet, which
        # the host's list leaves out.
        clone = self.directory / "clones" / "blank"
        init_git_repo(clone, user_name=None, user_email=None)
        workspace = self.directory / "workspace"
        add_worktree(clone, workspace / "blank", branch="chat", orphan=True)
        listed = write_host_repositories(self.directory / "host-input.json", ())
        with mock.patch.dict(os.environ, {"SEEDDESK_APP_REPOSITORIES": os.fspath(listed),
                                          "SEEDDESK_MUTATOR_WORKSPACE": os.fspath(workspace)}):
            status, lines = self.operate("status", checkout)
        self.assertEqual(status, 0, "\n".join(lines))
        self.assertEqual(lines[1:3], [
            "The host's list of asset repositories (SEEDDESK_APP_REPOSITORIES) names none, so this composed "
            "SeedDesk alone.",
            f"This chat's workspace holds a worktree in the asset repository blank ({workspace / 'blank'}) whose "
            "branch has no commit yet, which the host's list leaves out until its first commit: nothing of it is "
            "in this answer.",
        ])

    def test_widened_budgets_read_each_asset_repositorys_head_and_base(self) -> None:
        checkout = self.checkout()
        checkout.write_definitions(extra={"app_job_slots": {"tests-app-": "tests-alpha"}})
        checkout.base = checkout.commit("declare the app test slot")

        mapping = {
            "seeddesk-app.toml": {"jobs": ["tests-app-lamp"]},
            "test_alpha.py": {"jobs": ["tests-app-lamp"], "flake": True},
        }
        repo, base = write_asset_repo(
            self.directory / "our-apps",
            {
                "lamp/seeddesk-app.toml": "",
                "lamp/TestJobDefinitions.json": {
                    "jobs": [job("tests-app-lamp", recorded("tests-app-lamp"), "tests")],
                },
                "lamp/tjm.json": mapping,
                "lamp/test_alpha.py": ALPHA.format(timeout=5),
            },
            user_name="Flake Gate",
        )
        mapping["test_beta.py"] = {"jobs": ["tests-app-lamp"], "flake": True}
        repo.write_files({
            "lamp/test_alpha.py": ALPHA.format(timeout=50),
            "lamp/test_beta.py": ALPHA.format(timeout=100),
            "lamp/tjm.json": mapping,
        })
        repo.commit("widen one budget and add a test")

        listed = self.directory / "host-input.json"
        for repository_base in (base, None):
            with self.subTest(base=repository_base):
                write_host_repositories(listed, [("our-apps", repo.root, repository_base)])
                with mock.patch.dict(os.environ, {"SEEDDESK_APP_REPOSITORIES": os.fspath(listed)}):
                    status, lines = self.operate("status", checkout)
                self.assertEqual(status, 0, "\n".join(lines))
                widened = [line.strip() for line in lines if "candidate widened" in line]
                self.assertEqual(widened, [
                    "app-repositories/our-apps/lamp/test_alpha.py: test_alpha.T.test_one states "
                    "T.test_one(timeout) as 50, which this candidate widened from 5.",
                ] if repository_base else [])
        self.assertEqual(self.ran(), [])

    def test_revision_only_budget_reader_keeps_the_hunts_fallback(self) -> None:
        checkout = self.checkout()
        head = checkout.commit_file("test_alpha.py", ALPHA.format(timeout=50), "widen a deadline")
        selection = SimpleNamespace(head=head, base=checkout.base, changed=["test_alpha.py"])
        self.assertEqual(flake_gate.widened_budgets(checkout.root, selection), [
            "test_alpha.py: test_alpha.T.test_one states T.test_one(timeout) as 50, "
            "which this candidate widened from 5.",
        ])


class ProjectionTests(FlakeGateTestCase):
    def test_the_progress_record_names_the_revision_the_merge_manager_is_validating(self) -> None:
        checkout = self.checkout()
        head = checkout.change("test_alpha.py")
        self.operate("run", checkout)
        self.assertFalse((checkout.root / flake_gate.DIRECTORY / "progress.json").exists())
        projection = self.projection(checkout)
        self.assertEqual(projection["head"], head)
        self.assertIsNone(projection["running"])
        self.assertEqual((projection["operation"], projection["required_repetitions"]), ("run", 5))
        self.assertEqual(projection["checks"][0]["standing"]["standing"], "repeated")
        self.assertEqual(projection["checks"][0]["passed_runs"], 5)

    def test_a_projection_names_the_bases_its_rows_were_planned_against(self) -> None:
        # The Mutator compares these with where the chat stands now: a base a
        # landing moved makes it ask SDScheduler which rows still stand.
        checkout = self.checkout()
        checkout.change("test_alpha.py")
        status, lines = self.operate("status", checkout)
        self.assertEqual(status, 0, "\n".join(lines))
        projection = self.projection(checkout)
        self.assertEqual((projection["base"], projection["asset_bases"]), (checkout.base, {}))
        repo, asset_base = write_asset_repo(
            self.directory / "asset-repository",
            {"README": "apps\n"},
            user_name="Flake Gate",
        )
        listed = write_host_repositories(self.directory / "host-input.json", [("our-apps", repo.root, asset_base)])
        with mock.patch.dict(os.environ, {"SEEDDESK_APP_REPOSITORIES": os.fspath(listed)}):
            status, lines = self.operate("status", checkout)
        self.assertEqual(status, 0, "\n".join(lines))
        projection = self.projection(checkout)
        self.assertEqual((projection["base"], projection["asset_bases"]),
                         (checkout.base, {"our-apps": asset_base}))

    def test_a_projection_keeps_within_the_bound_an_installed_mutator_reads(self) -> None:
        selection = flake_gate.Selection("a" * 40, "b" * 40, test_job_model.EMPTY_DEFINITIONS)
        tests_job = test_job_model.Job(id="tests-many", kind="tests", command="", description="")
        states = []
        for index in range(flake_gate.MAX_PROJECTED + 7):
            selection.proofs.append(flake_gate.FlakeProof(tests_job, f"test_{index}.py", "0" * 40, f"{index:064x}"))
            established = index < 3
            states.append(flake_gate.Standing(
                {"standing": "repeated"} if established else {"standing": "outstanding"}, 0))
        document = flake_gate.projection(selection, states, operation="status", attempt="", running=None)
        self.assertEqual(len(document["checks"]), flake_gate.MAX_PROJECTED)
        # Settled rows are the ones a bound hides first.
        self.assertEqual((document["omitted"], document["established_omitted"]), (4, 3))


class EstimateTests(FlakeGateTestCase):

    WALL = 1_725_000_000.0

    def test_the_finish_comes_from_the_measured_runs_and_follows_a_changed_estimate_steadily(self) -> None:
        checkout = self.checkout()
        checkout.change("test_alpha.py")
        selection = self.select(checkout)
        planned = self.planned(checkout, selection)
        runs = [item for item in planned if isinstance(item, flake_gate.FlakeRun)]
        smoother = flake_gate.SmoothedFinish()
        measured = {}
        ticks = iter([1000.0, 1005.0, 1010.0, 1015.0])
        with patch_attrs(sds, read_measurements=lambda _root: dict(measured), local_worker_capacity=lambda _root: (4, 1.0)), \
                patch_attrs(time, time=lambda: self.WALL, monotonic=lambda: next(ticks)):
            self.assertIsNone(flake_gate._estimate_finish_ms(checkout.root, runs, selection.definitions, smoother))
            measured["tests-alpha"] = {"seconds": 60, "cpu_seconds": 60}
            first = flake_gate._estimate_finish_ms(checkout.root, runs, selection.definitions, smoother)
            self.assertEqual(first, (int(self.WALL) + 75) * 1000)
            measured["tests-alpha"] = {"seconds": 600, "cpu_seconds": 600}
            second = flake_gate._estimate_finish_ms(checkout.root, runs, selection.definitions, smoother)
            self.assertIsNotNone(second)
            self.assertGreater(second, first)
            del measured["tests-alpha"]
            self.assertIsNone(flake_gate._estimate_finish_ms(checkout.root, runs, selection.definitions, smoother))

    def test_the_running_records_carry_the_finish_until_the_flake_gate_ends(self) -> None:
        checkout = self.checkout()
        checkout.change("test_alpha.py")
        published: list[dict] = []
        original = flake_gate.publish

        def keep(root: Path, document: dict) -> None:
            published.append(json.loads(json.dumps(document)))
            original(root, document)

        before = time.time()
        expected_ms = round(before + 3600) * 1000
        with patch_attrs(flake_gate, publish=keep, _estimate_finish_ms=lambda *a, **kw: expected_ms):
            status, lines = self.operate("run", checkout)
        self.assertEqual(status, 0, "\n".join(lines))
        finishes = [document["running"]["finish_unix_ms"] for document in published
                    if document["running"] is not None and document["running"].get("finish_unix_ms") is not None]
        self.assertTrue(finishes, "a running Flake Gate with an estimate names its finish")
        self.assertTrue(all(finish == expected_ms for finish in finishes), finishes)
        self.assertIsNone(published[-1]["running"], "a Flake Gate that ended names no finish")
        self.assertFalse((checkout.root / flake_gate.DIRECTORY / "progress.json").exists())
        self.assertIsNone(self.projection(checkout)["running"])


class MergeManagerTests(FlakeGateTestCase):
    def declare(self, checkout: Checkout, repairs: list[dict]) -> dict[str, str]:
        return {flake_gate.REPAIRS_ENV: json.dumps({
            "schema": 1, "base": checkout.base, "head": checkout.head, "repairs": repairs})}

    def test_only_the_flagged_files_its_own_repairs_wrote_need_runs(self) -> None:
        checkout = self.checkout()
        proposal = checkout.change("test_beta.py")
        repaired = checkout.change("test_alpha.py")
        selection = self.select(checkout, extra=self.declare(checkout, [{"before": [proposal], "after": repaired}]))
        self.assertEqual([(proof.job.id, proof.path) for proof in selection.proofs],
                         [("tests-alpha", "test_alpha.py")])

    def test_a_repair_the_candidate_no_longer_holds_needs_nothing(self) -> None:
        checkout = self.checkout()
        proposal = checkout.change("test_alpha.py")
        repaired = checkout.change("test_alpha.py", "repaired\n")
        checkout.change("test_alpha.py", "changed again by a later proposal\n")
        selection = self.select(checkout, extra=self.declare(checkout, [{"before": [proposal], "after": repaired}]))
        self.assertEqual(selection.proofs, [])

    def test_a_declaration_for_another_range_is_refused(self) -> None:
        checkout = self.checkout()
        checkout.change("test_alpha.py")
        declaration = {flake_gate.REPAIRS_ENV: json.dumps({"schema": 1, "base": "0" * 40, "head": "1" * 40,
                                                           "repairs": []})}
        with self.assertRaisesRegex(flake_gate.FlakeGateError, "repair declaration"):
            self.select(checkout, extra=declaration)


class WiringTests(unittest.TestCase):
    """The refusal comes before any acceptance work, and repeats nothing."""

    def test_the_refusal_precedes_all_acceptance_work(self) -> None:
        script = (SCRIPTS / "test-all.sh").read_text(encoding="utf-8")
        refusal = script.index('"$ROOT/scripts/flake_gate.py" check')
        for later in ('"$ROOT/scripts/host_storage.py" check', '"$ROOT/scripts/gate_machinery.py" select',
                      '"$MACHINERY/scripts/test_job_gate.py" run', '"$ROOT/scripts/artifact-handoff.py" client'):
            self.assertGreater(script.index(later), refusal, later)
        self.assertIn('if [ -z "$FULL_REPOSITORY" ] && [ -z "$FLAKE_CHECK_DONE" ] && [ -z "$MERGED_FROM" ] && '
                      '[ -n "${SEEDDESK_MUTATOR_WORKTREE:-}${SEEDDESK_GATE_BASE_OID:-}" ]; then',
                      script[:refusal], "the Full Repository diagnostic owes no flake proofs")
        # A linked worktree's own gate runs what is outstanding instead, with
        # the shared stores already named, once the host's packages and
        # disks were found able to finish it, and before any job.
        ensure = script.index('"$ROOT/scripts/flake_gate.py" ensure')
        for earlier in ('SEEDDESK_PROOF_STORE="$SEEDDESK_SHARED_STATE/proofs"',
                        '"$ROOT/scripts/host_requirements.py" --root "$ROOT" gate',
                        '"$ROOT/scripts/host_storage.py" check'):
            self.assertLess(script.index(earlier), ensure, earlier)
        for later in ('"$ROOT/scripts/gate_machinery.py" select', '"$MACHINERY/scripts/test_job_gate.py" run'):
            self.assertGreater(script.index(later), ensure, later)
        # A chat's gate restarted on Mutator's mid-gate merge makes the runs
        # that merge made owed at the same point, as this attempt's.
        merged = script.index('"$ROOT/scripts/flake_gate.py" ensure --merged-from "$MERGED_FROM"')
        self.assertGreater(merged, ensure)
        for later in ('"$ROOT/scripts/gate_machinery.py" select', '"$MACHINERY/scripts/test_job_gate.py" run'):
            self.assertGreater(script.index(later), merged, later)
        self.assertIn('SEEDDESK_FLAKE_ATTEMPT="${SEEDDESK_GATE_PROGRESS_ATTEMPT:-}"', script[ensure:merged])
        restart = script.index('"$MACHINERY/scripts/test_job_gate.py" restart')
        self.assertGreater(script.index('export SEEDDESK_GATE_MERGED_FROM="$GATE_STARTED"'), restart)
        check = (SCRIPTS / "check.sh").read_text(encoding="utf-8")
        refusal = check.index('"$ROOT/scripts/flake_gate.py" check')
        self.assertGreater(refusal, check.index('exec "$SEEDDESK_MUTATOR_BUILD_CLIENT"'))
        self.assertLess(refusal, check.index('. "$ROOT/scripts/build-timing.sh"'))

    def test_check_probes_the_broker_environment_and_refuses_before_building(self) -> None:
        root = temp_dir(self)
        scripts = root / "scripts"
        scripts.mkdir()
        copy_gate_scripts(root, "check.sh", stand_ins=("flake_gate.py",))
        write_file(scripts / "flake_gate.py", textwrap.dedent("""\
            import os, sys
            assert os.environ.get('SEEDDESK_MUTATOR_BUILD_BROKER_ACTIVE') == '1', 'agent environment was probed'
            print("Flake Gate required: 1 flake proof is still outstanding.", file=sys.stderr)
            sys.exit(78 if sys.argv[-1] == "check" else 2)
        """))
        broker = write_script(root / "broker", textwrap.dedent("""\
            #!/bin/sh
            set -eu
            touch broker-contacted
            unset SEEDDESK_MUTATOR_BUILD_SOCKET SEEDDESK_MUTATOR_BUILD_CREDENTIAL SEEDDESK_MUTATOR_BUILD_CLIENT
            export SEEDDESK_MUTATOR_BUILD_BROKER_ACTIVE=1 SEEDDESK_ISOLATED_VALIDATION=1
            exec /bin/sh scripts/check.sh
        """))
        environment = clean_environ(
            drop_prefixes=("SEEDDESK_MUTATOR_",),
            extra={
                "SEEDDESK_MUTATOR_WORKTREE": str(root),
                "SEEDDESK_MUTATOR_BUILD_SOCKET": "unused",
                "SEEDDESK_MUTATOR_BUILD_CREDENTIAL": "unused",
                "SEEDDESK_MUTATOR_BUILD_CLIENT": str(broker),
            },
        )
        result = subprocess.run(["/bin/sh", str(scripts / "check.sh")], env=environment, capture_output=True,
                                text=True, check=False)
        self.assertEqual(result.returncode, 78, result.stdout + result.stderr)
        self.assertTrue((root / "broker-contacted").exists())
        self.assertIn("Flake Gate required", result.stderr)

    def test_the_old_selector_is_gone(self) -> None:
        for retired in ("qualification.py", "helper_contracts.py"):
            self.assertFalse((SCRIPTS / retired).exists(), retired)
        self.assertNotIn("qualification-info", (ROOT / "scripts/account.mk").read_text(encoding="utf-8"))


class SettledStopTests(FlakeGateTestCase):
    def test_a_stop_that_kills_nothing_lets_a_started_run_finish_and_count(self) -> None:
        # The Flake Gate stops the runs it takes for settled with kill_running=False, which in SDScheduler drops
        # only what is still queued. A run whose start had not yet reached the gate is already running: it must
        # finish and record its pass, or the gate makes that pass again and the job runs a sixth time.
        checkout = self.checkout()
        release = self.marks / "release"
        os.mkfifo(release)
        checkout.jobs.append(job("tests-held", f'cat "$MARKS/release" > /dev/null; {RAN_ONE_TEST}', "tests"))
        checkout.write_definitions()
        occurrence = "tests-held#run-4"
        events: list[dict] = []

        def release_the_run() -> None:
            with release.open("w"):  # atomic-write: exempt a FIFO the held run reads; opening it releases the run
                pass

        releaser = threading.Thread(target=release_the_run, daemon=True)

        def on_event(message: dict) -> None:
            events.append(message)
            if message.get("event") == "job_started" and message.get("job") == occurrence:
                self.scheduler.stop_jobs(reply["id"], [occurrence], stop_admission=False, kill_running=False)
                releaser.start()

        reply = self.scheduler.submit(checkout.root, job_specs=[{"job": "tests-held", "occurrence": occurrence}],
                                      dirty=True, ignore_proofs=True, record_proofs=False)
        try:
            outcome = self.scheduler.follow_wait(reply["id"], on_event=on_event)
        finally:
            if releaser.is_alive():
                # The run ended without reading the pipe: open it once so the writer returns.
                os.close(os.open(release, os.O_RDONLY | os.O_NONBLOCK))
            if releaser.ident is not None:
                releaser.join()
        finished = [message for message in events
                    if message.get("event") == "job_finished" and message.get("job") == occurrence]
        self.assertEqual([message.get("state") for message in finished], ["passed"], events)
        self.assertEqual(outcome.state, "passed", events)


class KeptArtifactsTests(unittest.TestCase):
    def test_a_failed_jobs_kept_artifacts_come_back_bounded(self) -> None:
        sent: list[dict] = []
        said: list[str] = []

        def send(payload, **_kwargs):
            sent.append(dict(payload))
            return {"done": True, "path": payload.get("dest"), "omitted_files": 1, "omitted_bytes": 7,
                    "omitted": [{"path": "guest.qcow2", "size": 7}]}

        root = temp_dir(self).resolve()
        with patch_attrs(sds, read_failed_log_text=lambda *a, **kw: (None, ""), send_request=send):
            flake_gate._emit_flake_failure_log(
                root, "vm job", "vm-job", req_id=9,
                entry={"id": "vm-job", "state": "failed", "runner": "server-1", "vm_artifacts": "/kept/a"},
                log_tail_text=None, say=said.append)
        self.assertEqual([payload["command"] for payload in sent], ["fetch-artifacts"])
        self.assertEqual(sent[0]["dest"],
                         os.fspath(root / ".artifacts/test-jobs/runs/vm-job/vm-artifacts"))
        self.assertEqual(sent[0]["max_bytes"], sds.EVIDENCE_FETCH_MAX_BYTES)
        self.assertIn("Left 1 larger file(s) of them, 7 bytes, on server-1: guest.qcow2", said)

    def test_a_refused_fetch_of_kept_artifacts_is_said(self) -> None:
        said: list[str] = []

        def refuse(_payload, **_kwargs):
            raise sds.SchedulerError("refused for the test")

        root = temp_dir(self).resolve()
        with patch_attrs(sds, read_failed_log_text=lambda *a, **kw: (None, ""), send_request=refuse):
            flake_gate._emit_flake_failure_log(
                root, "vm job", "vm-job", req_id=9,
                entry={"id": "vm-job", "state": "failed", "runner": "server-1", "vm_artifacts": "/kept/a"},
                log_tail_text=None, say=said.append)
        self.assertIn("Could not fetch the kept VM artifacts of vm job: refused for the test", said)


class FlakeGateRegressionTests(FlakeGateTestCase):
    def test_missed_job_started_wall_time_kill_running_and_probe_fail_closed(self) -> None:
        checkout = self.checkout()
        checkout.change("test_alpha.py")
        key = self.flake_key(checkout, "tests-alpha", "test_alpha.py")

        # 1. An earlier failure of the key, and missed job_started events, still let the runs prove it.
        self.store().fail_flake(key)

        def check_no_loop(_req_id):
            if len(self.scheduler.submissions) > 2:
                raise AssertionError("infinite flake_gate re-submission loop")

        with self.patch_follow_events(
            lambda msg: None if msg.get("event") == "job_started" else msg,
            before_follow=check_no_loop,
        ):
            status, lines = self.operate("run", checkout)
        self.assertEqual(status, 0, "\n".join(lines))
        self.assertTrue(self.store().proven(key))

        # 3. Dropping newly settled waiting occurrences passes kill_running=False.
        checkout3 = Checkout(self.directory / "sub_fg3")
        checkout3.change("test_alpha.py", "sign-off\n")
        key3 = self.flake_key(checkout3, "tests-alpha", "test_alpha.py")
        stop_calls: list[dict] = []
        orig_stop = self.scheduler.stop_jobs

        def spy_stop(req_id, job_ids=(), *, stop_admission=True, kill_running=True, **kwargs):
            stop_calls.append({"job_ids": list(job_ids), "stop_admission": stop_admission, "kill_running": kill_running})
            return orig_stop(req_id, job_ids, stop_admission=stop_admission, kill_running=kill_running, **kwargs)

        def sign_off_after_run1(msg):
            if msg.get("event") == "job_finished" and msg.get("job") == "tests-alpha#run-1":
                self.store().sign_off_flake(key3, job="tests-alpha", path="test_alpha.py",
                                            blob=checkout3.blob("test_alpha.py"), commit=checkout3.base)
            return msg

        with self.patch_follow_events(sign_off_after_run1), \
                mock.patch.object(sds, "stop_jobs", side_effect=spy_stop):
            status, lines = self.operate("run", checkout3)
        self.assertEqual(status, 0, "\n".join(lines))
        self.assertTrue(stop_calls, "expected stop_jobs for settled waiting runs")
        self.assertTrue(all(call["kill_running"] is False for call in stop_calls), stop_calls)
