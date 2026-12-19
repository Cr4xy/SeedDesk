"""Guards `SEEDDESK_APP_FRAME_DIR` forwarding in `scripts/cargo.sh` (relative paths resolve from
checkout root because `make -C apps/<id>` runs inside the app dir and `make focused` only preserves
the worktree, not `/tmp`). Gate Rust test jobs build from a fixed env list and intentionally omit it
so acceptance runs never write frames.
"""
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
import atomic_file  # noqa: E402
import test_job_rust  # noqa: E402

FRAME_DIRECTORY = "SEEDDESK_APP_FRAME_DIR"


class FrameDirectoryTests(unittest.TestCase):
    def test_a_named_frame_directory_reaches_a_test_the_wrapper_runs_named_from_the_root(self):
        from test_dependency_security import fixture_run, write_attempt_project, real_cargo_bound

        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary) / "project"
            root.mkdir()
            frames = Path(temporary) / "frames"
            frames.mkdir()
            write_attempt_project(root)
            (root / "src").mkdir(exist_ok=True)
            atomic_file.write_text(root / "src/lib.rs",
                '#[test] fn a_frame_is_kept_where_it_was_asked_for() {\n'
                '  let directory = std::env::var_os("SEEDDESK_APP_FRAME_DIR")\n'
                '      .expect("the frame directory reaches the test");\n'
                '  std::fs::write(std::path::Path::new(&directory).join("kept"),\n'
                '                 directory.as_encoded_bytes())\n'
                '      .expect("the directory can be written");\n'
                '}\n'
            )
            subprocess.run(["git", "add", "."], cwd=root, check=True, capture_output=True)
            subprocess.run(["git", "-c", "user.name=Fixture", "-c", "user.email=fixture@example.invalid",
                            "commit", "-qm", "fixture"], cwd=root, check=True, capture_output=True)
            # The wrapper runs inside an admission of the test's own
            # (`fixture_run`) and asks no pool.
            environment = dict(os.environ,
                SEEDDESK_RESOURCE_CLASS="background",
                SEEDDESK_GATE_PROGRESS_DIRECTORY="",
                SEEDDESK_DEPENDENCY_SECURITY_ATTEMPT_REQUIRED="",
            )
            # Tests an absolute path from root and a relative path from `src` (as an app Makefile
            # runs the wrapper), where the checkout is read-only except for the named frame
            # directory.
            for named, started_in, kept in (
                (str(frames), root, frames),
                (".artifacts/frames", root / "src", root / ".artifacts/frames"),
            ):
                environment[FRAME_DIRECTORY] = named
                result = fixture_run(
                    [str(root / "scripts/cargo.sh"), "test", "--release", "--locked"],
                    cwd=started_in, env=environment, capture_output=True, text=True,
                    timeout=real_cargo_bound(),
                )
                self.assertEqual(result.returncode, 0, result.stdout + result.stderr)
                self.assertEqual((kept / "kept").read_bytes(), os.fsencode(kept), named)

    def test_a_gate_test_job_never_hands_the_frame_directory_on(self):
        executable = test_job_rust.Executable(
            "fixture-app", ROOT / "apps/fixture-app/Cargo.toml", "bin", "fixture-app",
            ROOT / "target/release/deps/fixture-app",
        )
        document = {"target_directory": str(ROOT / "target"), "app": "fixture-app", "library_paths": []}
        environment = test_job_rust.test_environment(
            ROOT, document, executable, "build", outer={FRAME_DIRECTORY: "/tmp/frames"},
        )
        self.assertNotIn(FRAME_DIRECTORY, environment)
        self.assertNotIn(FRAME_DIRECTORY, test_job_rust.PASSED_THROUGH)
        self.assertEqual(test_job_rust.FRAME_DIRECTORY_ENV, FRAME_DIRECTORY)

    def test_only_a_diagnostics_frame_directory_option_names_it_and_no_job_gives_it(self):
        # `make footage` names its recording's directory with `run
        # --frame-directory`; a job definition never does.
        parsed = test_job_rust.argument_parser().parse_args(
            ["run", "--record", "root-all-features", "--package", "seeddesk", "--target", "lib:seeddesk",
             "--frame-directory", ".artifacts/footage/demo", "--", "--exact", "a::test", "--include-ignored"])
        self.assertEqual(parsed.frame_directory, Path(".artifacts/footage/demo"))
        self.assertEqual(parsed.libtest, ["--exact", "a::test", "--include-ignored"])
        import json
        jobs = json.loads((ROOT / "TestJobDefinitions.json").read_text(encoding="utf-8"))["jobs"]
        self.assertEqual([job["id"] for job in jobs if "--frame-directory" in job["command"]], [])
