#!/usr/bin/env python3
"""Contracts for the opt-in Rust feature-matrix coverage diagnostic."""

from __future__ import annotations

from gate_script_fixture import copy_gate_scripts
from pool_host_stand_in import own_admission

from contextlib import redirect_stdout
import io
import json
import os
from pathlib import Path
import shlex
import subprocess
import sys
import tempfile
import tomllib
import unittest
from unittest import mock


ROOT = Path(__file__).resolve().parents[2]
SCRIPTS = ROOT / "scripts"
sys.path.insert(0, os.fspath(SCRIPTS))
import rust_formatting  # noqa: E402
import test_job_model  # noqa: E402
from feature_coverage import (  # noqa: E402
    CompiledBinaries,
    CoverageError,
    CoverageSnapshot,
    CoverageTools,
    MATRIX_SPECS,
    MatrixSpec,
    Region,
    SourceIdentity,
    _compile_test_binaries,
    _initial_report,
    _merge_and_export,
    _source_group,
    _raw_profile_binary_signature_count,
    build_comparisons,
    collect_matrix,
    compare_snapshots,
    locate_sources,
    parse_coverage_export,
    repository_sources,
    render_summary,
)
import atomic_file


def job_commands() -> dict[str, str]:

    document = test_job_model.definitions_document(ROOT)
    return {job["id"]: job["command"] for job in document["jobs"]}


def selected_packages(arguments: list[str]) -> set[str]:
    return {arguments[index + 1] for index, argument in enumerate(arguments[:-1]) if argument == "-p"}


def invocation(command: str, *, package: str = "seeddesk") -> list[str]:
    """Unique `cargo test` `--invocation=` selection for the matrix package; keep separate from
    dependency-test selections so their feature flags cannot satisfy it.
    """

    selections = [shlex.split(argument.removeprefix("--invocation="))
                  for argument in shlex.split(command)
                  if argument.startswith("--invocation=")]
    matching = [selection for selection in selections if package in selected_packages(selection)]
    if len(matching) != 1:
        raise ValueError(f"expected one test invocation selecting {package!r}, found {len(matching)}")
    return matching[0]


def _build_command(selections: tuple[str, ...]) -> str:
    return "python3 scripts/test_job_rust.py build " + " ".join(
        shlex.quote(f"--invocation={selection}") for selection in selections
    )


def _export_payload(version: str, functions: list[dict]) -> dict:
    return {"type": "llvm.coverage.json.export", "version": version, "data": [{"functions": functions}]}


def _write_files(root: Path, files: dict[str, str]) -> None:
    for relative, text in files.items():
        target = root / relative
        target.parent.mkdir(parents=True, exist_ok=True)
        atomic_file.write_text(target, text, encoding="utf-8")


