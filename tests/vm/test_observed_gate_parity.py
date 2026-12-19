"""
Verifies the gate-progress observer only adds its trace without altering ordinary test runners.
Compares runs with and without observation over identical state: checks run, fixtures, unstopped
modules, and exit status.
"""
from __future__ import annotations

from contextlib import ExitStack
import json
import io
import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
sys.path.insert(0, str(ROOT / "tests/vm"))
from process_scope import descendant_scope, subreaper  # noqa: E402
from unittest import mock
import test_capabilities
from repo_test_support import (  # noqa: E402
    ManagedPipe, clean_environ, read_json, temp_dir, write_file, write_files, write_script,
)
from vm_acceptance.scenario_graph import VmCase, VmScenarioGraph
from pool_host_stand_in import fixture_run  # noqa: E402

SCRIPTS = ROOT / "scripts"
ABSENT_AUDIO_CAPABILITY = {"private-test-audio-server": {"available": False, "reason": "fixture lacks server"}}
CAPABILITY_REPORT_KEY = "ab" * 32


class JobReportTests(unittest.TestCase):
    def test_nested_cargo_wrappers_keep_the_report_path_at_the_compiler_boundary(self):
        from test_dependency_security import write_attempt_project, real_cargo_bound
        root = temp_dir(self) / 'project'
        root.mkdir()
        write_attempt_project(root, ('example',))
        app = root / 'apps/example'
        write_file(app / 'Makefile', 'SHELL := /bin/sh\nprobe:\n\t$(CARGO) build --release --locked\n')
        subprocess.run(['git', '-C', str(root), '-c', 'user.name=Fixture', '-c', 'user.email=fixture@example.invalid',
                        'commit', '--allow-empty', '-qm', 'fixture'], check=True)
        # Stop at the compiler-cache boundary so no compiler runs in this unit fixture.
        write_file(root / 'scripts/compiler_cache.py',
            'import json,os,sys\n'
            'print("REPORT_BOUNDARY " + json.dumps(dict(report=os.environ.get("SEEDDESK_JOB_OUTPUT_DIRECTORY"),\n'
            '    host_target=os.environ.get("SEEDDESK_HOST_TARGET_DIRECTORY"),\n'
            '    host_app_targets=os.environ.get("SEEDDESK_HOST_APP_TARGETS_DIRECTORY"))))\n'
            'sys.exit(17)\n')
        report = root / 'reports'
        report.mkdir()
        for nested in (False, True):
            statuses = []
            for retained in (False, True):
                # A pool job is told where its target lies on its machine; elsewhere nothing names it.
                host_target = '/srv/workspaces/sds-execution-x1/data/target' if retained else ''
                host_app_targets = '/srv/workspaces/sds-execution-x1/data/runs/r1/app-targets' if retained else ''
                environment = dict(os.environ, SEEDDESK_JOB_OUTPUT_DIRECTORY=str(report) if retained else '',
                    SEEDDESK_GATE_PROGRESS_DIRECTORY='', SEEDDESK_RESOURCE_CLASS='background',
                    SEEDDESK_HOST_TARGET_DIRECTORY=host_target,
                    SEEDDESK_HOST_APP_TARGETS_DIRECTORY=host_app_targets)
                arguments = ['--app-directory', str(app), '--target-dir', str(root / 'target/app'), 'probe'] if nested else ['build']
                result = fixture_run([str(root / 'scripts/cargo.sh'), *arguments], cwd=root, env=environment,
                                     capture_output=True, text=True, timeout=real_cargo_bound())
                records = [json.loads(line.removeprefix('REPORT_BOUNDARY ')) for line in result.stdout.splitlines()
                           if line.startswith('REPORT_BOUNDARY ')]
                self.assertEqual(len(records), 1, result.stdout + result.stderr)
                self.assertEqual(records[0]['report'], str(report) if retained else None,
                                 'Cargo sanitization dropped the compiler job report path')
                self.assertEqual(records[0]['host_target'], host_target or None,
                                 "Cargo sanitization dropped the job's host target folder, which the compiler "
                                 "store's references are recorded by")
                self.assertEqual(records[0]['host_app_targets'], host_app_targets or None,
                                 "Cargo sanitization dropped the run's host app targets folder")
                statuses.append(result.returncode)
            self.assertEqual(statuses, [2, 2] if nested else [17, 17])

    def test_job_report_preserves_child_status_descriptors_and_multiple_invocations(self):
        import compiler_cache_metrics as metrics
        root = temp_dir(self)
        reports = root / 'reports'
        reports.mkdir()
        environment = clean_environ(
            drop_names=('RUSTC_WRAPPER', 'SEEDDESK_APP_DEPENDENCY_CACHE', 'CARGO_TARGET_DIR'),
            extra={
                'SEEDDESK_COMPILER_CACHE': str(root / 'cache'),
                'SEEDDESK_JOB_OUTPUT_DIRECTORY': str(reports),
                'PYTHONPATH': str(ROOT / 'scripts'),
            },
        )
        for kind, status in (('compiled', 0), ('cargo_fresh', 0), ('compiled', 17)):
            with tempfile.TemporaryFile() as inherited:
                inherited.write(b'kept')
                inherited.seek(0)
                child = ("import os,sys; import compiler_cache_metrics as m; "
                         "assert os.read(int(sys.argv[1]),4)==b'kept'; m.emit(sys.argv[2]); sys.exit(int(sys.argv[3]))")
                command = [sys.executable, '-B', str(ROOT / 'scripts/compiler_cache.py'), '--root', str(root),
                           '--', sys.executable, '-c', child, str(inherited.fileno()), kind, str(status)]
                result = subprocess.run(command, env=environment, pass_fds=(inherited.fileno(),),
                                        capture_output=True, text=True, timeout=60)
                self.assertEqual(result.returncode, status, result.stderr)
            report = metrics.read_job_reports(reports)
            self.assertIsNotNone(report, 'compiler evidence was not retained in the job-owned report')
            self.assertEqual(metrics.observed_cache_state(report), None if status else 'cold' if kind == 'compiled' else 'warm')
        self.assertEqual(len(list(reports.glob('compiler-cache-*.json'))), 3)


