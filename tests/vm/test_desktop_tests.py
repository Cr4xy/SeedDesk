"""Explicit Desktop lists select real libtest executions, without discovery policy."""
from __future__ import annotations

from gate_script_fixture import copy_gate_scripts

import contextlib
import json
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile
import unittest


ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
from desktop_tests import TestListError, read_list
import atomic_file
from directory_watch import wait_until
import rust_toolchain  # noqa: E402

TOOLCHAIN = rust_toolchain.read_pin(ROOT).release

RUST_FIXTURE = r'''
use std::{fs::OpenOptions, io::Write, sync::{Condvar, Mutex}, time::Duration};
static RECORDS: Mutex<()> = Mutex::new(());
fn record(name: &str) {
    // Formatting a line can issue several writes; keep concurrent records whole.
    let _guard = RECORDS.lock().unwrap();
    let mut file = OpenOptions::new().create(true).append(true)
        .open(std::env::var("EXECUTIONS").unwrap()).unwrap();
    writeln!(file, "{} {} {name}", std::env::var("CONFIGURATION").unwrap(),
             std::env::var("TARGET").unwrap()).unwrap();
}
#[test] fn normal() { assert!(!cfg!(feature = "fault-injection")); record("normal"); }
#[cfg(feature = "fault-injection")]
#[test] fn feature() { record("feature"); }
#[test] fn dual() { record("dual"); }
#[test] fn dual_suffix() { panic!("a substring filter ran an unlisted test"); }
#[test] fn unlisted() { panic!("discovery must not register this test"); }
#[test] #[ignore] fn ignored() { panic!("an ignored workload ran"); }
#[test] fn failure() { panic!("selected failure"); }
#[test] fn descriptor() {
    let path = format!("/proc/self/fd/{}", std::env::var("FIXTURE_FD").unwrap());
    assert_eq!(std::fs::read_to_string(path).unwrap(), "inherited receipt");
    record("descriptor");
}
static PAIR: (Mutex<usize>, Condvar) = (Mutex::new(0), Condvar::new());
fn concurrent() {
    let mut count = PAIR.0.lock().unwrap();
    *count += 1;
    PAIR.1.notify_all();
    let (count, _) = PAIR.1.wait_timeout_while(count, Duration::from_secs(30), |n| *n < 2).unwrap();
    assert_eq!(*count, 2, "the selected tests lost their native parallel workers");
}
#[test] fn parallel_a() { concurrent(); record("parallel_a"); }
#[test] fn parallel_b() { concurrent(); record("parallel_b"); }
#[test] fn waiting() {
    let ready = std::env::var("READY").unwrap();
    let temporary = format!("{ready}.tmp");
    std::fs::write(&temporary, std::process::id().to_string()).unwrap();
    std::fs::rename(temporary, ready).unwrap();
    // Held until the harness is cancelled; nothing ever unparks this thread.
    loop { std::thread::park(); }
}
'''

CARGO_FIXTURE = '''#!/usr/bin/python3
import json, os, sys
from pathlib import Path
args = sys.argv[1:]
root = Path(__file__).resolve().parents[1]
with (root / "commands.jsonl").open("a") as log:
    log.write(json.dumps(args) + "\\n")
configuration = "features" if "--all-features" in args else "normal"
if "--no-run" in args:
    for name in ("main", "helper"):
        print(json.dumps({"reason": "compiler-artifact", "target": {"kind": ["bin"], "name": name},
                          "profile": {"test": True}, "executable": str(root / configuration)}))
    raise SystemExit(0)
if "--list" in args:
    raise SystemExit("gate observers hide Cargo's test-discovery output")
os.environ["CONFIGURATION"] = configuration
os.environ["TARGET"] = args[args.index("--bin") + 1]
binary = root / configuration
os.execv(binary, [str(binary), *args[args.index("--") + 1:]])
'''