class FeatureCoverageMatrixTests(unittest.TestCase):
    def test_desktop_domains_remain_in_both_coverage_matrices(self) -> None:
        for spec in MATRIX_SPECS:
            if spec.family == "desktop":
                self.assertEqual(spec.packages, rust_formatting.DESKTOP_PACKAGES)
        for package in rust_formatting.DESKTOP_PACKAGES:
            self.assertEqual(_source_group(f"crates/{package}/src/lib.rs"), "desktop")

    def test_matrix_selects_its_package_from_a_multi_invocation_build(self) -> None:
        primary = "-p seeddesk -p seeddesk-ui --all-targets --all-features"
        auxiliary = "-p seeddesk-helper --lib"
        for selections in ((primary, auxiliary), (auxiliary, primary)):
            with self.subTest(selections=selections):
                self.assertEqual(invocation(_build_command(selections)), shlex.split(primary))

    def test_matrix_rejects_a_missing_or_ambiguous_package_selection(self) -> None:
        for selections in (
            ("-p seeddesk-helper --lib",),
            ("-p seeddesk --all-features", "-p seeddesk --no-default-features"),
        ):
            with self.subTest(selections=selections):
                with self.assertRaisesRegex(ValueError, "expected one test invocation"):
                    invocation(_build_command(selections))

    def test_a_shared_crate_without_a_lane_is_checked_and_measured_with_the_root_package(
        self,
    ) -> None:
        # Workspace crates omitted from job definitions silently skip fmt, lint, and test;
        # `seeddesk-wait` has no package of its own, so this pins it to the root package's jobs.
        shared = "seeddesk-wait"
        commands = job_commands()
        # Formatting covers more of the workspace (defined by `rust_formatting`) than lint/test jobs
        # do, while `seeddesk-wait` must appear in every one of those jobs.
        checked = {"seeddesk", "seeddesk-ui", "seeddesk-appearance", "seeddesk-text", "seeddesk-interaction", "seeddesk-accessibility", shared, "seeddesk-gpu", "seeddesk-scene", "seeddesk-render", "seeddesk-renderer", "seeddesk-test-seal", "seeddesk-atomic-file", "seeddesk-wait", "seeddesk-sound", "seeddesk-asset-repositories"}
        formatted = {package for identifier, command in commands.items() if identifier.startswith("fmt-")
                     for package in selected_packages(shlex.split(command))}
        linted = {package for identifier, command in commands.items() if identifier.startswith("clippy-")
                  for package in selected_packages(shlex.split(command))}
        self.assertLessEqual(set(rust_formatting.ROOT_WORKSPACE_PACKAGES), formatted)
        self.assertLessEqual(checked, linted)
        for configuration in ("all-features", "no-default-features"):
            selected = selected_packages(invocation(commands[f"build-rust-root-{configuration}"]))
            self.assertEqual(selected, checked, f"root {configuration} Rust tests select {selected}")
        self.assertIn(shared, formatted, "no job formats the shared crate")
        self.assertIn(shared, linted, "no job lints the shared crate")

        root_matrices = [spec for spec in MATRIX_SPECS if spec.family == "root"]
        self.assertEqual(
            {spec.configuration for spec in root_matrices},
            set(_initial_report("revision", False, "fingerprint")["matrices"]["root"]),
        )
        for spec in root_matrices:
            self.assertIn(shared, spec.packages)

        # What is measured has to be attributed, or the crate's regions fall
        # out of every report as sources nobody owns.
        self.assertEqual(
            _source_group(f"crates/{shared}/src/lib.rs"), "root"
        )
        self.assertEqual(_source_group("crates/seeddesk-ui/src/lib.rs"), "shared_ui")
        for owner in ("appearance", "text", "interaction", "accessibility"):
            self.assertEqual(_source_group(f"crates/seeddesk-{owner}/src/lib.rs"), "shared_ui")
        self.assertEqual(_source_group("src/lib.rs"), "root")
        self.assertEqual(_source_group("crates/seeddesk-sound/src/lib.rs"), "root")
        # The code the root split moved out of `src/` is measured as it was
        # before, by whichever matrix's tests reach it.
        self.assertEqual(_source_group("crates/seeddesk-core/src/clock.rs"), "root")
        self.assertEqual(
            _source_group("crates/seeddesk-protocol-clients/src/shell.rs"), "root"
        )
        self.assertIsNone(_source_group("apps/star-chart/src/main.rs"))

    def test_matrix_commands_match_the_gate_feature_configurations(
        self,
    ) -> None:
        # Each coverage matrix measures its exact first-party packages and features in release mode
        # matching the gate, using `--tests` so non-test bin executables compile for integration
        # tests while `test = false` helper binaries stay out of `rust_test_runtime.py`.
        commands = job_commands()
        for spec in MATRIX_SPECS:
            with self.subTest(matrix=spec.key):
                self.assertIn("--tests", spec.cargo_arguments)
                self.assertIn("--release", spec.cargo_arguments)
                selections = [invocation(commands[f"build-rust-{spec.key}"], package=spec.packages[0])]
                if spec.family == "desktop":
                    configuration = spec.configuration.replace("_", "-")
                    selections.append(invocation(
                        commands[f"build-rust-desktop-libraries-{configuration}"],
                        package=spec.packages[1],
                    ))
                self.assertEqual(set().union(*(selected_packages(s) for s in selections)),
                                 set(spec.packages))
                for selection in selections:
                    self.assertIn(spec.feature_option, selection)
                    self.assertIn("--all-targets", selection)

    def test_zero_test_helper_bins_disable_unit_test_harnesses(self) -> None:
        def manifest_bins(relative: str) -> dict[str, dict]:
            return {
                entry["name"]: entry
                for entry in tomllib.loads((ROOT / relative).read_text(encoding="utf-8")).get("bin", [])
            }

        root_bins = manifest_bins("Cargo.toml")
        desktop_bins = manifest_bins("crates/seeddesk-desktop/Cargo.toml")
        mutator_bins = manifest_bins("crates/seeddesk-mutator/Cargo.toml")
        self.assertIs(root_bins["seeddesk_vm_shutdown_probe"].get("test"), False)
        self.assertIsNot(root_bins["seeddesk_vm_wayland_probe"].get("test"), False)
        self.assertIs(desktop_bins["seeddesk-session-bus-holder"].get("test"), False)
        self.assertIs(mutator_bins["seeddesk_vm_mutator_seed"].get("test"), False)

    def test_make_target_is_diagnostic_only(self) -> None:
        makefile = (ROOT / "scripts/account.mk").read_text(encoding="utf-8")
        self.assertIn("\ntest-feature-coverage:\n", makefile)
        self.assertIn(
            '/usr/bin/python3 -I scripts/feature_coverage.py run --root "$(CURDIR)"',
            makefile,
        )
        for path in (SCRIPTS / "build.sh", SCRIPTS / "test-all.sh"):
            self.assertNotIn(
                "test-feature-coverage", path.read_text(encoding="utf-8")
            )

    def test_documentation_names_prerequisites_privacy_and_fail_closed_interpretation(
        self,
    ) -> None:
        documentation = " ".join(
            (ROOT / "docs/agents/reference/TESTING.md").read_text(encoding="utf-8").split()
        )
        for expected in (
            "make test-feature-coverage",
            "llvm-tools",
            "Instrumentation common/exclusive",
            "Coverage common/exclusive",
            "Partial coverage",
            "never reported as equivalence",
            "contains no source text, source paths, function",
            "does not run from `make test-all` or",
            "does not independently authorize",
        ):
            self.assertIn(expected, documentation)