class RetainedOutputObserverParity(unittest.TestCase):
    def test_output_observation_preserves_arguments_inherited_descriptors_and_relative_outputs(self):
        import performance
        program = """import os,sys
from pathlib import Path
source, hidden = map(int,sys.argv[1:])
os.lseek(source,0,0)
assert os.read(source,8) == b'payload'
try:
    os.fstat(hidden)
except OSError:
    pass
else:
    raise AssertionError('unrelated descriptor leaked')
Path('outputs').mkdir(exist_ok=True)
staged = Path('outputs/result.new')
staged.write_bytes(b'x'*8192)
staged.replace('outputs/result')
"""
        with tempfile.TemporaryDirectory() as directory, tempfile.TemporaryFile() as inherited, tempfile.TemporaryFile() as hidden:
            inherited.write(b'payload')
            inherited.flush()
            os.set_inheritable(inherited.fileno(),True)
            for observed in (False,True):
                destination = Path(directory)/f'report-{observed}.json'
                argv = ['command','--name','observer-parity','--component','gate','--warmup','0','--repeats','1',
                        '--cwd',directory,'--output',str(destination)]
                if observed:
                    argv += ['--output-tree','outputs']
                argv += ['--',sys.executable,'-c',program,str(inherited.fileno()),str(hidden.fileno())]
                with mock.patch.object(performance,'print_contention'), mock.patch('sys.stdout',io.StringIO()):
                    performance.command(performance.parser().parse_args(argv))
                result = read_json(destination)['results'][0]
                self.assertEqual(result['returncode'],0,result)
                if observed:
                    sample = result['retained_outputs'][0]
                    self.assertGreaterEqual(sample['after']['allocated_bytes'],8192)
                    self.assertEqual(sample['net_allocated_growth_bytes'],0)
CHECKPOINT_RUNNER = SCRIPTS / "checkpoint_unittest.py"
RUST_RUNTIME = SCRIPTS / "rust_test_runtime.py"

_TICK_HELPER = """
from pathlib import Path
import unittest


def tick(name):
    path = Path(__file__).with_name(name)
    staged = path.with_name(name + ".partial")
    staged.write_text(path.read_text() + "x" if path.exists() else "x")
    staged.replace(path)
"""

PYTHON_SUITE = {
    "test_alpha.py": _TICK_HELPER + """

def setUpModule():
    tick("alpha-setup")


class Case(unittest.TestCase):
    def test_passes(self):
        tick("alpha-test")
""",
    "test_zulu.py": _TICK_HELPER + """

class Case(unittest.TestCase):
    def test_first(self):
        tick("zulu-first")

    def test_second(self):
        tick("zulu-second")
""",
}

NAME_PATTERN_SUITE = """
from pathlib import Path
import json
import unittest


def record(case):
    path = Path(__file__).with_name("executions.json")
    identities = json.loads(path.read_text()) if path.exists() else []
    staged = path.with_suffix(".partial")
    staged.write_text(json.dumps(identities + [case.id()]))
    staged.replace(path)


class Alpha(unittest.TestCase):
    def test_Component_case(self):
        record(self)

    def test_component_first(self):
        record(self)

    def test_other(self):
        record(self)


class Beta(unittest.TestCase):
    def test_component_second(self):
        record(self)

    def test_solo(self):
        record(self)
"""

