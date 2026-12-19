"""`make scene`: what it keeps, names and submits, without recording anything."""
import contextlib
import hashlib
import importlib.util
import io
import json
import os
from pathlib import Path
import sys
import tempfile
import unittest
from unittest.mock import patch

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
import atomic_file  # noqa: E402
import diagnostic_inputs  # noqa: E402
import focused_admission  # noqa: E402
spec = importlib.util.spec_from_file_location("scene", ROOT / "scripts/scene.py")
scene = importlib.util.module_from_spec(spec)
sys.modules[spec.name] = scene
spec.loader.exec_module(scene)


class Scene(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.workspace = Path(temporary.name).resolve() / "chat"
        self.checkout = Path(temporary.name).resolve() / "chat.gate"
        self.workspace.mkdir()
        self.checkout.mkdir()
        self.addCleanup(os.chdir, os.getcwd())

    def run_scene(self, *arguments, environment=None, recorded=0, whole=lambda take: False):
        """What `make scene` ran as `make focused`, with its environment, its status and what it said, the
        recording ending with `recorded` and the takes for which `whole` holds having arrived whole."""
        submitted = []

        def record(command, environment, workspace):
            submitted.append((command[0], command, environment))
            self.assertEqual(workspace, self.workspace)
            return recorded

        out, error = io.StringIO(), io.StringIO()
        with patch.object(scene, "record", record), patch.object(scene.footage, "arrived_whole", whole), \
                patch.dict(os.environ, environment or {}), \
                contextlib.redirect_stdout(out), contextlib.redirect_stderr(error):
            status = scene.main(["--workspace", str(self.workspace), "--checkout", str(self.checkout),
                                 *arguments])
        return status, submitted, out.getvalue(), error.getvalue()

    def test_a_recording_is_submitted_with_its_script_as_an_input_and_its_folder_as_the_result(self):
        script = b"display 640x480@30\r\n# gr\xc3\xb6\xc3\x9fer\n"
        atomic_file.write_bytes(self.workspace / "demo.footage", script)
        status, submitted, _out, error = self.run_scene(
            "--script=demo.footage", "--name=welcome", "--verify=1",
            environment={"MAKEFLAGS": "w -- NAME=welcome", "MAKELEVEL": "1", "VERIFY": "1", "KEPT": "yes"})
        self.assertEqual(status, 0, error)
        [(program, command, given)] = submitted
        self.assertEqual(program, "make")
        output = ".artifacts/footage/welcome/take-1"
        self.assertEqual(command, [
            "make", "--no-print-directory", "focused", "INPUTS=external/scenes/welcome/inputs.json",
            f'CMD=make footage SCRIPT="$SEEDDESK_DIAGNOSTIC_INPUTS/script.footage" OUT={output} VERIFY=1',
            f"EXPORT={output}"])
        self.assertEqual(given["KEPT"], "yes")
        for gone in ("MAKEFLAGS", "MAKELEVEL", "VERIFY"):
            self.assertNotIn(gone, given)
        # The folder is one make focused takes, and the manifest one the broker does.
        self.assertIsNone(focused_admission.export_refusal("make focused", output))
        manifest = json.loads((self.workspace / "external/scenes/welcome/inputs.json").read_text(encoding="utf-8"))
        self.assertEqual(diagnostic_inputs.validate_manifest(manifest)["files"], [{
            "name": "script.footage", "source": "external/scenes/welcome/script.footage",
            "size_bytes": len(script), "sha256": hashlib.sha256(script).hexdigest()}])
        self.assertEqual((self.workspace / "external/scenes/welcome/script.footage").read_bytes(), script)

    def test_the_kept_script_carries_the_output_files_of_its_shell_lines(self):
        # The inputs hold the script alone: what a `shell … from "FILE"` line
        # names beside it in the scene's folder is written into the copy.
        (self.workspace / "drafts").mkdir()
        atomic_file.write_text(self.workspace / "drafts/run-fast.txt", "[sudo] password for seeddesk:\n",
                               encoding="utf-8")
        atomic_file.write_text(self.workspace / "drafts/intro.footage",
                               'display 640x480@30\napp seedterm\nshell "sudo make run-fast" from "run-fast.txt"\n',
                               encoding="utf-8")
        status, submitted, _out, error = self.run_scene("--script=drafts/intro.footage", "--name=intro")
        self.assertEqual(status, 0, error)
        self.assertEqual(len(submitted), 1)
        self.assertEqual((self.workspace / "external/scenes/intro/script.footage").read_text(encoding="utf-8"),
                         'display 640x480@30\napp seedterm\nshell "sudo make run-fast" <<END\n'
                         "[sudo] password for seeddesk:\nEND\n")
        atomic_file.write_text(self.workspace / "drafts/missing.footage",
                               'display 640x480@30\napp seedterm\nshell "ls" from "ls.txt"\n', encoding="utf-8")
        status, submitted, _out, error = self.run_scene("--script=drafts/missing.footage", "--name=missing")
        self.assertEqual((status, submitted), (2, []))
        self.assertIn("line 3: the output file", error)

    def test_the_kept_script_can_be_recorded_again_into_the_next_take(self):
        folder = self.workspace / "external/scenes/welcome"
        folder.mkdir(parents=True)
        atomic_file.write_text(folder / "script.footage", "display 640x480@30\n", encoding="utf-8")
        for number in (2, 10):
            (self.checkout / f".artifacts/footage/welcome/take-{number}").mkdir(parents=True)
        (self.checkout / ".artifacts/footage/welcome/take-x99").mkdir()
        status, submitted, out, error = self.run_scene(
            "--script=external/scenes/welcome/script.footage", "--name=welcome")
        self.assertEqual(status, 0, error)
        self.assertEqual(submitted[0][1][-1], "EXPORT=.artifacts/footage/welcome/take-11")
        self.assertIn(str(self.checkout / ".artifacts/footage/welcome/take-11"), out)

    def test_a_whole_take_tidies_the_scenes_older_and_abandoned_takes(self):
        atomic_file.write_text(self.workspace / "demo.footage", "display 640x480@30\n", encoding="utf-8")
        takes = self.checkout / ".artifacts/footage/welcome"
        # take-1 failed and take-2 was abandoned; take-3 and take-4 arrived whole, and take-5, the one now made,
        # does; a take named otherwise is the chat's own.
        for name in ("take-1", "take-2", "take-3", "take-4", "mine"):
            (takes / name).mkdir(parents=True)
        for name in ("take-3", "take-4", "mine"):
            atomic_file.write_text(takes / name / "whole", "", encoding="utf-8")

        def whole(take):
            return take.name == "take-5" or (take / "whole").exists()

        status, _submitted, out, error = self.run_scene("--script=demo.footage", "--name=welcome", whole=whole)
        self.assertEqual(status, 0, error)
        self.assertEqual(sorted(entry.name for entry in takes.iterdir()), ["mine", "take-4"])
        self.assertIn("removed the older takes take-3, take-2, take-1", out)

    def test_a_take_that_failed_tidies_nothing(self):
        atomic_file.write_text(self.workspace / "demo.footage", "display 640x480@30\n", encoding="utf-8")
        takes = self.checkout / ".artifacts/footage/welcome"
        for name in ("take-1", "take-2", "take-3"):
            (takes / name).mkdir(parents=True)
        status, _submitted, _out, _error = self.run_scene(
            "--script=demo.footage", "--name=welcome", recorded=2, whole=lambda take: take.name != "take-1")
        self.assertEqual(status, 2)
        self.assertEqual(sorted(entry.name for entry in takes.iterdir()), ["take-1", "take-2", "take-3"])

    def test_only_the_lines_that_act_at_once_are_named(self):
        self.assertEqual(scene.warnings(
            "display 640x480@30\n"
            "file Documents/move.txt <<END\n"
            "move 1,2\n"
            "END\n"
            "  move control button \"OK\"\n"
            "# move 3,4\n"
            "type \"move 1,2\"\n"
            "reply \"Plan\" <<STOP cadence 60ms\n"
            "ask nothing\n"
            "STOP\n"
            "reply \"Plan\" \"say <<END to stop\"\n"
            "ask \"Plan\" \"Go\"\n"
            "glide 5,6\n"), [
                "Line 5: `move` makes the pointer jump; use `glide`/`click TARGET` in scenes",
                "Line 12: `ask` makes the message appear at once; `type` it into the chat's field and `key enter` "
                "in scenes"])

    def test_the_workspaces_external_folder_is_no_worktree(self):
        atomic_file.write_text(self.workspace / "demo.footage", "display 640x480@30\n", encoding="utf-8")
        (self.workspace / "external").mkdir()
        atomic_file.write_text(self.workspace / "external/.git", "gitdir: /nowhere\n", encoding="utf-8")
        status, submitted, _out, error = self.run_scene("--script=demo.footage", "--name=welcome")
        self.assertEqual((status, submitted), (2, []))
        self.assertIn("is a worktree", error)


if __name__ == "__main__":
    unittest.main()
