"""Record of Test Jobs failed by an authoritative gate environment; it only reorders pending jobs
(never adds, removes, or skips) and nothing inside a job or VM layer reads it.
"""

from __future__ import annotations

import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest import mock


ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, os.fspath(ROOT / "scripts"))
import app_location  # noqa: E402
import gate_history  # noqa: E402
import rust_test_runtime  # noqa: E402
import atomic_file

ENVIRONMENT = "chat-00000000000000000000000000000002"
OTHER = "merge-0a1b2c3d"


class RecordTests(unittest.TestCase):
    def setUp(self) -> None:
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.path = Path(temporary.name) / gate_history.RECORD_FILE_NAME

    def test_only_the_newest_gate_of_the_environment_counts(self) -> None:
        self.assertTrue(gate_history.append_failed_jobs(self.path, ENVIRONMENT, ["tests-a", "tests-b"]))
        self.assertEqual(gate_history.read_failed_jobs(self.path, ENVIRONMENT), ("tests-a", "tests-b"))
        self.assertTrue(gate_history.append_failed_jobs(self.path, ENVIRONMENT, ["vm-c"]))
        self.assertEqual(gate_history.read_failed_jobs(self.path, ENVIRONMENT), ("vm-c",))
        # A gate that passed leaves an empty entry, so nothing goes first any more.
        self.assertTrue(gate_history.append_failed_jobs(self.path, ENVIRONMENT, []))
        self.assertEqual(gate_history.read_failed_jobs(self.path, ENVIRONMENT), ())

    def test_one_environment_never_reads_another_environment_s_failures(self) -> None:
        gate_history.append_failed_jobs(self.path, ENVIRONMENT, ["tests-mine"])
        gate_history.append_failed_jobs(self.path, OTHER, ["tests-theirs"])
        self.assertEqual(gate_history.read_failed_jobs(self.path, ENVIRONMENT), ("tests-mine",))
        self.assertEqual(gate_history.read_failed_jobs(self.path, OTHER), ("tests-theirs",))

    def test_an_unreadable_record_or_an_older_entry_is_no_record(self) -> None:
        self.assertEqual(gate_history.read_failed_jobs(self.path, ENVIRONMENT), ())
        atomic_file.write_text(self.path,
            "not json\n"
            + json.dumps({"schema": 1, "environment": ENVIRONMENT, "identity": "vm:full/old"}) + "\n"
            + json.dumps({"schema": gate_history.JOB_RECORD_SCHEMA, "environment": ENVIRONMENT,
                          "failed_jobs": "not a list"}) + "\n"
        )
        self.assertEqual(gate_history.read_failed_jobs(self.path, ENVIRONMENT), ())
        gate_history.append_failed_jobs(self.path, ENVIRONMENT, ["tests-kept"])
        # An entry an earlier gate wrote, one failed check at a time, sits
        # after the job entry and is passed over rather than guessed at.
        with self.path.open("a") as record:
            record.write(json.dumps({"schema": 1, "environment": ENVIRONMENT,
                                     "identity": "vm:full/newer"}) + "\n")
        self.assertEqual(gate_history.read_failed_jobs(self.path, ENVIRONMENT), ("tests-kept",))

    def test_only_the_record_s_tail_is_read_and_a_cut_line_is_dropped(self) -> None:
        gate_history.append_failed_jobs(self.path, ENVIRONMENT, ["tests-old"])
        filler = json.dumps({"schema": gate_history.JOB_RECORD_SCHEMA, "environment": OTHER,
                             "failed_jobs": []}) + "\n"
        with self.path.open("a") as record:
            record.write(filler * (gate_history.MAX_READ_BYTES // len(filler) + 2))
        self.assertEqual(gate_history.read_failed_jobs(self.path, ENVIRONMENT), (),
                         "an entry beyond the tail window is not read")
        gate_history.append_failed_jobs(self.path, ENVIRONMENT, ["tests-recent"])
        self.assertEqual(gate_history.read_failed_jobs(self.path, ENVIRONMENT), ("tests-recent",))

    def test_a_name_the_record_cannot_carry_is_dropped_rather_than_written(self) -> None:
        self.assertTrue(gate_history.append_failed_jobs(
            self.path, ENVIRONMENT, ["tests-good", "has a space", "", "Upper", "x" * 97, "tests-good"]))
        self.assertEqual(gate_history.read_failed_jobs(self.path, ENVIRONMENT), ("tests-good",))
        self.assertFalse(gate_history.append_failed_jobs(self.path, "NOT VALID", ["tests-a"]))
        # A list too long for one entry keeps the jobs that fit, first first.
        many = [f"tests-{index:04}" for index in range(200)]
        self.assertTrue(gate_history.append_failed_jobs(self.path, ENVIRONMENT, many))
        kept = gate_history.read_failed_jobs(self.path, ENVIRONMENT)
        self.assertTrue(kept)
        self.assertEqual(kept, tuple(many[:len(kept)]))
        self.assertLessEqual(len(self.path.read_text().splitlines()[-1]) + 1, gate_history.MAX_RECORD_BYTES)

    def test_a_gate_with_no_valid_environment_has_none(self) -> None:
        self.assertIsNone(gate_history.environment_key({}))
        self.assertIsNone(gate_history.environment_key({gate_history.ENVIRONMENT_ENV: "Not Valid"}))
        self.assertEqual(gate_history.environment_key({gate_history.ENVIRONMENT_ENV: ENVIRONMENT}), ENVIRONMENT)

    def test_a_relative_declared_record_is_refused(self) -> None:
        self.assertIsNone(
            gate_history.history_path(environment={gate_history.FILE_ENV: "relative/path"})
        )
        self.assertEqual(
            gate_history.history_path(environment={gate_history.FILE_ENV: "/tmp/record.jsonl"}),
            Path("/tmp/record.jsonl"),
        )


class TierTests(unittest.TestCase):
    def test_a_rust_test_is_named_by_its_package_and_its_tier(self) -> None:
        self.assertEqual(
            rust_test_runtime.identity_prefix(
                {"CARGO_PKG_NAME": "seeddesk", "CARGO_MANIFEST_DIR": os.fspath(ROOT)}
            ),
            "root:seeddesk::",
        )
        self.assertEqual(
            rust_test_runtime.identity_prefix(
                {"CARGO_PKG_NAME": "seeddesk-calculator",
                 "CARGO_MANIFEST_DIR": os.fspath(ROOT / "apps/calculator")}
            ),
            "app:seeddesk-calculator::",
        )
        self.assertEqual(
            rust_test_runtime.identity_prefix(
                {"CARGO_PKG_NAME": "seeddesk-apps-commons",
                 "CARGO_MANIFEST_DIR": os.fspath(ROOT / "crates/apps/commons")}
            ),
            "app:seeddesk-apps-commons::",
        )
        self.assertIsNone(rust_test_runtime.identity_prefix({}))
        self.assertIsNone(
            rust_test_runtime.identity_prefix({"CARGO_PKG_NAME": "outside",
                                               "CARGO_MANIFEST_DIR": "/tmp"})
        )

    def test_an_asset_repositorys_app_is_named_through_its_link_as_an_app(self) -> None:
        # The job model names a repository's app through the link below
        # app-repositories/ that leads out of the checkout; resolving it lost
        # the app, and its job counted no test it ran.
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        top = Path(temporary.name).resolve()
        checkout, repository = top / "checkout", top / "repository"
        (repository / "notes").mkdir(parents=True)
        (checkout / app_location.REPOSITORIES_DIRECTORY).mkdir(parents=True)
        (checkout / app_location.REPOSITORIES_DIRECTORY / "sample").symlink_to(repository)
        (checkout / "elsewhere").symlink_to(repository)

        def prefix(manifest: Path) -> str | None:
            return rust_test_runtime.identity_prefix(
                {"CARGO_PKG_NAME": "notes", "CARGO_MANIFEST_DIR": os.fspath(manifest)}
            )

        with mock.patch.object(rust_test_runtime, "ROOT", checkout):
            self.assertEqual(
                prefix(checkout / app_location.REPOSITORIES_DIRECTORY / "sample/notes"), "app:notes::"
            )
            self.assertIsNone(prefix(repository / "notes"), "the repository itself is outside")
            self.assertIsNone(prefix(checkout / "elsewhere/notes"), "only the repositories' links count")


ISOLATION_FIXTURE = """
import os
import unittest

import gate_history


class Case(unittest.TestCase):
    def test_joins_no_enclosing_gate_environment(self):
        for name in (gate_history.ENVIRONMENT_ENV, gate_history.FILE_ENV):
            self.assertNotIn(name, os.environ)
"""


class IsolationTests(unittest.TestCase):
    """Only the job gate writes the record; nothing a job runs can reach it."""

    def environment(self, record: Path) -> dict[str, str]:
        environment = dict(os.environ)
        environment.pop("SEEDDESK_GATE_PROGRESS_DIRECTORY", None)
        environment.update({
            gate_history.ENVIRONMENT_ENV: ENVIRONMENT,
            gate_history.FILE_ENV: os.fspath(record),
            "PYTHONPATH": os.fspath(ROOT / "scripts"),
        })
        return environment

    def test_a_harness_check_never_sees_the_gate_environment_it_runs_in(self) -> None:
        for entry in (["--pattern", "test_*.py"], []):
            with self.subTest(arguments=entry), tempfile.TemporaryDirectory() as temporary:
                directory = Path(temporary)
                atomic_file.write_text(directory / "test_isolation.py", ISOLATION_FIXTURE, encoding="utf-8")
                record = directory / gate_history.RECORD_FILE_NAME
                run = subprocess.run(
                    [sys.executable, "-B", os.fspath(ROOT / "scripts/checkpoint_unittest.py"),
                     *entry, "--start-directory", os.fspath(directory)],
                    capture_output=True, text=True, env=self.environment(record), cwd=os.fspath(ROOT),
                    timeout=120,
                )
                self.assertEqual(run.returncode, 0, run.stderr)
                self.assertFalse(record.exists())

    def test_a_rust_test_executable_never_sees_the_gate_environment(self) -> None:
        with tempfile.TemporaryDirectory() as temporary:
            directory = Path(temporary)
            executable = directory / "libtest-fixture"
            atomic_file.write_text(executable, f'''#!/usr/bin/env python3
import json, os
names = {[gate_history.ENVIRONMENT_ENV, gate_history.FILE_ENV]!r}
leaked = [name for name in names if name in os.environ]
print(json.dumps(dict(type="test", name="isolation", event="started")))
print(json.dumps(dict(type="test", name="isolation", event="failed" if leaked else "ok")))
raise SystemExit(101 if leaked else 0)
''')
            executable.chmod(0o755)
            record = directory / gate_history.RECORD_FILE_NAME
            environment = self.environment(record)
            for name in rust_test_runtime.OBSERVER_ENVIRONMENT:
                if name not in (gate_history.ENVIRONMENT_ENV, gate_history.FILE_ENV):
                    environment.pop(name, None)
            result = subprocess.run(
                [sys.executable, "-B", str(ROOT / "scripts/rust_test_runtime.py"), str(executable)],
                env=environment, capture_output=True, text=True, timeout=30,
            )
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertFalse(record.exists())


class ScenarioOrderTests(unittest.TestCase):
    """A VM case plan keeps its declared order, whatever failed before."""

    @classmethod
    def setUpClass(cls) -> None:
        import vm_test

        cls.graphs = vm_test.VM_MODE_CASES

    def test_a_mode_s_declared_case_order_is_the_only_order(self) -> None:
        from vm_acceptance.scenario_graph import VmCaseKind

        for mode, graph in self.graphs.items():
            with self.subTest(mode=mode):
                declared = tuple(case for case in graph.cases if case.kind == VmCaseKind.ACCEPTANCE)
                self.assertEqual(graph.plan().cases, declared)
                for case in declared:
                    selected = graph.plan(case.case_id).cases
                    self.assertEqual(selected,
                                     tuple(item for item in graph.cases if item in selected))
                with self.assertRaises(TypeError):
                    graph.plan(priority=(f"vm:{mode}/{declared[-1].case_id}",))

    def test_an_execution_plan_cannot_reorder_cases(self) -> None:
        from dataclasses import replace
        from vm_acceptance.scenario_graph import VmCase, VmScenarioGraph

        ran = []
        graph = VmScenarioGraph("fixture", (
            VmCase("first", lambda guest: ran.append("first")),
            VmCase("second", lambda guest: ran.append("second")),
        ))
        plan = graph.plan()
        with self.assertRaisesRegex(ValueError, "declared case order"):
            graph.execute(object(), replace(plan, cases=tuple(reversed(plan.cases))))
        self.assertEqual(ran, [])

    def test_a_vm_layer_plans_its_declared_cases(self) -> None:
        from types import SimpleNamespace
        from vm_acceptance import runner
        from vm_acceptance.scenario_graph import VmCaseKind

        class PreflightReached(Exception):
            pass

        for mode, graph in self.graphs.items():
            selections = (None, *((case.case_id,) for case in graph.cases
                                  if case.kind == VmCaseKind.ACCEPTANCE))
            for selection in selections:
                with self.subTest(mode=mode, selection=selection):
                    observed = mock.Mock(wraps=graph)
                    args = SimpleNamespace(mode=mode, case=selection)
                    # The full desktop mode mixes the sole-display PAM fixture
                    # with two-display appearance checks. Every declared case
                    # still plans independently; the incompatible union must stop preboot.
                    incompatible = mode == "desktop" and selection is None
                    expected = (self.assertRaisesRegex(ValueError, "incompatible graphics output requirements")
                                if incompatible else self.assertRaises(PreflightReached))
                    with mock.patch.object(runner, "validate_vm_arguments"), \
                            mock.patch.object(runner, "requested_repetitions", return_value=None), \
                            mock.patch.object(runner, "preflight", side_effect=PreflightReached) as preflight, \
                            expected:
                        runner._run_vm_layer(args, None, {mode: observed})
                    observed.plan.assert_called_once_with(selection)
                    if incompatible:
                        preflight.assert_not_called()
                    else:
                        preflight.assert_called_once_with()
