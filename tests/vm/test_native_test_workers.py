"""A requested libtest width narrows the test harness and never widens it."""
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
import atomic_file  # noqa: E402
from pool_host_stand_in import fixture_run  # noqa: E402


class NativeTestWorkerTests(unittest.TestCase):
    def test_cargo_wrapper_refuses_invalid_or_misplaced_worker_requests(self):
        for options in (("0", "test"), ("00", "test"), ("65", "test"),
                        ("999999999999999999999999999999", "test"),
                        ("no", "test"), ("4", "build")):
            with self.subTest(options=options):
                result = fixture_run(
                    [str(ROOT / "scripts/cargo.sh"), "--native-test-workers", *options],
                    capture_output=True, timeout=60,
                )
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(b"native test worker request", result.stderr)

    def test_real_cargo_keeps_requested_workers_inside_the_budget(self):
        from test_dependency_security import fixture_run, write_attempt_project, real_cargo_bound

        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            write_attempt_project(root)
            (root / "src").mkdir(exist_ok=True)
            atomic_file.write_text(root / "src/lib.rs",
                '#[test] fn threads_are_leased() {\n'
                '  assert_eq!(std::env::var("RUST_TEST_THREADS").unwrap(), "2");\n'
                '}\n'
            )
            subprocess.run(["git", "add", "."], cwd=root, check=True, capture_output=True)
            subprocess.run(["git", "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
                            "commit", "-qm", "fixture"], cwd=root, check=True, capture_output=True)
            # Inside an admission of the test's own (`fixture_run`, four
            # worker CPUs): the wrapper asks no pool, and the job's budget is
            # the ceiling.
            environment = dict(os.environ,
                SEEDDESK_RESOURCE_CLASS="background",
                SEEDDESK_GATE_PROGRESS_DIRECTORY="",
                SEEDDESK_DEPENDENCY_SECURITY_ATTEMPT_REQUIRED="",
            )
            for requested, budget in (("2", "4"), ("8", "2")):
                with self.subTest(requested=requested, budget=budget):
                    environment["SEEDDESK_GATE_CARGO_JOBS"] = budget
                    result = fixture_run(
                        [str(root / "scripts/cargo.sh"), "--native-test-workers",
                         requested, "test", "--release", "--locked"],
                        cwd=root, env=environment, capture_output=True, text=True,
                        timeout=real_cargo_bound(),
                    )
                    self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
