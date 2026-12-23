from contextlib import redirect_stdout
import io
import json
import os
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
import atomic_file
import focused_source as source
from pool_host_stand_in import fixture_run  # noqa: E402


class FocusedSourceTests(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)
        atomic_file.write_text(self.root / ".gitignore", ".artifacts/\n")
        atomic_file.write_text(self.root / "input.rs", "revision A\n")
        for arguments in (("init", "-q"), ("config", "user.name", "Fixture"),
                          ("config", "user.email", "fixture@example.invalid")):
            self.git(*arguments)
        self.commit("A")
        self.environment = patch.dict(os.environ, {"SEEDDESK_APP_REPOSITORIES": "",
            "SEEDDESK_DIAGNOSTIC_ID": "e" * 32})
        self.environment.start()
        self.addCleanup(self.environment.stop)

    def git(self, *arguments):
        return source.git(self.root, *arguments).decode().strip()

    def commit(self, message):
        self.git("add", "--all")
        self.git("commit", "-qm", message)
        return self.git("rev-parse", "HEAD")

    def phase(self, action=lambda: None):
        output = io.StringIO()
        def execute(arguments, **kwargs):
            action()
            # Exercise the real command supervisor and its exit status, without
            # starting a second worker requester inside this admitted fixture.
            return original(arguments, **kwargs)
        original = source.supervise
        with redirect_stdout(output), patch.object(source, "supervise", side_effect=execute):
            status = source.run(self.root, "check", ["/bin/sh", "-c", "exit 7"])
        self.assertEqual(status, 7)
        return [json.loads(line.removeprefix(source.MARKER)) for line in output.getvalue().splitlines()]

    def test_queued_a_admits_committed_b_with_dirty_inputs_and_later_phase_c(self):
        requested = source.identity(self.root)
        atomic_file.write_text(self.root / "input.rs", "revision B\n")
        head_b = self.commit("B")
        atomic_file.write_text(self.root / "untracked.rs", "dirty source\n")
        admitted = source.identity(self.root)
        index_before = (self.root / ".git/index").read_bytes()
        first = self.phase()
        self.assertEqual([receipt["event"] for receipt in first], ["start", "end"])
        self.assertEqual(first[0]["source"], admitted)
        self.assertEqual(first[1]["source"], admitted)
        self.assertEqual(admitted["head"], head_b)
        self.assertTrue(admitted["dirty"])
        self.assertNotEqual(admitted["fingerprint"], requested["fingerprint"])
        self.assertEqual((self.root / ".git/index").read_bytes(), index_before)
        atomic_file.write_text(self.root / "input.rs", "revision C\n")
        later = self.phase()
        self.assertEqual(later[0]["source"]["head"], head_b)
        self.assertNotEqual(later[0]["source"]["fingerprint"], first[0]["source"]["fingerprint"])
        files = list((self.root / ".artifacts/focused-source" / ("e" * 32)).glob("*.json"))
        self.assertEqual(len(files), 4)

    def test_mutation_during_a_phase_is_observed_at_its_end(self):
        receipts = self.phase(lambda: atomic_file.write_text(self.root / "input.rs", "changed during phase\n"))
        self.assertNotEqual(receipts[0]["source"]["fingerprint"], receipts[1]["source"]["fingerprint"])

    def test_fingerprint_covers_modes_symlinks_deletions_and_untracked_bytes(self):
        before = source.checkout(self.root)
        (self.root / "input.rs").chmod(0o755)
        self.assertNotEqual(before["fingerprint"], source.checkout(self.root)["fingerprint"])
        (self.root / "input.rs").unlink()
        (self.root / "input.rs").symlink_to("one")
        first = source.checkout(self.root)
        (self.root / "input.rs").unlink()
        (self.root / "input.rs").symlink_to("two")
        self.assertNotEqual(first["fingerprint"], source.checkout(self.root)["fingerprint"])
        (self.root / "input.rs").unlink()
        self.assertNotEqual(before["fingerprint"], source.checkout(self.root)["fingerprint"])

    def test_a_commit_of_the_same_content_keeps_the_fingerprint(self):
        # A remote worker checks out a temporary commit of the dirty source.
        atomic_file.write_text(self.root / "input.rs", "revision B\n")
        atomic_file.write_text(self.root / "untracked.rs", "additional\n")
        (self.root / "link").symlink_to("input.rs")
        dirty = source.checkout(self.root)
        self.git("add", "untracked.rs")
        self.assertEqual(source.checkout(self.root), dirty)
        self.commit("snapshot")
        snapshot = source.checkout(self.root)
        self.assertEqual(snapshot["fingerprint"], dirty["fingerprint"])
        self.assertNotEqual(snapshot["head"], dirty["head"])
        self.assertEqual((dirty["dirty"], snapshot["dirty"]), (True, False))

    def test_only_files_that_differ_from_head_are_read(self):
        atomic_file.write_text(self.root / "changed.rs", "untracked\n")
        with patch.object(source, "worktree_entry", wraps=source.worktree_entry) as read:
            source.checkout(self.root)
        self.assertEqual([call.args[0] for call in read.call_args_list], [os.fsencode(self.root / "changed.rs")])

    def test_a_change_while_the_source_is_read_is_refused(self):
        # Each change lands after the first status, as a concurrent writer's would.
        original = source.status_of
        for change in (lambda: atomic_file.write_text(self.root / "input.rs", "changed meanwhile\n"),
                       lambda: atomic_file.write_text(self.root / "appeared.rs", "new\n"),
                       lambda: self.commit("moved meanwhile")):
            calls = []

            def status_then_change(root):
                answer = original(root)
                if not calls:
                    change()
                calls.append(answer)
                return answer

            with patch.object(source, "status_of", side_effect=status_then_change):
                with self.assertRaisesRegex(ValueError, "source changed during collection"):
                    source.checkout(self.root)

    def test_ignored_outputs_do_not_change_receipts_and_unreadable_sources_are_explicit(self):
        before = source.identity(self.root)
        (self.root / ".artifacts").mkdir()
        atomic_file.write_text(self.root / ".artifacts/output", "generated")
        self.assertEqual(before, source.identity(self.root))
        (self.root / "input.rs").unlink()
        os.mkfifo(self.root / "input.rs")
        self.assertIsNone(source.observe(self.root))

    def test_the_real_cargo_wrapper_observes_source_for_the_executed_checkout(self):
        from test_dependency_security import write_attempt_project, real_cargo_bound
        root = self.root / "cargo-fixture"
        root.mkdir()
        write_attempt_project(root)
        atomic_file.write_text(root / ".gitignore", "target/\n.artifacts/\n")
        for arguments in (("config", "user.name", "Fixture"), ("config", "user.email", "fixture@example.invalid"),
                          ("add", "--all"), ("commit", "-qm", "A")):
            source.git(root, *arguments)
        requested = source.checkout(root)
        atomic_file.write_text(root / "src/lib.rs", 'compile_error!("admitted revision B");\n')
        source.git(root, "add", "src/lib.rs")
        source.git(root, "commit", "-qm", "B")
        atomic_file.write_text(root / "dirty.rs", "dirty input after queueing\n")
        environment = dict(os.environ, SEEDDESK_FOCUSED_SOURCE_REQUEST="1",
                           SEEDDESK_GATE_PROGRESS_DIRECTORY="",
                           SEEDDESK_RESOURCE_CLASS="background", SEEDDESK_DEPENDENCY_SECURITY_ATTEMPT_REQUIRED="",
                           SEEDDESK_MUTATOR_BUILD_BROKER_ACTIVE="1", SEEDDESK_GATE_RUNNER_PLACED="1")
        result = fixture_run([str(root / "scripts/cargo.sh"), "check", "--locked"],
                             env=environment, cwd=root, capture_output=True, text=True, timeout=real_cargo_bound())
        self.assertNotEqual(result.returncode, 0, result.stdout + result.stderr)
        self.assertIn("admitted revision B", result.stderr)
        receipts = [json.loads(line.removeprefix(source.MARKER)) for line in result.stdout.splitlines()
                    if line.startswith(source.MARKER)]
        self.assertEqual(len(receipts), 2, result.stdout + result.stderr)
        actual = source.checkout(root)
        self.assertEqual(receipts[0]["source"]["head"], actual["head"])
        self.assertNotEqual(actual["head"], requested["head"])
        self.assertNotEqual(receipts[0]["source"]["fingerprint"], requested["fingerprint"])
        self.assertTrue(receipts[0]["source"]["dirty"])


if __name__ == "__main__":
    unittest.main()