LIBTEST_FIXTURE = """#!/usr/bin/python3
# RUST_TEST_THREADS: this fixture also exercises the Cargo/libtest executor.
import json, sys, os
assert "SEEDDESK_CAPABILITY_REPORT_KEY" not in os.environ
from pathlib import Path
names = ("fixture::one", "fixture::two")
if "--list" in sys.argv:
    for name in names: print(name + ": test")
    raise SystemExit(0)
if "--exact" in sys.argv:
    selected = [name for name in names if name in sys.argv]
    names = tuple(selected) if selected else names
if os.environ.get("CAPABILITY_FIXTURE_FD"):
    assert os.read(int(os.environ["CAPABILITY_FIXTURE_FD"]), 32) == b"inherited fixture"
path = Path(os.environ["CAPABILITY_FIXTURE_TICKS"]) if os.environ.get("CAPABILITY_FIXTURE_TICKS") else Path(__file__).with_name("executions")
staged = path.with_name("executions.partial")
staged.write_text(path.read_text() + "x" if path.exists() else "x")
staged.replace(path)
for name in names:
    print(json.dumps(dict(type="test", event="started", name=name)), flush=True)
    print(json.dumps(dict(type="test", event="ok", name=name, exec_time=0.001)), flush=True)
print(json.dumps(dict(type="suite", event="ok", passed=len(names), failed=0, ignored=0, exec_time=0.002)), flush=True)
"""


def records(path: Path) -> list[dict]:
    if not path.is_file():
        return []
    return [json.loads(line) for line in path.read_text(encoding="utf-8").splitlines() if line]


def ticks(directory: Path, name: str) -> str:
    path = directory / name
    return path.read_text() if path.exists() else ""