class FeatureCoverageProjectionTests(unittest.TestCase):
    def setUp(self) -> None:
        self.root_source = SourceIdentity("a" * 64, "root", "src/lib.rs")
        self.desktop_source = SourceIdentity(
            "b" * 64,
            "desktop",
            "crates/seeddesk-desktop/src/main.rs",
        )
        self.sources = {
            self.root_source.relative_path: self.root_source,
            self.desktop_source.relative_path: self.desktop_source,
        }

    def test_llvm_export_is_reduced_to_stable_content_free_code_regions(self) -> None:
        payload = _export_payload("2.0.1", [{
            "name": "must-not-survive",
            "filenames": ["/seeddesk/src/lib.rs", "/outside/person-created.rs"],
            "regions": [
                [10, 2, 10, 9, 4, 0, 0, 0],
                [10, 2, 10, 9, 0, 0, 0, 0],
                [11, 1, 12, 2, 0, 0, 0, 0],
                [13, 1, 13, 3, 1, 0, 0, 3],
                [2, 1, 2, 5, 1, 1, 0, 0],
            ],
        }])

        snapshot = parse_coverage_export(payload, ROOT, self.sources)

        self.assertEqual(len(snapshot.regions), 2)
        self.assertEqual(sum(snapshot.regions.values()), 1)
        self.assertEqual(snapshot.statistics["coalesced_duplicate_regions"], 1)
        self.assertEqual(snapshot.statistics["ignored_non_code_regions"], 1)
        self.assertEqual(snapshot.statistics["ignored_non_seeddesk_regions"], 1)
        encoded = json.dumps({
            "regions": [
                {"source_id": region.source_id, "covered": covered}
                for region, covered in snapshot.regions.items()
            ],
            "statistics": snapshot.statistics,
        })
        self.assertNotIn("must-not-survive", encoded)
        self.assertNotIn("src/lib.rs", encoded)
        self.assertNotIn("person-created", encoded)

    def test_current_llvm_export_major_keeps_the_validated_region_shape(self) -> None:
        payload = _export_payload("3.1.0", [{
            "filenames": ["/seeddesk/src/lib.rs"],
            "regions": [[1, 1, 1, 5, 1, 0, 0, 0]],
        }])

        snapshot = parse_coverage_export(payload, ROOT, self.sources)

        self.assertEqual(snapshot.export_format_version, "3.1.0")
        self.assertEqual(len(snapshot.regions), 1)
        self.assertEqual(sum(snapshot.regions.values()), 1)

    def test_an_unreviewed_future_llvm_export_major_fails_closed(self) -> None:
        with self.assertRaisesRegex(CoverageError, "coverage_export_version_unsupported"):
            parse_coverage_export(_export_payload("4.0.0", []), ROOT, self.sources)

    def test_comparison_separates_compilation_and_execution_exclusivity(self) -> None:
        common = Region("a" * 64, "root", 1, 1, 1, 5)
        dynamically_all_only = Region("a" * 64, "root", 2, 1, 2, 5)
        instrumented_all_only = Region("a" * 64, "root", 3, 1, 3, 5)
        instrumented_no_default_only = Region("b" * 64, "desktop", 4, 1, 4, 5)
        all_features = CoverageSnapshot(
            {
                common: True,
                dynamically_all_only: True,
                instrumented_all_only: False,
            },
            "2.0.1",
            {},
        )
        no_default = CoverageSnapshot(
            {
                common: True,
                dynamically_all_only: False,
                instrumented_no_default_only: True,
            },
            "2.0.1",
            {},
        )

        comparison = compare_snapshots(all_features, no_default)

        self.assertEqual(comparison["status"], "complete")
        self.assertEqual(comparison["equivalence_conclusion"], "not_established")
        self.assertFalse(comparison["comparison_is_optimization_authority"])
        self.assertEqual(
            comparison["counts"],
            {
                "instrumented_in_both": 2,
                "instrumented_only_in_all_features": 1,
                "instrumented_only_in_no_default_features": 1,
                "covered_in_both": 1,
                "covered_only_in_all_features": 1,
                "covered_only_in_no_default_features": 1,
                "all_features_exclusive_because_other_was_not_instrumented": 0,
                "all_features_exclusive_because_other_was_uncovered": 1,
                "no_default_features_exclusive_because_other_was_not_instrumented": 1,
                "no_default_features_exclusive_because_other_was_uncovered": 0,
                "uncovered_in_both": 0,
            },
        )
        states = {
            row["region_id"]: (
                row["instrumentation_classification"],
                row["coverage_classification"],
            )
            for row in comparison["regions"]
        }
        self.assertEqual(
            states[dynamically_all_only.region_id], ("common", "all_features_only")
        )
        self.assertEqual(
            states[instrumented_no_default_only.region_id],
            ("no_default_features_only", "no_default_features_only"),
        )
        report = _initial_report("c" * 40, False, "d" * 64)
        report["status"] = "complete"
        report["toolchain"] = {"status": "supported"}
        matrices = report["matrices"]
        assert isinstance(matrices, dict)
        for family in ("root", "desktop"):
            family_result = matrices[family]
            assert isinstance(family_result, dict)
            for result in family_result.values():
                assert isinstance(result, dict)
                result["status"] = "complete"
        report["comparisons"] = {
            "root": comparison,
            "desktop": comparison,
        }
        summary = render_summary(report)
        self.assertIn("common covered regions: 1", summary)
        self.assertIn(
            "configuration-exclusive covered regions: all features 1; "
            "no default features 1",
            summary,
        )
        self.assertIn(
            "configuration-exclusive instrumented regions: all features 1; "
            "no default features 1",
            summary,
        )

    def test_missing_tools_and_partial_matrices_never_read_as_equivalence(self) -> None:
        report = _initial_report("c" * 40, False, "d" * 64)
        report["status"] = "unsupported"
        report["toolchain"] = {
            "status": "llvm_tools_component_missing",
            "required_component": "llvm-tools",
        }
        summary = render_summary(report)
        self.assertIn("No feature-equivalence conclusion is available", summary)
        self.assertIn("rustup component add llvm-tools --toolchain", summary)

        report["toolchain"] = {"status": "supported"}
        report["status"] = "incomplete"
        report["comparisons"] = {
            family: {
                "status": "unavailable",
                "reason_codes": ["one_or_more_matrices_incomplete"],
                "equivalence_conclusion": "not_established",
            }
            for family in ("root", "desktop")
        }
        summary = render_summary(report)
        self.assertIn(
            "comparison unavailable: one_or_more_matrices_incomplete", summary
        )
        self.assertIn("not a feature-equivalence conclusion", summary)

    def test_partial_snapshots_are_never_compared(self) -> None:
        report = _initial_report("c" * 40, False, "d" * 64)
        matrices = report["matrices"]
        self.assertIsInstance(matrices, dict)
        assert isinstance(matrices, dict)
        for family in ("root", "desktop"):
            family_result = matrices[family]
            assert isinstance(family_result, dict)
            family_result["all_features"] = {"status": "complete"}
            family_result["no_default_features"] = {"status": "incomplete"}
        region = Region("a" * 64, "root", 1, 1, 1, 5)
        snapshot = CoverageSnapshot({region: True}, "2.0.1", {})
        snapshots = {
            (family, configuration): snapshot
            for family in ("root", "desktop")
            for configuration in ("all_features", "no_default_features")
        }

        comparisons = build_comparisons(matrices, snapshots, True)

        for comparison in comparisons.values():
            self.assertEqual(comparison["status"], "unavailable")
            self.assertEqual(
                comparison["reason_codes"], ["one_or_more_matrices_incomplete"]
            )
            self.assertEqual(
                comparison["equivalence_conclusion"], "not_established"
            )

    def test_source_ids_are_resolved_only_by_an_explicit_local_query(self) -> None:
        source_id = next(
            identity.source_id
            for identity in repository_sources(ROOT).values()
            if identity.relative_path == "src/lib.rs"
        )
        output = io.StringIO()
        with redirect_stdout(output):
            status = locate_sources(ROOT, [source_id[:16]])
        self.assertEqual(status, 0)
        self.assertEqual(output.getvalue(), f"{source_id}\tsrc/lib.rs\n")

    def test_collect_matrix_passes_non_test_bins_to_export_and_keeps_test_signature_check(
        self,
    ) -> None:
        spec = MatrixSpec("root", "all_features", ("seeddesk",), "--all-features")
        snapshot = CoverageSnapshot(
            {Region(self.root_source.source_id, "root", 1, 1, 1, 5): True},
            "3.1.0",
            {"accepted_regions": 1},
        )
        with tempfile.TemporaryDirectory() as temporary:
            work_parent = Path(temporary)
            tools = CoverageTools(
                work_parent / "llvm-profdata",
                work_parent / "llvm-cov",
            )
            test_a = work_parent / "deps/seeddesk-aaa"
            test_b = work_parent / "deps/controller_licenses-bbb"
            bin_spawned = work_parent / "release/seeddeskctl"
            bin_unspawned = work_parent / "release/seeddesk_vm_shutdown_probe"
            compiled = CompiledBinaries(
                test_binaries=[test_a, test_b],
                non_test_bins=[bin_spawned, bin_unspawned],
            )

            seen_objects: list[list[Path]] = []

            def fake_merge_and_export(_tools, _root, _work, _raw, objects, _sources):
                seen_objects.append(list(objects))
                return snapshot, [], {"profile_merge": 0, "coverage_export": 0}

            def write_profiles(parent: Path, names: tuple[str, ...]):
                def run_tests(_arguments, _root, *, stdout=None):
                    raw_dir = parent / spec.key / "raw"
                    for name in names:
                        atomic_file.write_bytes(raw_dir / name, b"raw")
                    return 0

                return run_tests

            with (
                mock.patch("feature_coverage._compile_test_binaries", return_value=(0, compiled)),
                mock.patch("feature_coverage._run_status", side_effect=write_profiles(work_parent, ("111-1.profraw",))),
                mock.patch("feature_coverage._merge_and_export", side_effect=fake_merge_and_export),
            ):
                incomplete, _ = collect_matrix(ROOT, work_parent, spec, tools, self.sources)

            self.assertEqual(incomplete["status"], "incomplete")
            self.assertEqual(incomplete["test_binary_count"], 2)
            self.assertIn("raw_profiles_fewer_than_test_binaries", incomplete["failure_codes"])
            self.assertIn("raw_profile_binary_signatures_incomplete", incomplete["failure_codes"])
            self.assertEqual(seen_objects[-1], [test_a, test_b, bin_spawned, bin_unspawned])

            complete_parent = work_parent / "complete"
            complete_parent.mkdir()
            with (
                mock.patch("feature_coverage._compile_test_binaries", return_value=(0, compiled)),
                mock.patch(
                    "feature_coverage._run_status",
                    side_effect=write_profiles(complete_parent, ("111-1.profraw", "222-2.profraw", "333-3.profraw")),
                ),
                mock.patch("feature_coverage._merge_and_export", side_effect=fake_merge_and_export),
            ):
                complete, got_snapshot = collect_matrix(ROOT, complete_parent, spec, tools, self.sources)

            self.assertEqual(complete["status"], "complete")
            self.assertEqual(complete["failure_codes"], [])
            self.assertEqual(complete["test_binary_count"], 2)
            self.assertEqual(complete["raw_profile_binary_signature_count"], 3)
            self.assertIs(got_snapshot, snapshot)
            self.assertEqual(seen_objects[-1], [test_a, test_b, bin_spawned, bin_unspawned])

            export_work = work_parent / "export-check"
            export_work.mkdir()
            raw_file = export_work / "111-1.profraw"
            atomic_file.write_bytes(raw_file, b"raw")
            commands: list[list[str]] = []
            export_bytes = json.dumps(_export_payload("3.1.0", [{
                "filenames": ["/seeddesk/src/lib.rs"],
                "regions": [[1, 1, 1, 5, 1, 0, 0, 0]],
            }])).encode("utf-8")

            def fake_tool_run(arguments, _root, *, stdout=None):
                commands.append(list(arguments))
                if arguments[0] == os.fspath(tools.profdata):
                    atomic_file.write_bytes(export_work / "merged.profdata", b"merged")
                    return 0
                assert stdout is not None
                stdout.write(export_bytes)
                return 0

            with mock.patch("feature_coverage._run_status", side_effect=fake_tool_run):
                exported_snapshot, export_failures, _ = _merge_and_export(
                    tools, ROOT, export_work, [raw_file], compiled.export_objects, self.sources
                )

            self.assertIsNotNone(exported_snapshot)
            self.assertEqual(export_failures, [])
            export_command = commands[1]
            self.assertIn("--check-binary-ids", export_command)
            self.assertIn(os.fspath(test_a), export_command)
            for extra in (test_b, bin_spawned, bin_unspawned):
                index = export_command.index(os.fspath(extra))
                self.assertEqual(export_command[index - 1], "--object")