class DesktopTestLists(unittest.TestCase):
    @classmethod
    def setUpClass(cls):
        cls.compiled = tempfile.TemporaryDirectory()
        cls.addClassCleanup(cls.compiled.cleanup)
        root = Path(cls.compiled.name)
        source = root / "fixture.rs"
        atomic_file.write_text(source, RUST_FIXTURE)
        for configuration in ("normal", "features"):
            command = [*rust_toolchain.rustup_command(), "run", TOOLCHAIN, "rustc", "--test", str(source),
                       "-o", str(root / configuration)]
            if configuration == "features":
                command += ["--cfg", 'feature="fault-injection"']
            subprocess.run(command, check=True, capture_output=True)

    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        scripts = self.root / "scripts"
        scripts.mkdir()
        copy_gate_scripts(self.root, "desktop_tests.py", stand_ins=("cargo.sh",))
        for name in ("normal", "features"):
            shutil.copyfile(Path(self.compiled.name) / name, self.root / name)
            (self.root / name).chmod(0o755)
        atomic_file.write_text(scripts / "cargo.sh", CARGO_FIXTURE)
        (scripts / "cargo.sh").chmod(0o755)
        self.environment = {**os.environ, "EXECUTIONS": str(self.root / "executions"),
                            "READY": str(self.root / "ready"), "RUST_TEST_THREADS": "2"}

    def registration(self, name, targets):
        path = self.root / f"{name}.toml"
        atomic_file.write_text(path, "\n".join(
            '[[target]]\nkind = "bin"\nname = ' + json.dumps(binary)
            + '\ntests = ' + json.dumps(tests) for binary, tests in targets
        ))
        return path

    def command(self, configuration, path):
        return [sys.executable, str(self.root / "scripts/desktop_tests.py"),
                "--target-dir", str(self.root / "target"), "--configuration", configuration,
                "--list", str(path)]

    def execute(self, configuration, path, **kwargs):
        return subprocess.run(self.command(configuration, path), env=self.environment,
                              text=True, capture_output=True, timeout=60, **kwargs)

    def records(self):
        path = self.root / "executions"
        return path.read_text().splitlines() if path.exists() else []

    def commands(self):
        return [json.loads(line) for line in (self.root / "commands.jsonl").read_text().splitlines()]

    def test_only_registrations_execute_with_exact_target_identity_and_native_parallelism(self):
        normal = self.registration("normal", [
            ("main", ["normal", "dual", "ignored", "parallel_a", "parallel_b"]),
            ("helper", ["dual"]),
        ])
        features = self.registration("features", [("main", ["feature", "dual"])])
        for configuration, path in (("all-features", features), ("no-default-features", normal)):
            result = self.execute(configuration, path)
            self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        records = self.records()
        self.assertCountEqual(records, ["features main feature", "features main dual",
                                       "normal main normal", "normal main dual", "normal helper dual",
                                       "normal main parallel_a", "normal main parallel_b"])
        self.assertEqual(records[-1], "normal helper dual")
        executions = [c for c in self.commands() if "--list" not in c and "--no-run" not in c]
        self.assertEqual(len(executions), 3)  # One harness per target, not per test.
        self.assertTrue(all("--exact" in c and "--test-threads" not in c for c in executions))

    def test_empty_lists_compile_both_configurations_without_running_any_tests(self):
        for configuration, targets in (("all-features", []),
                                       ("no-default-features", [("main", [])])):
            result = self.execute(configuration, self.registration("empty", targets))
            self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(self.records(), [])
        self.assertEqual(len(self.commands()), 2)
        self.assertTrue(all("--all-targets" in c and "--no-run" in c for c in self.commands()))
        self.assertIn("--all-features", self.commands()[0])
        self.assertIn("--no-default-features", self.commands()[1])

    def test_stale_or_wrong_configuration_entry_fails_before_execution(self):
        for name in ("typo", "feature"):
            result = self.execute("no-default-features", self.registration("bad", [("main", [name])]))
            self.assertEqual(result.returncode, 2)
            self.assertIn(f"bin:main has no test named {name} under --no-default-features", result.stderr)
        self.assertEqual(self.records(), [])

    def test_invalid_and_duplicate_entries_are_clear_errors(self):
        for targets, message in (([("main", ["dual", "dual"])], "duplicate test"),
                                 ([("main", []), ("main", [])], "duplicate target"),
                                 ([("main", ["--ignored"])], "exact Rust test names")):
            with self.subTest(targets=targets), self.assertRaisesRegex(TestListError, message):
                read_list(self.registration("invalid", targets))
        path = self.root / "invalid.toml"
        atomic_file.write_text(path, "unexpected = true")
        with self.assertRaisesRegex(TestListError, "expected"):
            read_list(path)

    def test_a_missing_target_is_an_error_not_a_fallback(self):
        path = self.registration("missing", [("nonexistent", ["dual"])])
        result = self.execute("no-default-features", path)
        self.assertEqual(result.returncode, 2)
        self.assertIn("no compiled test target bin:nonexistent under --no-default-features", result.stderr)
        self.assertEqual(self.records(), [])
        self.assertEqual(len(self.commands()), 1)

    def test_failure_keeps_native_status_and_stops_before_the_next_target(self):
        path = self.registration("failure", [("main", ["failure"]), ("helper", ["dual"])])
        result = self.execute("no-default-features", path)
        self.assertEqual(result.returncode, 101, result.stdout + result.stderr)
        self.assertEqual(self.records(), [])
        self.assertIn("selected failure", result.stdout)
        self.assertEqual(len(self.commands()), 2)

    def test_inherited_descriptor_reaches_the_real_test_child(self):
        with tempfile.TemporaryFile() as receipt:
            receipt.write(b"inherited receipt")
            receipt.flush()
            self.environment["FIXTURE_FD"] = str(receipt.fileno())
            path = self.registration("descriptor", [("main", ["descriptor"])])
            result = self.execute("no-default-features", path, pass_fds=(receipt.fileno(),))
        self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertEqual(self.records(), ["normal main descriptor"])

    def test_cancellation_reaps_the_active_harness_and_does_not_start_another(self):
        path = self.registration("cancel", [("main", ["waiting"]), ("helper", ["dual"])])
        with subprocess.Popen(self.command("no-default-features", path), env=self.environment,
                              stdout=subprocess.PIPE, stderr=subprocess.PIPE, text=True) as process:
            try:
                ready = self.root / "ready"
                with contextlib.suppress(TimeoutError):
                    wait_until(lambda: ready.exists() or process.poll() is not None, seconds=30,
                               what="the selected harness becoming ready", watching=(self.root,),
                               exits=(process.pid,))
                self.assertTrue(ready.exists(), "selected harness did not become ready")
                child = int(ready.read_text())
                process.terminate()
                stdout, stderr = process.communicate(timeout=30)
                self.assertEqual(process.returncode, 128 + signal.SIGTERM, stdout + stderr)
                self.assertFalse(Path(f"/proc/{child}").exists())
                self.assertEqual(self.records(), [])
            finally:
                if process.poll() is None:
                    process.terminate()
                    process.communicate(timeout=30)
