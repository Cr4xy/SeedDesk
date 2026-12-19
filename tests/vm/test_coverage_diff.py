#!/usr/bin/env python3

from __future__ import annotations

from contextlib import redirect_stderr, redirect_stdout
import io
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
SCRIPTS = ROOT / "scripts"
sys.path.insert(0, os.fspath(SCRIPTS))
import atomic_file  # noqa: E402
import coverage_diff  # noqa: E402
import feature_coverage  # noqa: E402


def _make_snapshot(language: str, files: dict[str, dict[str, object]]) -> dict[str, object]:
    return coverage_diff._build_snapshot(language, files)


def _write_json(path: Path, payload: object) -> Path:
    atomic_file.write_text(path, json.dumps(payload, indent=2, sort_keys=True) + "\n", encoding="utf-8")
    return path


class PathAndFilterTests(unittest.TestCase):
    def test_normalize_relative_path_handles_remapped_root_and_rejects_external(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            self.assertEqual(coverage_diff.normalize_relative_path("/seeddesk/src/lib.rs", root), "src/lib.rs")
            self.assertEqual(
                coverage_diff.normalize_relative_path(f"{root.as_posix()}/crates/core/src/clock.rs", root),
                "crates/core/src/clock.rs",
            )
            self.assertEqual(coverage_diff.normalize_relative_path("./src/input.rs", root), "src/input.rs")
            for rejected in (
                "/rustc/abcdef/library/core/src/lib.rs",
                f"{root.as_posix()}/.cargo/registry/src/foo.rs",
                "/seeddesk/third-party/dep/src/lib.rs",
                "/seeddesk/target/debug/build/out.rs",
                "/seeddesk/.artifacts/tmp/gen.rs",
                "../outside/src/lib.rs",
                "/etc/passwd",
            ):
                self.assertIsNone(coverage_diff.normalize_relative_path(rejected, root), rejected)

    def test_rust_test_file_filter_excludes_tests_but_preserves_production_hit_test(self) -> None:
        for test_path in (
            "tests/integration.rs",
            "crates/seeddesk-core/tests/clock_it.rs",
            "src/input_thread/devices_tests.rs",
            "crates/seeddesk-desktop/src/tests.rs",
            "crates/seeddesk-render/src/test_support.rs",
            "crates/apps/seeddesk-app-file-browser/src/test_helpers.rs",
            "benches/bench_draw.rs",
        ):
            self.assertTrue(coverage_diff.is_rust_test_file(test_path), test_path)

        for prod_path in (
            "src/lib.rs",
            "src/test_clock.rs",
            "crates/seeddesk-mutator/src/ui/transcript/hit_test.rs",
            "crates/seeddesk-mutator-test-jobs/src/lib.rs",
        ):
            self.assertFalse(coverage_diff.is_rust_test_file(prod_path), prod_path)

    def test_python_test_file_filter_excludes_tests_but_preserves_scripts_test_tools(self) -> None:
        for test_path in (
            "tests/vm/test_coverage_diff.py",
            "tools/fresh-install/test_ubuntu.py",
            "pkg/module_test.py",
            "pkg/module_tests.py",
            "pkg/tests.py",
            "pkg/conftest.py",
        ):
            self.assertTrue(coverage_diff.is_python_test_file(test_path), test_path)

        for prod_path in (
            "scripts/coverage_diff.py",
            "scripts/test_jobs.py",
            "scripts/test_job_gate.py",
            "scripts/test_job_coverage.py",
            "tests/vm/vm_acceptance/scenario.py",
        ):
            self.assertFalse(coverage_diff.is_python_test_file(prod_path), prod_path)


class RustCfgTestScannerTests(unittest.TestCase):
    def test_cfg_test_scanner_handles_literals_comments_lifetimes_and_stacked_attrs(self) -> None:
        source = "\n".join([
            "pub fn prod_before<'a>(s: &'a str) -> usize {",
            "    s.len()",
            "}",
            "",
            "#[cfg(not(test))]",
            "pub fn prod_not_test() -> i32 { 1 }",
            "",
            "#[cfg(any(test, feature = \"harness\"))]",
            "pub fn prod_shared_feature() -> i32 { 2 }",
            "",
            "#[cfg(test)]",
            "use std::collections::HashMap;",
            "",
            "#[cfg(all(feature = \"extra\", test))]",
            "#[allow(dead_code)]",
            "mod tests {",
            "    fn helper<'static_like>() -> &'static str {",
            "        let _a = \"not closing }\";",
            "        let _b = r#\"raw \" } \"#;",
            "        let _c = '}';",
            "        // comment }",
            "        /* nested /* } */ still comment } */",
            "        \"ok\"",
            "    }",
            "}",
            "",
            "pub fn prod_after() -> i32 { 3 }",
        ])
        ranges = coverage_diff.find_cfg_test_line_ranges(source)
        self.assertEqual(ranges, [(11, 12), (14, 25)])

    def test_cfg_test_scanner_handles_inner_attribute_at_file_and_module_scope(self) -> None:
        file_level = "#![cfg(test)]\npub fn only_for_tests() {\n    let _ = 1;\n}\n"
        self.assertEqual(coverage_diff.find_cfg_test_line_ranges(file_level), [(1, 5)])

        mod_level = "\n".join([
            "pub fn prod() {}",
            "mod inner {",
            "    #![cfg(test)]",
            "    fn t() { let _ = 1; }",
            "}",
            "pub fn prod_two() {}",
        ])
        self.assertEqual(coverage_diff.find_cfg_test_line_ranges(mod_level), [(3, 4)])


class LlvmCovParsingTests(unittest.TestCase):
    def test_parse_llvm_cov_export_filters_tests_cfg_test_and_coalesces_monomorphizations(self) -> None:
        prod_source = "\n".join([
            "pub fn compute(flag: bool) -> i32 {",
            "    if flag {",
            "        10",
            "    } else {",
            "        20",
            "    }",
            "}",
            "#[cfg(test)]",
            "mod tests {",
            "    #[test]",
            "    fn it_works() {",
            "        assert_eq!(super::compute(true), 10);",
            "    }",
            "}",
        ])
        payload = {
            "type": "llvm.coverage.json.export",
            "version": "2.0.1",
            "data": [{
                "files": [
                    {
                        "filename": "/seeddesk/src/math.rs",
                        "segments": [
                            [1, 36, 1, True, True, False],
                            [2, 13, 1, True, True, False],
                            [4, 6, 1, True, False, True],
                            [4, 12, 0, True, True, False],
                            [6, 6, 1, True, False, False],
                            [7, 2, 0, False, False, False],
                            [11, 20, 1, True, True, False],
                            [13, 6, 0, False, False, False],
                        ],
                    },
                    {
                        "filename": "/seeddesk/src/math_tests.rs",
                        "segments": [[1, 1, 1, True, True, False], [2, 1, 0, False, False, False]],
                    },
                    {
                        "filename": "/seeddesk/tests/integration.rs",
                        "segments": [[1, 1, 1, True, True, False]],
                    },
                ],
                "functions": [
                    {
                        "name": "compute_mono_a",
                        "filenames": ["/seeddesk/src/math.rs"],
                        "regions": [
                            [1, 36, 7, 2, 0, 0, 0, 0],
                            [2, 13, 4, 6, 0, 0, 0, 0],
                            [4, 12, 6, 6, 0, 0, 0, 0],
                            [1, 1, 2, 1, 9, 0, 0, 1],  # non-code region ignored
                        ],
                    },
                    {
                        "name": "compute_mono_b",
                        "filenames": ["/seeddesk/src/math.rs", "/seeddesk/src/tests.rs"],
                        "regions": [
                            [1, 36, 7, 2, 3, 0, 0, 0],   # coalesced to covered
                            [2, 13, 4, 6, 3, 0, 0, 0],   # coalesced to covered
                            [11, 20, 13, 6, 1, 0, 0, 0], # inside #[cfg(test)] -> excluded
                            [1, 1, 5, 2, 1, 1, 0, 0],    # src/tests.rs -> excluded
                        ],
                    },
                ],
            }],
        }
        snapshot = coverage_diff.parse_llvm_cov_export(payload, source_texts={"src/math.rs": prod_source})
        self.assertEqual(list(snapshot["files"]), ["src/math.rs"])
        entry = snapshot["files"]["src/math.rs"]
        self.assertEqual(entry["covered_lines"], [1, 2, 3, 4, 7])
        self.assertEqual(entry["uncovered_lines"], [5, 6])
        self.assertEqual(entry["total_lines"], 7)
        self.assertEqual(entry["covered_region_count"], 2)
        self.assertEqual(entry["total_regions"], 3)
        self.assertEqual(entry["covered_regions"], [[1, 36, 7, 2], [2, 13, 4, 6]])

    def test_parse_llvm_cov_export_supports_functions_only_summary_only_and_module_prefix(self) -> None:
        # Functions-only fallback uses innermost region precedence so uncovered branches stay uncovered.
        functions_only = {
            "type": "llvm.coverage.json.export",
            "version": "3.0.0",
            "data": [{
                "functions": [{
                    "name": "f",
                    "filenames": ["/seeddesk/src/foo/bar.rs", "/seeddesk/src/foobar.rs"],
                    "regions": [
                        [10, 1, 20, 2, 1, 0, 0, 0],
                        [14, 5, 16, 6, 0, 0, 0, 0],
                        [1, 1, 5, 2, 1, 1, 0, 0],
                    ],
                }],
            }],
        }
        snap = coverage_diff.parse_llvm_cov_export(functions_only, module_prefixes=("src/foo",))
        self.assertEqual(list(snap["files"]), ["src/foo/bar.rs"])
        self.assertEqual(snap["files"]["src/foo/bar.rs"]["uncovered_lines"], [14, 15, 16])
        self.assertNotIn(15, snap["files"]["src/foo/bar.rs"]["covered_lines"])

        summary_only = {
            "type": "llvm.coverage.json.export",
            "version": "2.0.1",
            "data": [{
                "files": [{
                    "filename": "/seeddesk/src/app.rs",
                    "summary": {
                        "lines": {"count": 10, "covered": 8},
                        "regions": {"count": 12, "covered": 9},
                    },
                }],
            }],
        }
        sum_snap = coverage_diff.parse_llvm_cov_export(summary_only)
        self.assertEqual(sum_snap["files"]["src/app.rs"]["covered_line_count"], 8)
        self.assertEqual(sum_snap["files"]["src/app.rs"]["covered_region_count"], 9)

    def test_parse_llvm_cov_export_rejects_invalid_payloads(self) -> None:
        for bad in (
            {"type": "other", "version": "2.0.1", "data": [{}]},
            {"type": "llvm.coverage.json.export", "version": "1.0.0", "data": [{}]},
            {"type": "llvm.coverage.json.export", "version": "nope", "data": [{}]},
            {"type": "llvm.coverage.json.export", "version": "2.0.1", "data": []},
        ):
            with self.assertRaises(coverage_diff.CoverageDiffError):
                coverage_diff.parse_llvm_cov_export(bad)


class DiffAndCliTests(unittest.TestCase):
    def test_diff_passes_on_equal_or_improved_coverage_and_fails_on_drop(self) -> None:
        base = _make_snapshot("rust", {
            "src/a.rs": {
                "covered_lines": [10, 11, 12, 15],
                "uncovered_lines": [20],
                "covered_line_count": 4,
                "total_lines": 5,
                "covered_regions": [[10, 1, 12, 2], [15, 1, 15, 10]],
                "covered_region_count": 2,
                "total_regions": 3,
            },
        })
        improved = _make_snapshot("rust", {
            "src/a.rs": {
                "covered_lines": [10, 11, 12, 15, 20],
                "uncovered_lines": [],
                "covered_line_count": 5,
                "total_lines": 5,
                "covered_regions": [[10, 1, 12, 2], [15, 1, 15, 10], [20, 1, 20, 5]],
                "covered_region_count": 3,
                "total_regions": 3,
            },
        })
        self.assertTrue(coverage_diff.diff_snapshots(base, improved)["passed"])

        regressed = _make_snapshot("rust", {
            "src/a.rs": {
                "covered_lines": [10],
                "uncovered_lines": [11, 12, 15, 20],
                "covered_line_count": 1,
                "total_lines": 5,
                "covered_regions": [[10, 1, 12, 2]],
                "covered_region_count": 1,
                "total_regions": 3,
            },
        })
        report = coverage_diff.diff_snapshots(base, regressed)
        self.assertFalse(report["passed"])
        self.assertEqual(report["unintended_line_drops"], 3)
        self.assertEqual(report["unintended_region_drops"], 1)
        row = report["regressions"][0]
        self.assertEqual(row["file"], "src/a.rs")
        self.assertEqual(row["newly_uncovered_lines"], [11, 12, 15])
        self.assertEqual(row["newly_uncovered_line_ranges"], ["11-12", "15"])
        self.assertEqual(row["newly_uncovered_regions"], [[15, 1, 15, 10]])
        text = coverage_diff.render_diff_report(report)
        self.assertIn("FAIL", text)
        self.assertIn("src/a.rs", text)
        self.assertIn("11-12, 15", text)

        # --max-region-drop 1 tolerates 1 region drop when --max-line-drop is unset.
        self.assertTrue(coverage_diff.diff_snapshots(base, regressed, max_region_drop=1)["passed"])
        # Explicit --max-line-drop 2 rejects 3 dropped lines even when region drop is within threshold.
        self.assertFalse(coverage_diff.diff_snapshots(base, regressed, max_region_drop=1, max_line_drop=2)["passed"])

    def test_diff_detects_missing_file_coverage_shift_and_allow_drop_patterns(self) -> None:
        base = _make_snapshot("python", {
            "scripts/alpha.py": {"covered_lines": [1, 2, 3], "uncovered_lines": [], "covered_line_count": 3, "total_lines": 3},
            "scripts/legacy/old.py": {"covered_lines": [5, 6], "uncovered_lines": [], "covered_line_count": 2, "total_lines": 2},
        })
        # alpha.py shifted from line 2 to line 4 (same total count, line 2 lost); old.py vanished entirely.
        cand = _make_snapshot("python", {
            "scripts/alpha.py": {"covered_lines": [1, 3, 4], "uncovered_lines": [2], "covered_line_count": 3, "total_lines": 4},
        })
        report = coverage_diff.diff_snapshots(base, cand)
        self.assertFalse(report["passed"])
        self.assertEqual(report["unintended_line_drops"], 3)
        by_file = {r["file"]: r for r in report["regressions"]}
        self.assertEqual(by_file["scripts/alpha.py"]["newly_uncovered_lines"], [2])
        self.assertEqual(by_file["scripts/legacy/old.py"]["newly_uncovered_lines"], [5, 6])

        partial = coverage_diff.diff_snapshots(base, cand, allow_drop_files=("scripts/legacy/*.py",))
        self.assertFalse(partial["passed"])
        self.assertEqual(partial["unintended_line_drops"], 1)

        allowed = coverage_diff.diff_snapshots(
            base, cand, allow_drop_files=("scripts/legacy/*.py", "./scripts/alpha.py")
        )
        self.assertTrue(allowed["passed"])
        self.assertEqual(allowed["unintended_line_drops"], 0)
        self.assertIn("[allowed]", coverage_diff.render_diff_report(allowed))

    def test_cli_diff_exit_codes_and_json_output(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            base_path = _write_json(root / "base.json", _make_snapshot("python", {
                "scripts/tool.py": {"covered_lines": [1, 2, 3], "uncovered_lines": [], "covered_line_count": 3, "total_lines": 3},
            }))
            same_path = _write_json(root / "same.json", _make_snapshot("python", {
                "scripts/tool.py": {"covered_lines": [1, 2, 3], "uncovered_lines": [], "covered_line_count": 3, "total_lines": 3},
            }))
            drop_path = _write_json(root / "drop.json", _make_snapshot("python", {
                "scripts/tool.py": {"covered_lines": [1], "uncovered_lines": [2, 3], "covered_line_count": 1, "total_lines": 3},
            }))

            buf = io.StringIO()
            with redirect_stdout(buf):
                self.assertEqual(coverage_diff.main(["diff", str(base_path), str(same_path)]), 0)
            self.assertIn("PASS", buf.getvalue())

            buf = io.StringIO()
            with redirect_stdout(buf):
                self.assertEqual(coverage_diff.main(["diff", str(base_path), str(drop_path), "--json"]), 1)
            parsed = json.loads(buf.getvalue())
            self.assertFalse(parsed["passed"])
            self.assertEqual(parsed["regressions"][0]["newly_uncovered_line_ranges"], ["2-3"])

            buf = io.StringIO()
            with redirect_stdout(buf):
                self.assertEqual(
                    coverage_diff.main(["diff", str(base_path), str(drop_path), "--allow-drop-file", "scripts/tool.py"]),
                    0,
                )

            err = io.StringIO()
            with redirect_stderr(err):
                self.assertEqual(coverage_diff.main(["diff", str(base_path), str(root / "missing.json")]), 2)
                self.assertEqual(coverage_diff.main(["diff", str(base_path), str(same_path), "--max-region-drop", "-1"]), 2)


class CaptureWorkflowTests(unittest.TestCase):
    def test_capture_python_end_to_end_and_diff_detects_removed_branch_test(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            pkg = root / "pkg"
            tests_dir = root / "tests"
            pkg.mkdir()
            tests_dir.mkdir()
            atomic_file.write_text(
                pkg / "sample_mod.py",
                "\n".join([
                    "def classify(value: int) -> str:",
                    "    if value > 0:",
                    "        return 'pos'",
                    "    if value < 0:",
                    "        return 'neg'",
                    "    return 'zero'",
                ]) + "\n",
                encoding="utf-8",
            )
            atomic_file.write_text(
                tests_dir / "test_sample_mod.py",
                "\n".join([
                    "import unittest",
                    "from pkg import sample_mod",
                    "class SampleTests(unittest.TestCase):",
                    "    def test_positive(self):",
                    "        self.assertEqual(sample_mod.classify(1), 'pos')",
                    "    def test_negative(self):",
                    "        self.assertEqual(sample_mod.classify(-1), 'neg')",
                ]) + "\n",
                encoding="utf-8",
            )
            base_out = root / "base.json"
            cand_out = root / "cand.json"
            try:
                with redirect_stdout(io.StringIO()), redirect_stderr(io.StringIO()):
                    rc_base = coverage_diff.main([
                        "capture-python", "--root", str(root), "--out", str(base_out),
                        "--source", "pkg", "--", "tests/test_sample_mod.py",
                    ])
                    self.assertEqual(rc_base, 0)
                    # Second capture in the same process verifies sys.monitoring restart_events().
                    rc_cand = coverage_diff.main([
                        "capture-python", "--root", str(root), "--out", str(cand_out),
                        "--source", "pkg", "--", "tests.test_sample_mod.SampleTests.test_positive",
                    ])
                    self.assertEqual(rc_cand, 0)

                base_snap = json.loads(base_out.read_text(encoding="utf-8"))
                cand_snap = json.loads(cand_out.read_text(encoding="utf-8"))
                self.assertEqual(list(base_snap["files"]), ["pkg/sample_mod.py"])
                self.assertIn(5, base_snap["files"]["pkg/sample_mod.py"]["covered_lines"])
                self.assertNotIn(5, cand_snap["files"]["pkg/sample_mod.py"]["covered_lines"])

                report = coverage_diff.diff_snapshots(base_snap, cand_snap)
                self.assertFalse(report["passed"])
                self.assertIn(5, report["regressions"][0]["newly_uncovered_lines"])
            finally:
                for mod_name in ("pkg", "pkg.sample_mod", "test_sample_mod", "tests", "tests.test_sample_mod"):
                    sys.modules.pop(mod_name, None)

    def test_capture_rust_orchestration_uses_cargo_sh_clears_build_profraw_and_exports(self) -> None:
        with tempfile.TemporaryDirectory() as tmp:
            root = Path(tmp)
            (root / "scripts").mkdir()
            (root / "src").mkdir()
            atomic_file.write_text(root / "src/prod.rs", "pub fn f() -> i32 { 1 }\n", encoding="utf-8")
            fake_tools = feature_coverage.CoverageTools(
                profdata=root / "llvm-profdata", cov=root / "llvm-cov",
            )
            recorded_commands: list[list[str]] = []
            compile_commands: list[list[str]] = []

            def fake_compile(command: list[str], cwd: Path, target_dir: Path) -> tuple[int, list[Path]]:
                compile_commands.append(command)
                raw_dir = Path(command[command.index("--rust-coverage-profile-dir") + 1])
                atomic_file.write_text(raw_dir / "build-script-1.profraw", "stale", encoding="utf-8")
                fake_bin = target_dir / "debug" / "deps" / "prod_bin"
                fake_bin.parent.mkdir(parents=True, exist_ok=True)
                atomic_file.write_text(fake_bin, "bin", encoding="utf-8")
                return 0, [fake_bin]

            def fake_run(command: list[str], cwd: Path, *, stdout: object = None) -> int:
                recorded_commands.append(command)
                if command[0].endswith("scripts/cargo.sh"):
                    raw_dir = Path(command[command.index("--rust-coverage-profile-dir") + 1])
                    # Stale build-script profile must have been removed before test run.
                    self.assertFalse((raw_dir / "build-script-1.profraw").exists())
                    atomic_file.write_text(raw_dir / "test-2.profraw", "raw", encoding="utf-8")
                elif command[0].endswith("llvm-cov"):
                    export_payload = {
                        "type": "llvm.coverage.json.export",
                        "version": "2.0.1",
                        "data": [{
                            "functions": [{
                                "name": "f",
                                "filenames": ["/seeddesk/src/prod.rs"],
                                "regions": [[1, 1, 1, 23, 2, 0, 0, 0]],
                            }],
                        }],
                    }
                    assert stdout is not None
                    stdout.write(json.dumps(export_payload).encode("utf-8"))
                return 0

            out_path = root / "rust-snap.json"
            with (
                mock.patch.object(feature_coverage, "probe_coverage_tools", return_value=({"status": "supported"}, fake_tools)),
                mock.patch.object(coverage_diff, "_compile_rust_objects", side_effect=fake_compile),
                mock.patch.object(coverage_diff, "_run_group", side_effect=fake_run),
                redirect_stdout(io.StringIO()),
            ):
                rc = coverage_diff.main([
                    "capture-rust", "--root", str(root), "--out", str(out_path),
                    "--package", "seeddesk-wait", "--", "--lib", "--", "my_filter",
                ])
            self.assertEqual(rc, 0)
            self.assertEqual(len(compile_commands), 1)
            # Libtest filter after -- is stripped during --no-run compilation and preserved during execution.
            self.assertNotIn("my_filter", compile_commands[0])
            self.assertIn("--no-run", compile_commands[0])
            self.assertIn("my_filter", recorded_commands[0])
            self.assertIn("--rust-coverage-profile-dir", recorded_commands[0])
            snap = json.loads(out_path.read_text(encoding="utf-8"))
            self.assertEqual(snap["language"], "rust")
            self.assertEqual(snap["files"]["src/prod.rs"]["covered_lines"], [1])
            self.assertEqual(snap["files"]["src/prod.rs"]["covered_region_count"], 1)


if __name__ == "__main__":
    unittest.main()
