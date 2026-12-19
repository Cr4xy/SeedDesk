"""Test the diagnostic machinery, not the opt-in workloads or their timings."""
import argparse
import hashlib
import io
import json
import os
from pathlib import Path
import re
import select
import signal
import sys
import time
import tomllib
from types import SimpleNamespace
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
for _path in (ROOT / "scripts", Path(__file__).resolve().parent):
    if str(_path) not in sys.path:
        sys.path.insert(0, str(_path))
import performance  # noqa: E402
import app_location  # noqa: E402
import process_scope  # noqa: E402
import test_job_model  # noqa: E402
from repo_test_support import (  # noqa: E402
    capture_streams,
    patch_attrs,
    read_json,
    temp_dir,
    write_file,
    write_files,
    write_json,
)


# The numbers a real investigation read off this machine while an authoritative
# gate ran beside a workload: 2,084% of 3,200% busy, 516% iowait, load 17.41,
# and the gate's own role subtotal at 233% of one core.
BUSY_HOST = {"cpu_busy_percent": 2084.0, "cpu_iowait_percent": 516.0, "load_average_1m": 17.41}
GATE_CPU_PERCENT = 233.8
#: The moment a snapshot is taken and the harness's wall clock stands at while it judges its age (`StandingClock`).
STANDING_UNIX = 1_800_000_000.0


class StandingClock:
    """The `time` module as the code under test reads it, its wall clock standing at `unix`: a stamp a test
    takes from it is exactly as old as the test says when that code compares it with its own reading, however
    long a busy machine takes in between. Every other name is the real module's."""

    def __init__(self, unix):
        self.unix = unix

    def time(self):
        return self.unix

    def time_ns(self):
        return int(self.unix * 1_000_000_000)

    def __getattr__(self, name):
        return getattr(time, name)


def host_snapshot(gate_cpu_percent=None, **system):
    fields = {"cpu_cores": 32, "cpu_busy_percent": 96.0, "cpu_iowait_percent": 3.0,
              "load_average_1m": 0.9, "memory_total_kib": 65843212, "memory_available_kib": 48000000}
    fields.update(system)
    snapshot = {"schema": 6, "run_id": "aca9defd", "sequence": 144, "interval_seconds": 60.0,
                "captured_unix_seconds": STANDING_UNIX, "system": fields, "processes": {"applications": {}}}
    if gate_cpu_percent is not None:
        snapshot["processes"]["application_roles"] = {"mutator": {
            "frontend": {"processes": 1, "threads": 18, "cpu_percent": 12.0, "cpu_seconds": 3.0,
                         "resident_kib": 637272, "major_faults": 12},
            "authoritative_gate": {"processes": 114, "threads": 165, "cpu_percent": gate_cpu_percent,
                                   "cpu_seconds": 140.32, "resident_kib": 3658248, "major_faults": 1005},
            "diagnostic_gate": {"processes": 0, "threads": 0, "cpu_percent": 0.0, "cpu_seconds": 0.0,
                                "resident_kib": 0, "major_faults": 0}}}
    return snapshot


def host_record(directory, snapshot):
    path = Path(directory) / "performance"
    write_json(path / "current.json", snapshot, indent=None)
    return path


def workload_case(package="app:one-app", **fields):
    return {
        "id": "one.work",
        "package": package,
        "test": "performance::work",
        "component": package,
        "units": "items",
        "description": "work",
        "sources": [],
        "tags": [],
        **fields,
    }


def write_catalog_root(root, apps=(), cases=()):
    files = {"performance/catalog.json": {"schema": performance.SCHEMA, "cases": list(cases), "components": []}}
    for app in apps:
        files[f"apps/{app}/Makefile"] = "perf-build:\n\ttrue\n"
        files[f"apps/{app}/seeddesk-app.toml"] = ""
    write_files(root, files)