class CargoCoverageBoundaryTests(unittest.TestCase):
    def setUp(self) -> None:
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name) / "checkout"
        (self.root / "scripts").mkdir(parents=True)
        subprocess.run(["git", "init", "-q", "-b", "main", self.root], check=True)
        copy_gate_scripts(self.root, "cargo.sh", stand_ins=("app_catalog.py",))
        # The fixture's test binary consumes no SeedDesk application registry.
        _write_files(self.root, {
            "scripts/app_catalog.py": "raise SystemExit(0)\n",
            "Cargo.toml": '[package]\nname = "coverage-fixture"\nversion = "0.1.0"\nedition = "2021"\n',
            "Cargo.lock": 'version = 4\n\n[[package]]\nname = "coverage-fixture"\nversion = "0.1.0"\n',
            "src/lib.rs": (
                "pub fn answer() -> u32 { 42 }\n"
                "#[cfg(test)]\nmod tests {\n"
                "    #[test]\n"
                "    fn answer_is_stable() { assert_eq!(super::answer(), 42); }\n"
                "}\n"
            ),
        })
        self.coverage_parent = self.root / ".artifacts/feature-coverage/run"
        self.raw = self.coverage_parent / "raw"
        self.raw.mkdir(parents=True)
        self.target = self.coverage_parent / "target"
        # The fixture's cargo runs inside a grant of a pool of the test's own,
        # as inside any admitted job, so it never asks the machine's pool,
        # which would wait for the disk a build is forecast below TMPDIR.
        admitted = self.enterContext(own_admission(Path(self.temporary.name)))
        self.enterContext(mock.patch.dict(os.environ, admitted(os.environ)))

    def command(self, cargo_command: str = "test") -> list[str]:
        return [
            os.fspath(self.root / "scripts/cargo.sh"),
            "--target-dir",
            os.fspath(self.target),
            "--rust-coverage-profile-dir",
            os.fspath(self.raw),
            cargo_command,
            "--release",
            "-p",
            "coverage-fixture",
            "--tests",
            "--no-default-features",
            "--locked",
        ]

    def run_cargo(self, command: list[str] | None = None) -> subprocess.CompletedProcess[str]:
        return subprocess.run(
            self.command() if command is None else command,
            cwd=self.root,
            stdout=subprocess.PIPE,
            stderr=subprocess.PIPE,
            text=True,
            check=False,
        )

    def test_the_fixtures_cargo_runs_inside_an_admission_of_the_tests_own(self) -> None:
        """Outside an admitted job, `scripts/cargo.sh` asks the machine's Test Worker Pool and hangs
        forever if `TMPDIR` has less than the 36 GiB forecast for a build; fixture cargo always runs
        inside the test's own pool grant.
        """

        own = os.path.abspath(self.temporary.name)
        real_run = subprocess.run

        def admitted_run(command, *arguments, **keywords):
            if command and os.fspath(command[0]).endswith("scripts/cargo.sh"):
                environment = keywords.get("env") or os.environ
                self.assertEqual(environment.get("SEEDDESK_SDSCHEDULER_PLACED"), "1",
                                 "the fixture's cargo would ask the machine's SDScheduler")
                self.assertEqual(environment.get("SEEDDESK_TEST_WORKER_CPUS"), "4")
                state_dir = environment.get("SEEDDESK_SDSCHEDULER_STATE_DIR", "")
                self.assertTrue(state_dir.startswith(own + os.sep),
                                f"the fixture's cargo runs under another scheduler state dir: {state_dir!r}")
            return real_run(command, *arguments, **keywords)

        with mock.patch.object(subprocess, "run", admitted_run):
            self.test_explicit_test_option_produces_raw_coverage_in_an_ignored_tree()

    def test_explicit_test_option_produces_raw_coverage_in_an_ignored_tree(
        self,
    ) -> None:
        completed = self.run_cargo()
        self.assertEqual(completed.returncode, 0, completed.stderr)
        profiles = list(self.raw.glob("*.profraw"))
        self.assertGreaterEqual(len(profiles), 1)
        self.assertTrue(all(path.is_file() and not path.is_symlink() for path in profiles))
        self.assertEqual(_raw_profile_binary_signature_count(profiles), 1)

    def test_compile_discovery_returns_the_instrumented_test_executable(self) -> None:
        self.target.mkdir()
        command = [*self.command(), "--no-run", "--message-format=json-render-diagnostics"]

        status, compiled = _compile_test_binaries(command, self.root, self.target)

        self.assertEqual(status, 0)
        self.assertEqual(len(compiled.test_binaries), 1)
        self.assertEqual(compiled.non_test_bins, [])
        self.assertEqual(compiled.export_objects, compiled.test_binaries)
        self.assertTrue(compiled.test_binaries[0].is_file())
        self.assertTrue(compiled.test_binaries[0].is_relative_to(self.target))

    def test_compile_discovery_includes_spawned_non_test_bins_and_skips_zero_test_helpers(
        self,
    ) -> None:
        _write_files(self.root, {
            "Cargo.toml": (
                '[package]\nname = "coverage-fixture"\nversion = "0.1.0"\nedition = "2021"\n\n'
                '[[bin]]\nname = "spawned-helper"\npath = "src/bin/spawned_helper.rs"\ntest = false\n\n'
                '[[bin]]\nname = "unspawned-helper"\npath = "src/bin/unspawned_helper.rs"\ntest = false\n'
            ),
            "src/bin/spawned_helper.rs": "fn main() { assert_eq!(coverage_fixture::answer(), 42); }\n",
            "src/bin/unspawned_helper.rs": "fn main() { assert_eq!(coverage_fixture::answer(), 42); }\n",
            "tests/spawn_helper.rs": (
                "use std::process::Command;\n"
                "#[test]\n"
                "fn spawns_compiled_helper_bin() {\n"
                '    let status = Command::new(env!("CARGO_BIN_EXE_spawned-helper"))\n'
                "        .status()\n"
                '        .expect("spawn helper");\n'
                "    assert!(status.success());\n"
                "}\n"
            ),
        })
        self.target.mkdir()
        compile_command = [*self.command(), "--no-run", "--message-format=json-render-diagnostics"]

        status, compiled = _compile_test_binaries(compile_command, self.root, self.target)

        self.assertEqual(status, 0)
        self.assertEqual(len(compiled.test_binaries), 2)
        self.assertEqual({path.name for path in compiled.non_test_bins}, {"spawned-helper", "unspawned-helper"})
        self.assertEqual(compiled.export_objects, [*compiled.test_binaries, *compiled.non_test_bins])

        completed = self.run_cargo()
        self.assertEqual(completed.returncode, 0, completed.stderr)
        profiles = list(self.raw.glob("*.profraw"))
        self.assertEqual(_raw_profile_binary_signature_count(profiles), len(compiled.test_binaries) + 1)

    def test_instrumentation_is_rejected_for_builds_and_external_output(self) -> None:
        build = self.run_cargo(self.command("build"))
        self.assertNotEqual(build.returncode, 0)
        self.assertIn("only to a standalone trusted root-workspace test", build.stderr)

        for flag, expected in (
            ("--rust-coverage-profile-dir", "must stay below"),
            ("--target-dir", "target directory must stay below"),
        ):
            with tempfile.TemporaryDirectory() as outside:
                external = self.command()
                external[external.index(flag) + 1] = outside
                refused = self.run_cargo(external)
            self.assertNotEqual(refused.returncode, 0)
            self.assertIn(expected, refused.stderr)