class ObservedGateParityTests(unittest.TestCase):
    def setUp(self) -> None:
        lifetime = ExitStack()
        self.addCleanup(lifetime.close)
        lifetime.enter_context(subreaper())
        lifetime.enter_context(descendant_scope())
        self.root = temp_dir(self)

    def trace(self, name: str) -> tuple[Path, dict[str, str]]:
        directory = self.root / name
        directory.mkdir()
        (directory / "events.jsonl").touch()
        return directory, {"SEEDDESK_GATE_PROGRESS_DIRECTORY": str(directory),
                           "SEEDDESK_GATE_PROGRESS_PARENT": "fixture"}

    def clean_environment(self, **extra: str) -> dict[str, str]:
        """
        Returns a clean runner environment with all enclosing SEEDDESK_* gate state stripped.
        Job admission and dependency-attempt descriptors do not reach children started with default
        closed descriptors.
        """
        return clean_environ(drop_prefixes=("SEEDDESK_",), extra=extra)

    def finish_events(self, trace: Path) -> list[dict]:
        return [event for event in records(trace / "events.jsonl") if event.get("event") == "finish"]

    def capability_bootstrap(self, runner_module: str, declared, entry: str) -> str:
        policy = json.dumps({"schema": 1, "capabilities": declared.vocabulary, "skips": list(declared.skips)})
        return (
            f"import sys; sys.path.insert(0, {str(SCRIPTS)!r}); "
            f"import {runner_module} as runner, test_capabilities as caps; "
            f"caps.load=lambda *a: caps.parse({policy!r}); "
            f"caps.host_capabilities=lambda *a, **kw: {ABSENT_AUDIO_CAPABILITY!r}; "
            f"{entry}"
        )

    def python_suite(self, name: str, **overrides: str) -> Path:
        suite = self.root / name
        write_files(suite, {**PYTHON_SUITE, **overrides})
        return suite

    def python_lane(self, suite: Path, *arguments: str, **extra: str) -> subprocess.CompletedProcess:
        command = [sys.executable, "-B", str(CHECKPOINT_RUNNER), "--start-directory", str(suite), *arguments]
        return subprocess.run(command, env=self.clean_environment(**extra), cwd=self.root, text=True,
                              capture_output=True, timeout=120)

    def name_pattern_suite(self, name: str) -> Path:
        suite = self.root / name
        write_file(suite / "test_selection.py", NAME_PATTERN_SUITE)
        return suite

    def executed_names(self, suite: Path) -> list[str]:
        path = suite / "executions.json"
        return read_json(path) if path.exists() else []

    def assert_name_pattern_parity(self, patterns: tuple[str, ...], expected: list[str], *, broken=False):
        for mode in ("unittest", "runner", "observed"):
            with self.subTest(mode=mode):
                suite = self.name_pattern_suite(f"names-{mode}")
                if broken:
                    write_file(suite / "test_broken.py", "raise RuntimeError('name-pattern import failure')\n")
                if mode == "unittest":
                    arguments = [item for pattern in patterns for item in ("-k", pattern)]
                    completed = subprocess.run(
                        [sys.executable, "-B", "-m", "unittest", "discover", "-s", str(suite), *arguments],
                        env=self.clean_environment(), cwd=self.root, text=True, capture_output=True, timeout=120)
                else:
                    arguments = [item for pattern in patterns for item in ("--name-pattern", pattern)]
                    trace, extra = self.trace("names-trace") if mode == "observed" else (None, {})
                    completed = self.python_lane(suite, *arguments, **extra)
                    if trace:
                        self.assertEqual(len(self.finish_events(trace)), len(expected) + int(broken))
                expected_status = int(broken or (not expected and mode != "unittest"))
                if not expected and not broken and mode == "unittest":
                    # Use this interpreter's own empty-run CLI contract while
                    # preserving the exact empty set of selected identities.
                    expected_status = getattr(sys.modules[unittest.TestProgram.__module__], "_NO_TESTS_EXITCODE", 0)
                    self.assertRegex(completed.stderr, r"Ran 0 tests? in ")
                self.assertEqual(completed.returncode, expected_status, completed.stdout + completed.stderr)
                self.assertEqual(self.executed_names(suite), expected, completed.stdout + completed.stderr)
                if broken:
                    self.assertIn("name-pattern import failure", completed.stderr)
                elif not expected and mode != "unittest":
                    self.assertIn("executed no test", completed.stderr)

    def test_python_name_patterns_default_preserves_every_method(self):
        self.assert_name_pattern_parity((), [
            "test_selection.Alpha.test_Component_case", "test_selection.Alpha.test_component_first",
            "test_selection.Alpha.test_other", "test_selection.Beta.test_component_second",
            "test_selection.Beta.test_solo"])

    def test_python_name_patterns_match_substrings_across_classes(self):
        self.assert_name_pattern_parity(("test_component_",), [
            "test_selection.Alpha.test_component_first", "test_selection.Beta.test_component_second"])

    def test_python_name_patterns_preserve_globs_and_repeatable_or_matching(self):
        self.assert_name_pattern_parity(("*.Alpha.test_component_?irst", "*.Beta.test_solo"), [
            "test_selection.Alpha.test_component_first", "test_selection.Beta.test_solo"])

    def test_python_name_patterns_match_a_full_method_name(self):
        self.assert_name_pattern_parity(("test_selection.Beta.test_component_second",), [
            "test_selection.Beta.test_component_second"])

    def test_python_name_patterns_are_case_sensitive_and_an_empty_selection_fails(self):
        self.assert_name_pattern_parity(("test_COMPONENT_",), [])

    def test_python_name_patterns_preserve_unmatched_import_failures(self):
        self.assert_name_pattern_parity(("no_matching_method",), [], broken=True)

    def test_python_name_patterns_intersect_only_and_preserve_focus_fallback(self):
        selections = (
            ({"SEEDDESK_TEST_JOB_ONLY": "test_selection.Alpha"},
             ["test_selection.Alpha.test_component_first"], 0),
            ({"SEEDDESK_TEST_JOB_FOCUS": "test_selection.Beta"},
             ["test_selection.Beta.test_component_second"], 0),
            ({"SEEDDESK_TEST_JOB_FOCUS": "missing"},
             ["test_selection.Alpha.test_component_first", "test_selection.Beta.test_component_second"], 0),
            ({"SEEDDESK_TEST_JOB_ONLY": "test_selection.Alpha.test_other"}, [], 1),
        )
        for index, (selection, expected, status) in enumerate(selections):
            suite = self.name_pattern_suite(f"narrowed-{index}")
            completed = self.python_lane(suite, "--name-pattern", "test_component_", **selection)
            self.assertEqual(completed.returncode, status, completed.stdout + completed.stderr)
            self.assertEqual(self.executed_names(suite), expected)
            if status:
                self.assertIn("matched no test", completed.stderr)

    def share_suite(self, name: str, *, broken: bool = False) -> Path:
        suite = self.name_pattern_suite(name)
        write_file(suite / "test_other.py", NAME_PATTERN_SUITE.split("class Alpha")[0]
                   + "class Gamma(unittest.TestCase):\n    def test_third(self):\n        record(self)\n")
        if broken:
            write_file(suite / "test_broken.py", "raise RuntimeError('share import failure')\n")
        return suite

    def share_lane(self, name: str, *arguments: str, broken: bool = False,
                   patterns: tuple[str, ...] = ("test_selection.py", "test_other.py"),
                   ) -> tuple[subprocess.CompletedProcess, list[str]]:
        suite = self.share_suite(name, broken=broken)
        patterns = (*patterns, *(("test_broken.py",) if broken else ()))
        completed = self.python_lane(suite, *(word for pattern in patterns for word in ("--pattern", pattern)),
                                     *arguments)
        return completed, self.executed_names(suite)

    def test_python_shares_of_a_module_together_run_every_test_once(self):
        _, whole = self.share_lane("whole", patterns=("test_selection.py",))
        for count, expected in ((2, [["test_selection.Alpha.test_Component_case",
                                      "test_selection.Alpha.test_component_first",
                                      "test_selection.Beta.test_component_second", "test_selection.Beta.test_solo"],
                                     ["test_selection.Alpha.test_other"]]),
                                (3, [["test_selection.Beta.test_component_second"],
                                     ["test_selection.Alpha.test_Component_case",
                                      "test_selection.Alpha.test_component_first"],
                                     ["test_selection.Alpha.test_other", "test_selection.Beta.test_solo"]])):
            shares = []
            for index in range(1, count + 1):
                with self.subTest(share=f"{index}/{count}"):
                    completed, executed = self.share_lane(f"share-{index}-{count}", "--share",
                                                          f"test_selection:{index}/{count}",
                                                          patterns=("test_selection.py",))
                    self.assertEqual(completed.returncode, 0, completed.stdout + completed.stderr)
                    self.assertEqual(executed, expected[index - 1])
                    shares += executed
            self.assertEqual(sorted(shares), sorted(whole))

    def test_python_share_of_one_module_runs_the_other_modules_whole(self):
        completed, executed = self.share_lane("other-whole", "--share", "test_selection:2/2")
        self.assertEqual(completed.returncode, 0, completed.stdout + completed.stderr)
        self.assertEqual(executed, ["test_selection.Alpha.test_other", "test_other.Gamma.test_third"])

    def test_python_share_keeps_a_module_that_failed_to_load(self):
        completed, executed = self.share_lane("broken", "--share", "test_selection:2/2", broken=True)
        self.assertEqual(completed.returncode, 1, completed.stdout + completed.stderr)
        self.assertIn("share import failure", completed.stderr)
        self.assertEqual(executed, ["test_selection.Alpha.test_other", "test_other.Gamma.test_third"])

    def test_python_shared_module_that_fails_to_import_fails_every_share_and_the_rest_still_runs(self):
        for share in ("1/2", "2/2"):
            with self.subTest(share=share):
                suite = self.share_suite(f"unimportable-{share.replace('/', '-')}")
                write_file(suite / "test_selection.py", "raise RuntimeError('shared module import failure')\n")
                completed = self.python_lane(suite, "--pattern", "test_selection.py", "--pattern", "test_other.py",
                                             "--share", f"test_selection:{share}")
                self.assertEqual(completed.returncode, 1, completed.stdout + completed.stderr)
                self.assertIn("shared module import failure", completed.stderr)
                self.assertIn("Failed to import test module: test_selection", completed.stderr)
                self.assertNotIn("does not discover", completed.stderr)
                self.assertEqual(self.executed_names(suite), ["test_other.Gamma.test_third"])

    def test_python_share_that_cannot_divide_the_modules_runs_nothing_and_fails(self):
        for index, (arguments, message) in enumerate((
                (("--share", "test_selection:3/2"), "is not MODULE:K/N"),
                (("--share", "test_selection:1/1"), "is not MODULE:K/N"),
                (("--share", "test_selection:0/2"), "is not MODULE:K/N"),
                (("--share", "test_selection"), "is not MODULE:K/N"),
                (("--share", "test_absent:1/2"), "names a module whose tests this job does not discover"),
                (("--share", "test_selection:1/2", "--share", "test_selection:2/2"),
                 "the job names more than one share of test_selection"))):
            with self.subTest(arguments=arguments):
                completed, executed = self.share_lane(f"refused-{index}", *arguments)
                self.assertEqual(completed.returncode, 1, completed.stdout + completed.stderr)
                self.assertEqual(executed, [])
                self.assertIn(message, completed.stderr)

    def test_python_name_patterns_filter_independent_process_ids_without_changing_the_protocol(self):
        identities = ["test_selection.Alpha.test_component_first", "test_selection.Alpha.test_other",
                      "test_selection.Beta.test_component_second"]
        selections = (((), identities), (("test_component_",), [identities[0], identities[2]]))
        for index, (patterns, expected) in enumerate(selections):
            suite = self.root / f"process-names-{index}"
            runner = suite / "runner.py"
            write_file(runner,
                "import json, sys\nfrom pathlib import Path\n"
                f"identities = {identities!r}\n"
                "if sys.argv[1] == '--list':\n"
                "    assert sys.argv[1:] == ['--list', '--pattern', 'test_selection.py']\n"
                "    print(json.dumps(identities))\n"
                "else:\n"
                "    assert sys.argv[1] == '--case' and sys.argv[2] in identities\n"
                "    path = Path(__file__).with_name('executions.json')\n"
                "    previous = json.loads(path.read_text()) if path.exists() else []\n"
                "    staged = path.with_suffix('.partial')\n"
                "    staged.write_text(json.dumps(previous + [sys.argv[2]]))\n"
                "    staged.replace(path)\n")
            arguments = [item for pattern in patterns for item in ("--name-pattern", pattern)]
            completed = self.python_lane(suite, "--process-runner", str(runner),
                                         "--pattern", "test_selection.py", *arguments)
            self.assertEqual(completed.returncode, 0, completed.stdout + completed.stderr)
            self.assertEqual(self.executed_names(suite), expected)

    def aggregate_suite(self, name: str) -> Path:
        suite = self.root / name
        write_files(suite, {
            "support_cases.py": (
                "import unittest\n"
                "class Imported(unittest.TestCase):\n"
                "    def test_first(self): pass\n"
                "    def test_second(self): pass\n"
            ),
            "test_aggregate.py": (
                "import sys, unittest\nfrom support_cases import Imported\n"
                "class Local(unittest.TestCase):\n"
                "    def test_nested_summary(self):\n"
                "        print('Ran 900 tests in 0.001s\\n\\nOK (skipped=899)', file=sys.stderr)\n"
            ),
        })
        return suite

    def aggregate_lane(self, suite: Path, *arguments: str, skip_imported=False, **extra: str):
        if not skip_imported:
            return self.python_lane(suite, "--pattern", "test_aggregate.py", *arguments, **extra)
        declared = self.fixture_policy("python", module="support_cases")
        bootstrap = self.capability_bootstrap("checkpoint_unittest", declared, "raise SystemExit(runner.main())")
        return subprocess.run(
            [sys.executable, "-B", "-c", bootstrap, "--start-directory", str(suite),
             "--pattern", "test_aggregate.py", *arguments],
            env=self.clean_environment(**extra, SEEDDESK_CAPABILITY_REPORT_KEY=CAPABILITY_REPORT_KEY),
            cwd=self.root, text=True, capture_output=True, timeout=120)

    def summary_rows(self, completed) -> list[tuple[int, str]]:
        return [(int(count), status) for count, status in
                re.findall(r"^Ran (\d+) tests? in [^\n]*\n\n([^\n]+)", completed.stderr, re.MULTILINE)]

    def test_python_aggregate_summary_counts_imported_classes_without_counting_nested_output(self):
        for observed in (False, True):
            outcomes = []
            for aggregate in (False, True):
                suite = self.aggregate_suite(f"aggregate-{observed}-{aggregate}")
                trace, extra = self.trace(f"aggregate-trace-{aggregate}") if observed else (None, {})
                arguments = ("--aggregate-summary",) if aggregate else ()
                completed = self.aggregate_lane(suite, *arguments, **extra)
                self.assertEqual(completed.returncode, 0, completed.stdout + completed.stderr)
                expected = [(2, "OK"), (900, "OK (skipped=899)"), (1, "OK")]
                self.assertEqual(self.summary_rows(completed), expected + ([(3, "OK")] if aggregate else []))
                if trace:
                    finished = self.finish_events(trace)
                    self.assertEqual(len(finished), 3, "the summary adds no test or observer outcome")
                    outcomes.append([(event.get("name"), event.get("success")) for event in finished])
            if observed:
                self.assertEqual(*outcomes)

    def test_python_aggregate_summary_includes_skips_from_imported_classes(self):
        suite = self.aggregate_suite("aggregate-skips")
        completed = self.aggregate_lane(suite, "--aggregate-summary", skip_imported=True)
        self.assertEqual(completed.returncode, 0, completed.stdout + completed.stderr)
        self.assertEqual(self.summary_rows(completed), [
            (2, "OK (skipped=2)"), (900, "OK (skipped=899)"), (1, "OK"), (3, "OK (skipped=2)")])
        count, status = self.summary_rows(completed)[-1]
        self.assertEqual(count - int(re.search(r"skipped=(\d+)", status).group(1)), 1)

    def test_python_aggregate_summary_preserves_failure_and_error_totals(self):
        suite = self.aggregate_suite("aggregate-failures")
        path = suite / "test_aggregate.py"
        write_file(path, path.read_text() +
            "    def test_failure(self): self.fail('aggregate assertion failure')\n"
            "    def test_error(self): raise RuntimeError('aggregate test error')\n")
        completed = self.aggregate_lane(suite, "--aggregate-summary")
        self.assertEqual(completed.returncode, 1, completed.stdout + completed.stderr)
        self.assertEqual(self.summary_rows(completed)[-1], (5, "FAILED (failures=1, errors=1)"))
        self.assertIn("aggregate assertion failure", completed.stderr)
        self.assertIn("aggregate test error", completed.stderr)

    def test_python_aggregate_summary_keeps_empty_and_all_skipped_selections_failed(self):
        for skipped, pattern, expected in ((False, "missing_method", (0, "FAILED")),
                                          (True, "Imported", (2, "FAILED (skipped=2)"))):
            suite = self.aggregate_suite(f"aggregate-empty-{skipped}")
            completed = self.aggregate_lane(suite, "--aggregate-summary", "--name-pattern", pattern,
                                            skip_imported=skipped)
            self.assertEqual(completed.returncode, 1, completed.stdout + completed.stderr)
            self.assertEqual(self.summary_rows(completed)[-1], expected)
            self.assertIn("executed no test", completed.stderr)

    def test_the_python_lane_runs_the_same_with_the_progress_observer(self) -> None:
        outcomes = {}
        for observed in (False, True):
            suite = self.python_suite(f"suite-{int(observed)}")
            trace, extra = self.trace(f"trace-{int(observed)}") if observed else (None, {})
            result = self.python_lane(suite, **extra)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            outcomes[observed] = (
                {name: ticks(suite, name) for name in
                 ("alpha-setup", "alpha-test", "zulu-first", "zulu-second")},
                result.returncode,
            )
            if observed:
                self.assertEqual(len(self.finish_events(trace)), 3, "each test's outcome reached the trace")
        self.assertEqual(outcomes[False], outcomes[True])
        self.assertEqual(outcomes[True][0],
                         {"alpha-setup": "x", "alpha-test": "x", "zulu-first": "x", "zulu-second": "x"})

    def test_a_failed_module_never_stops_the_modules_after_it(self) -> None:
        for observed in (False, True):
            with self.subTest(observed=observed):
                suite = self.python_suite(
                    f"failing-{int(observed)}",
                    **{"test_alpha.py": (
                        "import unittest\nclass Case(unittest.TestCase):\n"
                        "    def test_fails(self): self.fail('declared')\n"
                    )},
                )
                _, extra = self.trace(f"failing-trace-{int(observed)}") if observed else (None, {})
                result = self.python_lane(suite, **extra)
                self.assertEqual(result.returncode, 1, result.stdout + result.stderr)
                self.assertEqual(ticks(suite, "zulu-first"), "x",
                                 "a job reports every fault, so the later module still ran")

    def test_a_test_that_leaves_a_process_running_fails_the_same_with_the_progress_observer(self) -> None:
        outcomes = {}
        for observed in (False, True):
            suite = self.python_suite(
                f"leaking-{int(observed)}",
                **{"test_alpha.py": (
                    "import subprocess, unittest\nclass Case(unittest.TestCase):\n"
                    "    def test_leaks(self): subprocess.Popen(['sleep', '300'])\n"
                )},
            )
            trace, extra = self.trace(f"leaking-trace-{int(observed)}") if observed else (None, {})
            result = self.python_lane(suite, **extra)
            reported = [line for line in result.stderr.splitlines() if line.startswith("LeftRunning: ")]
            outcomes[observed] = (result.returncode, reported, ticks(suite, "zulu-first"))
            if observed:
                failed = [event for event in self.finish_events(trace) if event.get("success") is False]
                self.assertEqual(len(failed), 1, "the leaking test reached the trace as failed")
        self.assertEqual(outcomes[False], outcomes[True])
        self.assertEqual(outcomes[True], (
            1, ["LeftRunning: test_alpha.Case.test_leaks left 1 process running after it ended: sleep"], "x"))

    def test_the_rust_runtime_runs_the_same_with_the_progress_observer(self) -> None:
        executable = write_script(self.root / "libtest-fixture", LIBTEST_FIXTURE)
        trace, extra = self.trace("rust-trace")
        command = [sys.executable, "-B", str(RUST_RUNTIME), str(executable)]
        for observed in (False, True):
            environment = self.clean_environment(**(extra if observed else {}))
            result = subprocess.run(command, env=environment, cwd=self.root, text=True,
                                    capture_output=True, timeout=120)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(ticks(self.root, "executions"), "xx", "each run executed the tests once")
        names = {event.get("name") for event in records(trace / "events.jsonl")}
        self.assertTrue({"fixture::one", "fixture::two"} <= names, names)

    def fixture_policy(self, runner, **selector):
        return test_capabilities.parse(json.dumps({
            "schema": 1, "capabilities": {"private-test-audio-server": "A private server"},
            "skips": [{"runner": runner, **selector, "capability": "private-test-audio-server",
                       "reason": "fixture needs a server"}]}))

    def test_python_capability_skips_preserve_observer_parity_and_later_module_fixtures(self):
        declared = self.fixture_policy("python", module="test_alpha")
        bootstrap = self.capability_bootstrap("checkpoint_unittest", declared, "raise SystemExit(runner.main())")
        outcomes = []
        for observed in (False, True):
            suite = self.python_suite(f"cap-python-{observed}")
            trace, extra = self.trace(f"cap-python-trace-{observed}") if observed else (None, {})
            result = subprocess.run([sys.executable, "-B", "-c", bootstrap, "--start-directory", str(suite)],
                                    env=self.clean_environment(**extra, SEEDDESK_CAPABILITY_REPORT_KEY=CAPABILITY_REPORT_KEY),
                                    cwd=self.root, capture_output=True, text=True, timeout=120)
            outcomes.append((result.returncode, ticks(suite, "alpha-setup"), ticks(suite, "alpha-test"),
                             ticks(suite, "zulu-first"), ticks(suite, "zulu-second"),
                             [line for line in result.stdout.splitlines()
                              if line.startswith(test_capabilities.REPORT_PREFIX)]))
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertIn(test_capabilities.AUTH_PREFIX, result.stdout)
            if trace:
                self.assertEqual(sum(record.get("outcome") == "skipped" for record in records(trace / "events.jsonl")), 1)
        self.assertEqual(*outcomes)
        self.assertEqual(outcomes[0][:5], (0, "", "", "x", "x"))

    def test_rust_capability_skips_preserve_observer_parity_and_inherited_descriptors(self):
        self.assert_rust_capability_parity(self.root / "cap-libtest-fixture")

    def test_per_test_rust_capability_skips_preserve_observer_parity_and_inherited_descriptors(self):
        directory = self.root / "target" / "release" / "deps"
        directory.mkdir(parents=True)
        self.assert_rust_capability_parity(directory / "fixture-0123456789abcdef")

    def assert_rust_capability_parity(self, executable):
        write_script(executable, LIBTEST_FIXTURE)
        declared = self.fixture_policy("rust", package="fixture", target="lib:fixture", test="fixture::one")
        bootstrap = self.capability_bootstrap(
            "rust_test_runtime", declared,
            "from process_scope import command_main; raise SystemExit(command_main(runner.run, sys.argv[1:]))",
        )
        outcomes = []
        for observed in (False, True):
            trace, extra = self.trace(f"cap-rust-trace-{observed}") if observed else (None, {})
            with ManagedPipe() as pipe:
                os.write(pipe.write_fd, b"inherited fixture")
                pipe.close_write()
                environment = self.clean_environment(
                    **extra, SEEDDESK_CAPABILITY_REPORT_KEY=CAPABILITY_REPORT_KEY, CARGO_PKG_NAME="fixture",
                    SEEDDESK_RUST_TEST_TARGET="lib:fixture",
                    CAPABILITY_FIXTURE_TICKS=str(self.root / "executions"),
                    CAPABILITY_FIXTURE_FD=str(pipe.read_fd),
                )
                result = subprocess.run([sys.executable, "-B", "-c", bootstrap, str(executable)],
                                        env=environment, pass_fds=(pipe.read_fd,), cwd=self.root,
                                        text=True, capture_output=True, timeout=120)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
            self.assertIn(test_capabilities.AUTH_PREFIX, result.stdout)
            outcomes.append((result.returncode, [line for line in result.stdout.splitlines()
                                                if line.startswith(test_capabilities.REPORT_PREFIX)]))
            if trace:
                self.assertEqual(sum(record.get("outcome") == "skipped" for record in self.finish_events(trace)), 1)
        self.assertEqual(*outcomes)
        self.assertEqual(ticks(self.root, "executions"), "xx")

    def test_vm_capability_skips_use_the_same_graph_with_and_without_observation(self):
        declared = self.fixture_policy("vm", mode="full", case="one")
        recipe = type("Recipe", (), {"capabilities": ABSENT_AUDIO_CAPABILITY})()
        outcomes = []
        for observed in (False, True):
            executed = []
            graph = VmScenarioGraph("full", (VmCase("one", lambda guest: executed.append("one")),
                                             VmCase("two", lambda guest: executed.append("two"))))
            trace, extra = self.trace(f"cap-vm-trace-{observed}") if observed else (None, {})
            with mock.patch.dict(os.environ, self.clean_environment(**extra, SEEDDESK_CAPABILITY_REPORT_KEY=CAPABILITY_REPORT_KEY), clear=True), \
                    mock.patch.object(test_capabilities, "load", return_value=declared), \
                    mock.patch.object(test_capabilities, "_report_key", None), \
                    mock.patch("vm_acceptance.guest_recipes.selected_guest_recipe", return_value=recipe), \
                    mock.patch("sys.stdout", io.StringIO()) as output:
                test_capabilities.initialize_reports()
                values = graph.execute(object(), graph.plan())
            self.assertIn(test_capabilities.AUTH_PREFIX, output.getvalue())
            outcomes.append((executed, values))
            if trace:
                self.assertEqual(sum(record.get("outcome") == "skipped" for record in records(trace / "events.jsonl")), 1)
        self.assertEqual(*outcomes)
        self.assertEqual(outcomes[0], (["two"], {}))

