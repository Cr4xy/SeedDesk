"""Release acceptance retains checks, production payloads and debug diagnostics."""
from __future__ import annotations

import os
from pathlib import Path
import re
import subprocess
import sys
import tempfile
import unittest

from test_dependency_security import fixture_run, real_cargo_bound, write_attempt_project

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
import cargo_disk_usage
import atomic_file


class ReleaseAcceptanceTests(unittest.TestCase):
    def test_real_wrapper_release_checks_and_explicit_debug_keep_their_semantics(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            write_attempt_project(root)
            subprocess.run(["git", "-C", str(root), "-c", "user.name=Fixture",
                            "-c", "user.email=fixture@example.invalid", "commit",
                            "--allow-empty", "-qm", "fixture"], check=True)
            # A vendored crate outside the workspace, as third-party/smithay
            # is SeedDesk's: a checked test leaves it the manifest's level.
            (root / "vendored/src").mkdir(parents=True)
            atomic_file.write_text(root / "vendored/Cargo.toml",
                                   '[package]\nname = "vendored"\nversion = "0.1.0"\n')
            atomic_file.write_text(root / "vendored/src/lib.rs", "pub fn value() -> u8 { 1 }\n")
            with (root / "Cargo.toml").open("a") as manifest:
                manifest.write('\n[dependencies]\nvendored = { path = "vendored" }\n'
                               '\n[workspace]\nexclude = ["vendored"]\n'
                               '\n[profile.release]\npanic="abort"\ndebug=1\nlto="thin"\ncodegen-units=1\n')
            with (root / "Cargo.lock").open("a") as lockfile:
                lockfile.write('dependencies = [\n "vendored",\n]\n\n'
                               '[[package]]\nname = "vendored"\nversion = "0.1.0"\n')
            (root / "src").mkdir(exist_ok=True)
            atomic_file.write_text(root / "src/main.rs", '''
fn main() { println!("{} {}", cfg!(debug_assertions), cfg!(panic = "abort")); }
#[test]
fn retains_assertions_overflow_and_unwinding() {
    assert!(cfg!(debug_assertions));
    assert!(cfg!(panic = "unwind"));
    assert!(std::panic::catch_unwind(|| debug_assert!(false)).is_err());
    assert!(std::panic::catch_unwind(|| std::hint::black_box(u8::MAX) + 1).is_err());
}
''')
            env = dict(os.environ)
            for key in tuple(env):
                if key.startswith("SEEDDESK_GATE_PROGRESS"):
                    env.pop(key)
            env.pop("SEEDDESK_DEPENDENCY_SECURITY_ATTEMPT_REQUIRED", None)
            env["SEEDDESK_COMPILER_CACHE"] = "disabled"
            wrapper = str(root / "scripts/cargo.sh")

            def run(*arguments):
                result = fixture_run([wrapper, *arguments], cwd=root, env=env,
                                     capture_output=True, text=True, timeout=real_cargo_bound())
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                return result

            def codegen_flags(result, unit, crate="fixture"):
                output = result.stdout + result.stderr
                lines = [line for line in output.splitlines()
                         if "Running `" in line and f"--crate-name {crate} " in line and unit in line]
                self.assertEqual(len(lines), 1, (unit, output))
                return re.findall(r" -C ([^ `]+)", lines[0])

            run("clippy", "--release", "--all-targets", "--locked")
            # Checked-test compiler policy: workspace code uses opt-level=1, debug assertions on, no
            # DWARF, no LTO, and 16 codegen units; out-of-workspace vendored crates keep manifest
            # opt-level=3.
            tested = run("test", "--release", "--locked", "-v")
            checked = codegen_flags(tested, "--test")
            for flag in ("opt-level=1", "debug-assertions=on", "strip=debuginfo",
                         "lto=off", "embed-bitcode=no", "codegen-units=16"):
                self.assertIn(flag, checked)
            for flag in ("opt-level=3", "lto=thin", "codegen-units=1", "panic=abort", "debuginfo=1"):
                self.assertNotIn(flag, checked)
            vendored = codegen_flags(tested, "--crate-type lib", "vendored")
            self.assertIn("opt-level=3", vendored)
            self.assertIn("debug-assertions=on", vendored)
            self.assertFalse((root / "target/debug").exists())
            self.assertFalse(list((root / "target/release/incremental").glob("*")))
            tests = [
                path
                for path in (
                    *(root / "target/release/deps").glob("fixture-*"),
                    *(root / "target/release/build/fixture").glob("*/out/fixture-*"),
                )
                if path.is_file() and os.access(path, os.X_OK)
            ]
            self.assertTrue(tests)
            for path in tests:
                sections = subprocess.check_output(["readelf", "-S", str(path)], text=True)
                self.assertNotIn(".debug_info", sections)
            # A build receives none of those values: production is linked
            # exactly as the manifest says, in the same target directory.
            production_flags = codegen_flags(run("build", "--release", "--locked", "-v"), "--crate-type bin")
            for flag in ("opt-level=3", "panic=abort", "lto=thin", "codegen-units=1", "debuginfo=1"):
                self.assertIn(flag, production_flags)
            for flag in ("debug-assertions=on", "overflow-checks=on", "strip=debuginfo",
                         "lto=off", "embed-bitcode=no", "codegen-units=16"):
                self.assertNotIn(flag, production_flags)
            production = root / "target/release/fixture"
            original = production.read_bytes()
            self.assertEqual(subprocess.check_output([production], text=True), "false true\n")
            # Fault executables: the checked-test policy on a build, with line
            # tables kept, and the manifest's panic=abort, since a build links
            # no test harness. Its own target leaves the production bytes.
            fault_target = root / ".artifacts/fault"
            fault_flags = codegen_flags(run("--target-dir", str(fault_target), "--fault-executables",
                                            "build", "--release", "--locked", "-v"), "--crate-type bin")
            # Overflow checks follow the debug assertions unless turned off.
            for flag in ("opt-level=3", "panic=abort", "debug-assertions=on",
                         "debuginfo=line-tables-only", "lto=off", "embed-bitcode=no", "codegen-units=16"):
                self.assertIn(flag, fault_flags)
            for flag in ("opt-level=1", "lto=thin", "codegen-units=1", "debuginfo=1", "strip=debuginfo",
                         "overflow-checks=off"):
                self.assertNotIn(flag, fault_flags)
            fault = fault_target / "release/fixture"
            self.assertEqual(subprocess.check_output([fault], text=True), "true true\n")
            self.assertIn(".debug_line", subprocess.check_output(["readelf", "-S", str(fault)], text=True))
            self.assertEqual(production.read_bytes(), original)
            # Models performance-workload experiments: explicit --config overrides follow the policy
            # and win, disabling assertions while keeping manifest optimization in a separate target
            # without changing production bytes.
            experiment = codegen_flags(run(
                "--target-dir", str(root / ".artifacts/experiment"), "test", "--release", "--locked",
                "--no-run", "-v", "--config", "profile.release.debug-assertions=false",
                "--config", "profile.release.overflow-checks=false",
                "--config", 'profile.release.lto="thin"', "--config", "profile.release.codegen-units=1"),
                "--test")
            for flag in ("opt-level=3", "lto=thin", "codegen-units=1"):
                self.assertIn(flag, experiment)
            for flag in ("opt-level=1", "debug-assertions=on", "overflow-checks=on", "lto=off", "codegen-units=16"):
                self.assertNotIn(flag, experiment)
            self.assertEqual(production.read_bytes(), original)
            run("test", "--profile=test", "--locked")
            run("build", "--profile", "dev", "--locked")
            self.assertEqual(subprocess.check_output([root / "target/debug/fixture"], text=True), "true false\n")
            self.assertEqual(production.read_bytes(), original)
            # The documented Cargo cleanup uses its own lifecycle lock and
            # removes only the private debug profile, preserving release bytes.
            run("clean", "--profile", "dev")
            self.assertFalse((root / "target/debug").exists())
            self.assertEqual(production.read_bytes(), original)

    def test_disk_measurement_counts_allocated_inodes_and_shared_links_separately(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            target = root / "target"
            deps = target / "release/deps"
            deps.mkdir(parents=True)
            executable = deps / "sample"
            atomic_file.write_bytes(executable, b"x" * 10000)
            executable.chmod(0o755)
            os.link(executable, target / "release/sample")
            shared = root / "store-object"
            atomic_file.write_bytes(shared, b"y" * 20000)
            (deps / "libfirst.rlib").symlink_to(shared)
            (deps / "libsecond.rmeta").symlink_to(shared)
            incremental = target / "debug/incremental"
            incremental.mkdir(parents=True)
            atomic_file.write_bytes(incremental / "state", b"z" * 12000)
            result = cargo_disk_usage.measure(target)
            self.assertEqual(result["private_by_profile_and_kind"]["release/executables"], executable.stat().st_blocks * 512)
            self.assertEqual(result["referenced_shared_library_bytes"], shared.stat().st_blocks * 512)
            self.assertEqual(result["unique_shared_library_objects"], 1)
            self.assertEqual(result["shared_library_links"], 2)
            self.assertEqual(result["private_bytes_also_hardlinked_outside_target"], 0)
            os.link(executable, root / "external")
            self.assertEqual(cargo_disk_usage.measure(target)["private_bytes_also_hardlinked_outside_target"], executable.stat().st_blocks * 512)