class PerformanceHarnessTests(unittest.TestCase):
    def test_local_operations_dispatch_directly_with_the_original_arguments(self):
        for arguments in (
            ["run", "--select", "text", "--scales", "1", "4", "--jobs", "2", "--timeout", "7"],
            ["command", "--name", "probe", "--component", "diagnostics", "--timeout", "7",
             "--warmup", "0", "--repeats", "1", "--", "printf", "literal $(no-shell)"],
        ):
            with self.subTest(operation=arguments[0]):
                dispatched = []
                def dispatch(args):
                    self.assertEqual(args.timeout, 7)
                    dispatched.append(args)
                    return 2
                with mock.patch.object(performance, arguments[0], side_effect=dispatch):
                    self.assertEqual(performance.main(arguments), 2)
                self.assertEqual(len(dispatched), 1)

    def test_pool_history_ignores_paths_but_keeps_measurement_settings(self):
        args = ["command", "--name", "probe", "--component", "diagnostics"]
        first = performance.parser().parse_args(args + ["--output", "/tmp/one", "--cwd", "/tmp/a",
                                                      "--", "tool", "/tmp/fixture-a"])
        second = performance.parser().parse_args(args + ["--output", "/tmp/two", "--cwd", "/tmp/b",
                                                       "--", "tool", "/tmp/fixture-b"])
        self.assertEqual(performance.measurement_identity(first), performance.measurement_identity(second))
        second.repeats += 1
        self.assertNotEqual(performance.measurement_identity(first), performance.measurement_identity(second))

    def measured_command(self, temporary, performance_directory, *extra):
        destination = Path(temporary) / "report.json"
        arguments = performance.parser().parse_args([
            "command", "--name", "probe", "--component", "diagnostics",
            "--performance-directory", str(performance_directory), "--output", str(destination),
            "--warmup", "0", "--repeats", "1", *extra, "--", sys.executable, "-c", "pass"])
        with capture_streams() as (_stdout, stderr), \
                mock.patch.object(performance, "time", StandingClock(STANDING_UNIX)):
            code = performance.command(arguments)
        return code, read_json(destination), stderr.getvalue()

    def _capture_build_command(self, package):
        prepared = {}

        def record(command, **_kwargs):
            prepared["command"] = command
            return {"status": "ok", "stdout": ""}

        with mock.patch.object(performance, "execute", side_effect=record), self.assertRaises(RuntimeError):
            # No artifact in the empty stream: the preparation call is
            # what this checks, not the missing executable after it.
            performance.build(package, temp_dir(self), 60, 2)
        return prepared["command"]

    def test_a_measurement_beside_a_build_gate_is_kept_but_never_comparable(self):
        temporary = temp_dir(self)
        directory = host_record(temporary, host_snapshot(gate_cpu_percent=GATE_CPU_PERCENT))
        code, report, banner = self.measured_command(temporary, directory)
        # The workload itself succeeded, so the number is retained and
        # exploratory; the exit code and the report say it cannot be compared.
        self.assertEqual(report["status"], "ok")
        self.assertEqual(len(report["results"]), 1)
        self.assertEqual(code, 2)
        self.assertFalse(report["comparable"])
        self.assertEqual(report["contention"]["verdict"], "contended")
        self.assertTrue(any("authoritative_gate" in note for note in report["contention"]["notes"]))
        self.assertIn("NOT USABLE FOR COMPARISON", banner)
        self.assertEqual(report["contention"]["before"]["gates"][0]["processes"], 114)

    def test_a_quiet_host_is_measured_and_compared_without_a_warning(self):
        temporary = temp_dir(self)
        directory = host_record(temporary, host_snapshot())
        code, report, banner = self.measured_command(temporary, directory)
        self.assertEqual((code, report["comparable"]), (0, True))
        self.assertEqual(report["contention"]["verdict"], "quiet")
        self.assertEqual(report["contention"]["before"]["gate_cpu_percent"], 0.0)
        self.assertEqual(banner, "")
        workloads = {"schema": performance.SCHEMA, "kind": "workloads", "provenance": {},
                     "contention": report["contention"], "results": []}
        self.assertEqual(performance.comparison(workloads, workloads)["warnings"], [])
        self.assertTrue(performance.comparison(workloads, workloads)["comparable"])

    def test_each_recorded_field_names_significant_contention_on_its_own(self):
        for field, value in BUSY_HOST.items():
            sample = performance.contention_sample_of(host_snapshot(**{field: value}))
            self.assertEqual(sample["level"], "contended", field)
            self.assertTrue(any(str(int(value)) in reason for reason in sample["contended"]), field)
        quiet = performance.contention_sample_of(host_snapshot())
        self.assertEqual((quiet["level"], quiet["contended"], quiet["unmeasured"]), ("quiet", [], []))
        # A gate below the limit is recorded without condemning the run.
        small = performance.contention_sample_of(host_snapshot(gate_cpu_percent=4.0))
        self.assertEqual((small["level"], small["gate_cpu_percent"]), ("quiet", 4.0))

    def test_a_missing_record_is_unknown_contention_and_never_a_quiet_host(self):
        temporary = temp_dir(self)
        code, report, banner = self.measured_command(temporary, temporary / "absent")
        self.assertEqual((code, report["status"], report["comparable"]), (2, "ok", False))
        self.assertEqual(report["contention"]["verdict"], "unknown")
        self.assertIn("unmeasured, never zero", " ".join(report["contention"]["notes"]))
        self.assertIn("HOST CONTENTION UNKNOWN", banner)
        stale = host_snapshot()
        stale["captured_unix_seconds"] = STANDING_UNIX - 600
        with mock.patch.object(performance, "time", StandingClock(STANDING_UNIX)):
            self.assertEqual(performance.contention_sample(host_record(temporary, stale))["level"], "unknown")
        # A malformed field is unmeasured evidence rather than a quiet machine.
        broken = performance.contention_sample_of(
            {"system": {"cpu_cores": float("nan"), "cpu_busy_percent": "busy"},
             "processes": {"application_roles": {"mutator": {"authoritative_gate": {"processes": "lots"}}}}})
        self.assertEqual((broken["level"], broken["gates"], broken["gate_cpu_percent"]), ("unknown", [], 0.0))

    def test_requiring_a_quiet_host_refuses_before_measuring_anything(self):
        temporary = temp_dir(self)
        directory = host_record(temporary, host_snapshot(gate_cpu_percent=GATE_CPU_PERCENT))
        code, report, banner = self.measured_command(temporary, directory, "--require-quiet-host")
        self.assertEqual((code, report["status"]), (1, "refused_contended_host"))
        self.assertEqual(report["results"], [])
        self.assertEqual(report["contention"]["verdict"], "contended")
        self.assertIn("refuses a busy machine", banner)

    def test_exploratory_exits_zero_while_keeping_uncomparable_verdict_and_refusing_compare(self):
        temporary = temp_dir(self)
        cases = (
            ("unknown", temporary / "absent"),
            ("contended", host_record(temporary, host_snapshot(gate_cpu_percent=GATE_CPU_PERCENT))),
        )
        for verdict, directory in cases:
            with self.subTest(verdict=verdict):
                code, report, banner = self.measured_command(temporary, directory, "--exploratory")
                self.assertEqual((code, report["status"], report["comparable"]), (0, "ok", False))
                self.assertTrue(report["configuration"]["exploratory"])
                self.assertEqual(report["contention"]["verdict"], verdict)
                self.assertIn("EXPLORATORY ONLY, NOT USABLE FOR COMPARISON", banner)
                self.assertIn("--exploratory (exit 0)", banner)
                workloads = {"schema": performance.SCHEMA, "kind": "workloads", "provenance": {},
                             "contention": report["contention"], "results": []}
                self.assertFalse(performance.comparison(workloads, workloads)["comparable"])
        # --exploratory never masks a failing command.
        failed_out = temporary / "failed.json"
        failed_args = performance.parser().parse_args([
            "command", "--name", "probe", "--component", "diagnostics",
            "--performance-directory", str(temporary / "absent"), "--output", str(failed_out),
            "--warmup", "0", "--repeats", "1", "--exploratory", "--", sys.executable, "-c", "raise SystemExit(7)"])
        with capture_streams():
            self.assertEqual(performance.command(failed_args), 1)
        self.assertEqual(read_json(failed_out)["status"], "failed")
        for operation, extra in (("run", []), ("command", ["--name", "p", "--component", "d", "--", "true"])):
            with self.subTest(operation=operation), capture_streams(), self.assertRaises(SystemExit) as exited:
                performance.parser().parse_args([operation, "--exploratory", "--require-quiet-host", *extra])
            self.assertEqual(exited.exception.code, 2)

    def test_run_prints_preflight_before_building_and_honours_exploratory(self):
        temporary = temp_dir(self)
        catalog = {"schema": performance.SCHEMA, "cases": [workload_case(package="core")], "components": []}
        sample_output = performance.PREFIX + json.dumps({
            "schema": performance.SCHEMA, "units_per_operation": 1,
            "wall_ns_per_operation": [100.0], "cpu_ns_per_operation": [50.0],
        })
        for exploratory, expected_code, expected_preflight in (
            (True, 0, "Running with --exploratory"),
            (False, 2, "comparable: false, exit 2"),
        ):
            with self.subTest(exploratory=exploratory):
                destination = temporary / f"run-{exploratory}.json"
                seen_before_build = []
                stdout_buffer = io.StringIO()

                def fake_build(*_args, **_kwargs):
                    seen_before_build.append(stdout_buffer.getvalue())
                    return str(temporary / "fake-bin")

                def fake_execute(*_args, **_kwargs):
                    return {"status": "ok", "returncode": 0, "stdout": sample_output, "stderr": "",
                            "wall_seconds": 0.01, "user_cpu_seconds": 0.005, "system_cpu_seconds": 0.0}

                argv = ["run", "--select", "one.work", "--scales", "1", "--samples", "3",
                        "--performance-directory", str(temporary / "absent"), "--output", str(destination)]
                if exploratory:
                    argv.append("--exploratory")
                args = performance.parser().parse_args(argv)
                with mock.patch.object(performance, "load_catalog", return_value=catalog), \
                        mock.patch.object(performance, "build", side_effect=fake_build), \
                        mock.patch.object(performance, "execute", side_effect=fake_execute), \
                        mock.patch("sys.stdout", stdout_buffer), mock.patch("sys.stderr", io.StringIO()):
                    code = performance.run(args)
                self.assertEqual(code, expected_code)
                self.assertEqual(len(seen_before_build), 1)
                self.assertIn("Host contention preflight: unknown at start", seen_before_build[0])
                self.assertIn(expected_preflight, seen_before_build[0])
                report = read_json(destination)
                self.assertEqual((report["status"], report["comparable"]), ("ok", False))
                self.assertEqual(report["configuration"]["exploratory"], exploratory)
                self.assertFalse(performance.comparison(report, report)["comparable"])

    def test_pool_sandbox_without_performance_record_explains_sandbox_cause(self):
        temporary = temp_dir(self)
        default_dir = temporary / "default-perf"
        custom_dir = temporary / "custom-absent"
        pool_env = {k: v for k, v in os.environ.items() if k != "SEEDDESK_PERFORMANCE"}
        pool_env["SEEDDESK_JOB_ID"] = "focused"
        with mock.patch.dict(os.environ, pool_env, clear=True), \
                mock.patch.object(performance, "performance_directory", return_value=default_dir):
            sample = performance.contention_sample(default_dir)
            self.assertEqual((sample["level"], sample.get("sandbox")), ("unknown", "test_worker_pool"))
            self.assertIn("Test Worker Pool job sandboxes do not mount", sample["unmeasured"][0])
            self.assertIn("unmeasured, never zero", sample["unmeasured"][0])

            # An explicit custom directory inside a pool job is not misclassified as the default sandbox path.
            custom = performance.contention_sample(custom_dir)
            self.assertIsNone(custom.get("sandbox"))
            self.assertIn("the performance record is unavailable", custom["unmeasured"][0])

            code, report, banner = self.measured_command(temporary, default_dir, "--require-quiet-host")
            self.assertEqual((code, report["status"]), (1, "refused_contended_host"))
            self.assertEqual(report["results"], [])
            self.assertIn("cannot succeed inside a Test Worker Pool job sandbox", banner)
            self.assertIn("--exploratory", banner)

            code, report, banner = self.measured_command(temporary, default_dir)
            self.assertEqual((code, report["status"], report["comparable"]), (2, "ok", False))
            self.assertIn("pass --exploratory to exit 0 for intentional pool runs", banner)

    def test_comparing_a_contended_or_unrecorded_report_is_refused(self):
        good = {"id": "fixture", "scale": 1, "status": "ok", "measurement": {
            "units_per_operation": 1, "wall_ns_per_operation": [10], "cpu_ns_per_operation": [5]}}
        base = {"schema": performance.SCHEMA, "kind": "workloads", "provenance": {}, "results": [good]}
        quiet = {**base, "contention": {"verdict": "quiet", "comparable": True, "notes": []}}
        busy = {**base, "contention": {"verdict": "contended", "comparable": False,
                                       "notes": ["before: a trusted build-broker gate is running"]}}
        self.assertTrue(performance.comparison(quiet, quiet)["comparable"])
        result = performance.comparison(quiet, busy)
        self.assertFalse(result["comparable"])
        self.assertIn("the after report was measured on a contended host", result["warnings"][0])
        older = performance.comparison(base, quiet)
        self.assertFalse(older["comparable"])
        self.assertIn("predates host-contention recording", older["warnings"][0])
        # The measurement rows themselves survive either way.
        self.assertEqual(result["results"][0]["status"], "compared")

    def test_catalog_names_real_ignored_workloads_and_every_app(self):
        # The scenario directory holds its Test Jobs mapping beside the
        # scenarios; the real catalog loads without mistaking it for one.
        self.assertTrue((ROOT / "performance/scenarios" / performance.TEST_JOB_MAPPING).is_file())
        # SeedDesk's own workloads; an app's are its own jobs' to hold to its
        # test executable (scripts/test_job_apps.py workloads).
        catalog = performance.seeddesk_workloads()
        files = {
            "core": ROOT / "crates/seeddesk-core/tests/performance.rs",
            "workflow": ROOT / "crates/seeddesk-workflow/tests/performance.rs",
            "desktop": ROOT / "crates/seeddesk-desktop/src/tests/performance.rs",
            "mutator": ROOT / "crates/seeddesk-mutator/src/performance.rs",
        }
        for case in catalog["cases"]:
            if case.get("kind") == "command":
                self.assertTrue(case["argv"])
                continue
            name = case["test"].split("::")[-1]
            self.assertIsNone(performance.app_identifier(case["package"]))
            source_path = ROOT / case["test_source"] if case.get("test_source") else files[case["package"]]
            source = source_path.read_text()
            self.assertRegex(source, r'#\[test\]\s*#\[ignore = "opt-in performance workload"\]\s*fn ' + re.escape(name) + r'\(')
        apps = {f"app:{path.parent.name}" for path in (ROOT / "apps").glob("*/seeddesk-app.toml")}
        self.assertEqual(apps, {c["id"] for c in performance.load_catalog()["components"] if c["id"].startswith("app:")})

    def test_seeddesk_names_no_apps_workload_and_an_app_names_its_own_in_full(self):
        root = temp_dir(self)
        write_catalog_root(root, apps=("one-app",), cases=(workload_case(),))
        write_file(root / "apps/one-app/src/work.rs", "")
        with self.assertRaisesRegex(ValueError, "declared in that app's own performance.json"):
            performance.load_catalog(root)
        write_json(root / "performance/catalog.json", {"schema": performance.SCHEMA, "cases": [], "components": []})
        workloads = root / "apps/one-app/performance.json"
        for declared, message in (
            (workload_case(), None),
            ({key: value for key, value in workload_case().items() if key != "units"}, "lacks units"),
            (workload_case(owner="me"), "has unknown owner"),
            (workload_case(test="performance::work()"), "module::function"),
            (workload_case(sources=["../outside.rs"]), "below the app's directory"),
            (workload_case(sources=["src/gone.rs"]), "missing source"),
            # Its own sources lie below its directory, wherever that is,
            # never at the path SeedDesk's checkout gives that directory.
            (workload_case(sources=["apps/one-app/src/work.rs"]), "missing source"),
            (workload_case(test_source="src/gone.rs"), "missing source"),
        ):
            with self.subTest(message=message):
                write_json(workloads, {"cases": [declared]})
                if message is None:
                    self.assertEqual([entry["id"] for entry in performance.load_catalog(root)["cases"]], ["one.work"])
                else:
                    with self.assertRaisesRegex(ValueError, message):
                        performance.load_catalog(root)
        write_json(workloads, {"cases": [workload_case(), workload_case()]})
        with self.assertRaisesRegex(ValueError, "declares workload 'one.work' twice"):
            performance.load_catalog(root)

    def test_an_app_names_its_sources_from_where_they_lie_and_the_catalog_states_repository_paths(self):
        directory = temp_dir(self)
        root = directory / "seeddesk"
        write_catalog_root(root)
        write_json(root / test_job_model.DEFINITIONS_FILE, {"app_api_crates": ["shared-crate"]})
        for crate in ("shared-crate", "private-crate"):
            write_files(root / "crates/apps" / crate, {
                "Cargo.toml": f'[package]\nname = "{crate}"\n',
                "src/canvas.rs": "",
            })
        checkout = directory / "our-apps"
        declared = workload_case(sources=["src/work.rs"], shared_sources={"shared-crate": ["src/canvas.rs"]}, test_source="src/tests.rs")
        for app in (root / "apps/one-app", checkout / "one-app"):
            write_files(app, {
                "seeddesk-app.toml": 'description = "One"\n',
                "Makefile": "perf-build:\n\ttrue\n",
                "src/work.rs": "",
                "src/tests.rs": "",
                "performance.json": {"cases": [declared]},
            })

        def loaded():
            return [(entry["sources"], entry.get("test_source"), "shared_sources" in entry)
                    for entry in performance.load_catalog(root)["cases"]]

        self.assertEqual(loaded(), [(["apps/one-app/src/work.rs", "crates/apps/shared-crate/src/canvas.rs"],
                                     "apps/one-app/src/tests.rs", False)])
        host = write_json(directory / "host.json", {"schema": 1, "repositories": [
            {"name": "our-apps", "checkout": os.fspath(checkout)}]})
        with mock.patch.dict(os.environ, {app_location.HOST_REPOSITORIES_ENVIRONMENT: os.fspath(host)}):
            # The repository's app takes the built-in one's place, and its
            # unchanged declaration names its files where the job model does.
            self.assertEqual(loaded(), [(
                ["app-repositories/our-apps/one-app/src/work.rs", "crates/apps/shared-crate/src/canvas.rs"],
                "app-repositories/our-apps/one-app/src/tests.rs", False)])
            component = next(entry for entry in performance.load_catalog(root)["components"]
                             if entry["id"] == "app:one-app")
            self.assertEqual(component["sources"], ["app-repositories/our-apps/one-app/"])
            self.assertIn("perf-build SEEDDESK_ROOT=", component["extension"])

        workloads = root / "apps/one-app/performance.json"
        for shared, message in (
            ({"private-crate": ["src/canvas.rs"]}, "not a crate SeedDesk offers apps"),
            ({"shared-crate": ["src/gone.rs"]}, "missing source of shared-crate: src/gone.rs"),
            ({"shared-crate": ["../private-crate/src/canvas.rs"]}, "below that crate's directory"),
            ({"shared-crate": []}, "below that crate's directory"),
            ({}, "below that crate's directory"),
            (["shared-crate/src/canvas.rs"], "below that crate's directory"),
        ):
            with self.subTest(shared=shared):
                write_json(workloads, {"cases": [workload_case(sources=["src/work.rs"], shared_sources=shared)]})
                with self.assertRaisesRegex(ValueError, message):
                    performance.load_catalog(root)

    def test_an_app_workload_is_built_by_that_apps_own_makefile(self):
        # An app owns its lockfile, its own workspace, and the build identity
        # only its Makefile computes, so the root Cargo wrapper cannot build
        # one. The goal is fixed here so a catalog entry cannot name another.
        command = self._capture_build_command("app:seedterm")
        self.assertEqual(command[:3], ["make", "--silent", "-C"])
        self.assertEqual(Path(command[3]), ROOT / "apps/seedterm")
        self.assertEqual(command[4], performance.APP_PERF_GOAL)
        # Told which SeedDesk builds it, as an app outside this checkout asks.
        self.assertIn(f"SEEDDESK_ROOT={ROOT}", command[5:])
        self.assertNotIn("scripts/cargo.sh", " ".join(command))

    def test_a_root_workload_is_linked_as_the_manifest_links_production(self):
        # The test wrapper compiles release tests without LTO across 16 codegen units; perf
        # workloads must match `[profile.release]` read from `Cargo.toml` rather than a hardcoded
        # copy that can fall behind.
        directory = temp_dir(self)
        manifest = directory / "Cargo.toml"
        write_file(manifest, '[profile.release]\nlto = "thin"\ncodegen-units = 7\n')
        self.assertEqual(performance.production_code_generation(directory),
                         ["--config", 'profile.release.lto="thin"', "--config", "profile.release.codegen-units=7"])
        write_file(manifest, "[profile.release]\nlto = false\ncodegen-units = 1\n")
        self.assertEqual(performance.production_code_generation(directory),
                         ["--config", "profile.release.lto=false", "--config", "profile.release.codegen-units=1"])

        command = self._capture_build_command("mutator")
        overrides = [command[index + 1] for index, argument in enumerate(command) if argument == "--config"]
        release = tomllib.loads((ROOT / "Cargo.toml").read_text())["profile"]["release"]
        self.assertEqual(overrides, ["profile.release.debug-assertions=false",
                                     "profile.release.overflow-checks=false",
                                     f"profile.release.lto={json.dumps(release['lto'])}",
                                     f"profile.release.codegen-units={release['codegen-units']}"])

    def test_workload_preparation_carries_verified_runtime_assets(self):
        assets = performance.runtime_assets
        image = b"synthetic font fixture"
        asset = assets.Asset("seeddesk-font-cjk", "font.dat", len(image), hashlib.sha256(image).hexdigest())
        root = temp_dir(self)
        executable = root / "release/deps/workload"
        executable.parent.mkdir(parents=True)
        write_file(root / asset.source, image)
        for package, target in (("mutator", "seeddesk-mutator"), ("app:seedterm", "fixture-app")):
            event = {"reason": "compiler-artifact", "executable": str(executable),
                     "target": {"name": target}, "profile": {"test": True}}
            with self.subTest(package=package), \
                 patch_attrs(performance, ROOT=root, production_code_generation=mock.Mock(return_value=[]),
                             app_bin_name=mock.Mock(return_value=target),
                             execute=mock.Mock(return_value={"status": "ok", "stdout": json.dumps(event)})), \
                 mock.patch.object(assets, "ASSETS", (asset,)):
                self.assertEqual(performance.build(package, root / "logs", 60, 2), str(executable))
                carried = executable.parent / asset.name
                self.assertEqual(carried.read_bytes(), image)
                self.assertEqual(carried.stat().st_mode & 0o777, 0o555)
                carried.unlink()
                write_file(root / asset.source, b"damaged")
                with self.assertRaises(assets.AssetError):
                    performance.build(package, root / "logs", 60, 2)
                self.assertFalse(carried.exists())
                write_file(root / asset.source, image)

    def test_every_app_answers_the_goal_its_recipe_names(self):
        # The coverage entry for each app tells a future investigation to run
        # this goal. An app whose Makefile has no such target would send that
        # reader to a command that does not exist.
        goal = performance.APP_PERF_GOAL
        for makefile in (ROOT / "scripts/app.mk",):
            with self.subTest(recipe=makefile.name):
                source = makefile.read_text()
                self.assertRegex(source, rf"(?m)^\.PHONY:.*\b{goal}\b")
                self.assertRegex(source, rf"(?m)^{goal}:")
                # Never into the directory the accepted release payload is
                # promoted from.
                self.assertRegex(
                    source, rf"(?m)^{goal}: override CARGO_TARGET_DIR := \$\(APP_PERFORMANCE_TARGET_DIR\)$"
                )

    def test_a_package_that_could_escape_the_apps_directory_is_not_an_app(self):
        for rejected in ("app:", "app:.", "app:..", "app:../../etc", "app:no-such-app"):
            with self.subTest(package=rejected):
                self.assertFalse(performance.known_package(rejected))
        self.assertTrue(performance.known_package("app:seedterm"))
        self.assertTrue(performance.known_package("core"))
        self.assertFalse(performance.known_package("no-such-package"))

    def test_an_apps_bin_target_is_read_from_its_manifest(self):
        # A package name may not start with a digit, so an app directory's
        # name is not always the target the compiler reports.
        self.assertEqual(performance.app_bin_name("seedterm"), "seedterm")
        root = temp_dir(self)
        write_file(
            root / "apps/9-lives/Cargo.toml",
            '[package]\nname = "lives-9"\n[[bin]]\nname = "lives-9"\npath = "src/main.rs"\n',
        )
        self.assertEqual(performance.app_bin_name("9-lives", root), "lives-9")

    def test_an_app_declares_its_own_workloads_and_no_one_elses(self):
        root = temp_dir(self)
        write_catalog_root(root, apps=("one-app", "two-app"))
        workloads = root / "apps/one-app/performance.json"
        write_json(workloads, {"cases": [workload_case("app:one-app")]})
        self.assertEqual(
            [entry["id"] for entry in performance.load_catalog(root)["cases"]],
            ["one.work"],
            "an app's own performance.json joins the catalog",
        )
        write_json(workloads, {"cases": [workload_case("app:two-app")]})
        with self.assertRaisesRegex(ValueError, "only declare workloads of package app:one-app"):
            performance.load_catalog(root)

    def test_naming_one_component_does_not_return_every_component(self):
        # "the terminal is slow" has to reach the terminal, and a shared
        # recipe that named one app as its example would put that app's name
        # in all twenty-one of them.
        catalog = performance.load_catalog()
        components = [c for c in catalog["components"] if c["id"].startswith("app:")]
        self.assertGreater(len(components), 1)
        for component in components:
            app = component["id"].split(":", 1)[1]
            with self.subTest(app=app):
                matched = [other["id"] for other in performance.select(components, app)]
                self.assertEqual(matched, [component["id"]])

    def test_an_app_named_like_another_apps_keyword_is_still_named_alone(self):
        # The Settings app is called what Appearance Control and Autostart
        # Control list among their search keywords. Naming it reaches it, and
        # the keyword still finds the others when it names no app.
        components = [
            {"id": "app:settings", "tags": ["preferences"]},
            {"id": "app:appearance-control", "tags": ["wallpaper", "settings"]},
            {"id": "app:autostart-control", "tags": ["startup", "settings"]},
            {"id": "shared-ui", "description": "controls every settings page draws"},
        ]
        self.assertEqual(
            [item["id"] for item in performance.select(components, "settings")],
            ["app:settings", "shared-ui"],
        )
        without_the_app = components[1:]
        self.assertEqual(
            [item["id"] for item in performance.select(without_the_app, "settings")],
            ["app:appearance-control", "app:autostart-control", "shared-ui"],
        )
        cases = [{"id": "settings.scroll", "component": "app:settings"}]
        self.assertEqual(performance.select(cases, "settings"), cases)

    def test_an_app_with_workloads_stops_reporting_as_uncovered(self):
        catalog = performance.load_catalog()
        measured = [
            {"id": case["id"], "status": "ok"}
            for case in catalog["cases"]
            if case["component"] == "app:seedterm"
        ]
        self.assertTrue(measured, "seedterm must keep at least one workload")
        entry = next(
            component
            for component in performance.coverage(catalog, measured)
            if component["id"] == "app:seedterm"
        )
        self.assertEqual(entry["status"], "partial algorithm coverage")
        self.assertEqual(
            sorted(entry["measured_workloads"]), sorted(row["id"] for row in measured)
        )

    def test_stress_is_not_an_acceptance_prerequisite(self):
        # The benchmark support is compiled with ignored tests, but none of
        # the acceptance entry points may opt into the workloads.
        for relative in ("scripts/test-all.sh", "scripts/test_job_gate.py", "scripts/check.sh",
                         "scripts/desktop-lane.sh", "scripts/mutator-lane.sh"):
            source = (ROOT / relative).read_text()
            self.assertNotIn("scripts/performance.py", source)
            self.assertNotIn("opt-in performance workload", source)
        for job in test_job_model.definitions_document(ROOT)["jobs"]:
            with self.subTest(job=job["id"]):
                self.assertNotIn("scripts/performance.py", job["command"])
        makefile = (ROOT / "scripts/account.mk").read_text()
        for line in makefile.splitlines():
            if line.startswith(("build:", "test-all:", "test-fast:")):
                self.assertNotIn("perf", line.split(":", 1)[1])

    def test_a_fast_measurement_does_not_read_as_no_measurement(self):
        # In a fixed millisecond unit a nanosecond-scale result prints as
        # 0.0000, which is what a workload that measured nothing looks like.
        self.assertEqual(performance.duration(14.1), "14.100 ns")
        self.assertEqual(performance.duration(58801.0), "58.801 us")
        self.assertEqual(performance.duration(2012900.0), "2.013 ms")
        self.assertEqual(performance.duration(5.2e9), "5.200 s")

    def test_distribution_uses_nearest_rank_without_inventing_samples(self):
        summary = performance.distribution([1, 2, 3, 4])
        self.assertEqual(summary["median"], 2.5)
        self.assertEqual(summary["p99"], 4)
        for values in ([], [float("nan")], [float("inf")], [-1], [True]):
            with self.assertRaises(ValueError):
                performance.distribution(values)

    def test_resource_probe_closes_every_instance_after_a_shared_quota_failure(self):
        with mock.patch.object(performance, "open_inotify", side_effect=[101, 102, OSError(24, "Too many open files")]), \
                mock.patch.object(performance.os, "close") as close:
            result = performance.resource_snapshot()["inotify_probe"]
        self.assertEqual(result["status"], "unavailable")
        self.assertEqual(result["opened"], 2)
        self.assertEqual(result["errno"], 24)
        self.assertEqual([call.args[0] for call in close.call_args_list], [101, 102])

    def test_resource_probe_is_bounded_and_closes_instances_on_interruption(self):
        with mock.patch.object(performance, "open_inotify", side_effect=range(101, 109)) as initialize, \
                mock.patch.object(performance.os, "close") as close:
            result = performance.resource_snapshot()["inotify_probe"]
        self.assertEqual(result["status"], "available")
        self.assertEqual(initialize.call_count, 8)
        self.assertEqual(close.call_count, 8)
        with mock.patch.object(performance, "open_inotify", side_effect=[101, KeyboardInterrupt]), \
                mock.patch.object(performance.os, "close") as close:
            with self.assertRaises(KeyboardInterrupt):
                performance.resource_snapshot()
        close.assert_called_once_with(101)

    def test_zero_tests_and_duplicate_metrics_are_errors(self):
        valid = {"schema": 1, "units_per_operation": 1, "wall_ns_per_operation": [1, 2, 3], "cpu_ns_per_operation": [0, 1, 2]}
        line = performance.PREFIX + json.dumps(valid)
        self.assertEqual(performance.parse_measurement(line)["wall_ns_per_operation_summary"]["count"], 3)
        self.assertEqual(performance.parse_measurement("test fixture ... " + line)["units_per_operation"], 1)
        for value in ("test result: ok. 0 passed", line + "\n" + line):
            with self.assertRaises(ValueError):
                performance.parse_measurement(value)

    def test_timeout_reaps_child_and_stops_descendant_group(self):
        temporary = temp_dir(self)
        child_program = (
            "import json,os,signal; from pathlib import Path; "
            "birth=int(Path('/proc/self/stat').read_text().rsplit(')',1)[1].split()[19]); "
            "print(json.dumps({'pid':os.getpid(),'start_ticks':birth}),flush=True); "
            "signal.pause()"
        )
        program = ("import subprocess,sys,signal; "
                   f"subprocess.Popen([sys.executable,'-c',{child_program!r}]); signal.pause()")
        assertion = self
        startup_deadline = time.monotonic() + 30

        class ReadySink(io.BytesIO):
            descriptor = None
            identity = None
            pinned_at = None

            def flush(self):
                if self.descriptor is not None or b"\n" not in self.getvalue():
                    return
                identity = json.loads(self.getvalue().split(b"\n", 1)[0])
                # The still-blocked descendant supplies its own birth
                # identity. Pin before permitting the measured timeout;
                # a later PID reuse cannot change this exit observation.
                descriptor = os.pidfd_open(identity["pid"])
                try:
                    fields = Path(f"/proc/{identity['pid']}/stat").read_text().rsplit(")", 1)[1].split()
                    assertion.assertEqual(int(fields[19]), identity["start_ticks"])
                    assertion.assertNotIn(fields[0], ("Z", "X", "x"))
                except BaseException:
                    os.close(descriptor)
                    raise
                self.identity = identity
                self.descriptor = descriptor
                self.pinned_at = time.monotonic()

        sink = ReadySink()

        def workload_clock():
            if sink.pinned_at is not None:
                # Exercise the actual three-second timeout only after
                # startup is established; host scheduling cannot turn a
                # missing producer into a passing cleanup observation.
                return 3.0 + time.monotonic() - sink.pinned_at
            if time.monotonic() >= startup_deadline:
                raise AssertionError("timeout fixture never supplied a live descendant identity")
            return 0.0

        try:
            with mock.patch.object(performance, "time", SimpleNamespace(monotonic=workload_clock)):
                result = performance.execute([sys.executable, "-c", program], cwd=temporary,
                                             timeout=3, output_sink=sink)
            self.assertIsNotNone(sink.descriptor, "the timeout must follow live descendant acquisition")
            self.assertEqual(result["status"], "timeout")
            self.assertEqual(result["returncode"], -signal.SIGKILL)
            snapshot = result["failure_snapshot"]
            self.assertFalse(snapshot["truncated"])
            rows = [row for row in snapshot["processes"] if row["pid"] == sink.identity["pid"]]
            self.assertEqual(len(rows), 1)
            self.assertEqual(rows[0]["start_ticks"], sink.identity["start_ticks"])
            self.assertEqual(rows[0]["parent_pid"], snapshot["root_pid"])
            self.assertNotIn(rows[0]["state"], ("Z", "X", "x"))
            self.assertTrue(any(row.get("thread_waits") for row in snapshot["processes"]))
            poller = select.poll()
            poller.register(sink.descriptor, select.POLLIN)
            exited = poller.poll(30_000)
            self.assertEqual([descriptor for descriptor, _ in exited], [sink.descriptor],
                             "descendant survived workload timeout")
            self.assertEqual(exited[0][1] & (select.POLLIN | select.POLLNVAL), select.POLLIN,
                             "only the retained process's exit readiness proves cleanup")
        finally:
            if sink.descriptor is not None:
                try:
                    signal.pidfd_send_signal(sink.descriptor, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                finally:
                    os.close(sink.descriptor)
            sink.close()

    def test_output_is_bounded_and_nonzero_exit_is_failure(self):
        temporary = temp_dir(self)
        flood = performance.execute([sys.executable, "-c", "import os; os.write(1,b'x'*100000)"],
                                    cwd=temporary, timeout=30, output_limit=100)
        self.assertEqual(flood["status"], "output_limit")
        self.assertEqual(len(flood["stdout"]), 100)
        failed = performance.execute([sys.executable, "-c", "raise SystemExit(7)"], cwd=temporary, timeout=30)
        self.assertEqual(failed["status"], "failed")
        self.assertEqual(failed["returncode"], 7)

    def test_preparation_output_is_visible_before_the_child_exits(self):
        temporary = temp_dir(self)
        ready = temporary / "continue"

        class ProgressSink(io.BytesIO):
            def flush(self):
                if b"ready" in self.getvalue():
                    ready.touch()

        sink = ProgressSink()
        program = (
            "import time; from pathlib import Path\n"
            "print('ready', flush=True)\n"
            "while not Path('continue').exists(): time.sleep(.01)\n"
            "print('finished', flush=True)\n"
        )
        result = performance.execute([sys.executable, "-c", program], cwd=temporary,
                                     timeout=20, output_sink=sink)
        self.assertEqual(result["status"], "ok")
        self.assertEqual(sink.getvalue(), b"ready\nfinished\n")

    def test_snapshot_missing_stale_and_wrong_schema_are_not_zero_cost(self):
        temporary = temp_dir(self)
        self.assertEqual(performance.observe_snapshot(temporary)["status"], "unavailable")
        path = temporary / "current.json"
        for schema in (5, 6, 7, 8):
            write_json(path, {"schema": schema, "captured_unix_seconds": time.time() - 600, "interval_seconds": 60})
            self.assertEqual(performance.observe_snapshot(temporary)["status"], "stale")
            snapshot = {"schema": schema, "captured_unix_seconds": time.time(), "interval_seconds": 60,
                        "interval": {"application_interactions": {"mutator.text_selection": {"counters": {"motions": 5}}}}}
            write_json(path, snapshot)
            self.assertEqual(performance.observe_snapshot(temporary)["snapshot"], snapshot)
        write_file(path, '{"schema":999}')
        self.assertEqual(performance.observe_snapshot(temporary)["status"], "unavailable")

    def test_private_snapshots_report_private_preserve_contention_and_respect_staleness(self):
        temporary = temp_dir(self)
        quiet_private = {**host_snapshot(), "schema": 8, "private": True}
        quiet_dir = host_record(temporary / "quiet", quiet_private)
        with mock.patch.object(performance, "time", StandingClock(STANDING_UNIX)):
            observed = performance.observe_snapshot(quiet_dir)
            self.assertEqual(observed["status"], "private")
            self.assertEqual(observed["snapshot"], quiet_private)
            self.assertIn("lock screen or an administrator password prompt", observed["reason"])
            sample = performance.contention_sample(quiet_dir)
            self.assertEqual((sample["level"], sample["record"]), ("quiet", "private"))

        code, report, banner = self.measured_command(temporary / "run-quiet", quiet_dir, "--require-quiet-host")
        self.assertEqual((code, report["status"], report["comparable"]), (0, "ok", True))
        self.assertEqual(report["contention"]["verdict"], "quiet")
        self.assertEqual(banner, "")

        busy_private = {**host_snapshot(**BUSY_HOST), "schema": 8, "private": True}
        busy_dir = host_record(temporary / "busy", busy_private)
        with mock.patch.object(performance, "time", StandingClock(STANDING_UNIX)):
            busy_sample = performance.contention_sample(busy_dir)
            self.assertEqual((busy_sample["level"], busy_sample["record"]), ("contended", "private"))

        stale_private = {**quiet_private, "captured_unix_seconds": STANDING_UNIX - 600}
        stale_dir = host_record(temporary / "stale", stale_private)
        with mock.patch.object(performance, "time", StandingClock(STANDING_UNIX)):
            self.assertEqual(performance.observe_snapshot(stale_dir)["status"], "stale")
            self.assertEqual(performance.contention_sample(stale_dir)["level"], "unknown")

        observed_out = temporary / "observe.json"
        observe_args = performance.parser().parse_args([
            "observe", "--seconds", "0",
            "--performance-directory", str(quiet_dir),
            "--output", str(observed_out),
        ])
        with capture_streams(), \
                mock.patch.object(performance, "time", StandingClock(STANDING_UNIX)), \
                mock.patch.object(performance, "execute", return_value={"status": "ok", "stdout": "{}"}):
            observe_code = performance.observe(observe_args)
        self.assertEqual(observe_code, 1)
        observe_report = read_json(observed_out)
        self.assertEqual(observe_report["status"], "incomplete")
        self.assertEqual(observe_report["sampling"]["private_snapshots"], 1)

    def test_comparison_keeps_missing_and_failed_rows(self):
        good = {"id": "fixture", "scale": 1, "status": "ok", "measurement": {
            "units_per_operation": 1, "wall_ns_per_operation": [10, 20, 30], "cpu_ns_per_operation": [5, 10, 15]}}
        a = {"schema": 1, "kind": "workloads", "provenance": {}, "results": [good]}
        b = {**a, "results": [{**good, "status": "timeout"}]}
        row = performance.comparison(a, b)["results"][0]
        self.assertEqual(row["status"], "missing or failed measurement")
        self.assertNotIn("wall_ns_per_operation", row)

    def test_failed_warmup_is_retained_and_prevents_measured_repeats(self):
        temporary = temp_dir(self)
        destination = temporary / "report.json"
        # A named record keeps this hermetic: the machine running the gate
        # is busy, and a failed measurement is a failure either way.
        arguments = performance.parser().parse_args([
            "command", "--name", "failure", "--component", "diagnostics", "--output", str(destination),
            "--performance-directory", str(host_record(temporary, host_snapshot())),
            "--", sys.executable, "-c", "raise SystemExit(3)"])
        self.assertEqual(performance.command(arguments), 1)
        report = read_json(destination)
        self.assertEqual(len(report["results"]), 1)
        self.assertTrue(report["results"][0]["warmup"])
        self.assertEqual(report["status"], "failed")
        self.assertEqual(destination.stat().st_mode & 0o777, 0o600)

    def test_successful_parent_with_unfinished_child_is_not_a_measurement(self):
        temporary = temp_dir(self)
        program = "import subprocess,sys; subprocess.Popen([sys.executable,'-c','import time; time.sleep(60)'])"
        result = performance.execute([sys.executable, "-c", program], cwd=temporary, timeout=30)
        self.assertEqual(result["status"], "unfinished_children")

    def test_registered_scenario_roundtrips_literal_arguments(self):
        root = temp_dir(self)
        (root / "performance").mkdir()
        catalog = {"cases": [], "components": [{"id": "diagnostics"}]}
        args = performance.parser().parse_args([
            "register", "--name", "fixture.scan", "--component", "diagnostics",
            "--description", "synthetic scan", "--", "printf", "literal $(no-shell) {scale}"])
        with patch_attrs(performance, ROOT=root, load_catalog=mock.Mock(return_value=catalog)):
            self.assertEqual(performance.register(args), 0)
        scenario = read_json(root / "performance/scenarios/fixture.scan.json")
        self.assertEqual(scenario["argv"], ["printf", "literal $(no-shell) {scale}"])
        self.assertEqual(performance.scenario_argv(scenario["argv"], 4)[1], "literal $(no-shell) 4")

    def test_fixtures_repeat_exactly_and_never_overwrite(self):
        temporary = temp_dir(self)
        destinations = [temporary / name for name in ("a", "b")]
        for path in destinations:
            performance.fixtures(argparse.Namespace(directory=str(path), scale=1))
        self.assertEqual((destinations[0] / "manifest.json").read_bytes(), (destinations[1] / "manifest.json").read_bytes())
        with self.assertRaises(FileExistsError):
            performance.fixtures(argparse.Namespace(directory=str(destinations[0]), scale=1))
