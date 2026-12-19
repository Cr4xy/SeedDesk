"""
Path.mkdir(parents=True, mode=...) applies mode only to the leaf; under umask 002, parent .local
became group-writable and failed account runtime checks (passing gates, failing in terminals).
private_directory uses os.mkdir(level, mode) per missing level, enforced by
scripts/parents_mode_check.py.
"""

from __future__ import annotations

import ast
import inspect
import os
from pathlib import Path
import stat
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, os.fspath(ROOT / "scripts"))
import private_directories  # noqa: E402


def _mode(path: Path) -> str:
    return oct(stat.S_IMODE(path.stat().st_mode))


class PrivateDirectoryPromises(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)

    def test_every_level_it_makes_gets_its_mode_masked_and_never_wider(self):
        # The mask can only narrow a level: 0700 stays 0700 under every mask that leaves the owner's bits, which is
        # what the flake needed; 0755 is narrowed by a narrow mask, never widened past it.
        expected = {(0o002, 0o700): 0o700, (0o022, 0o700): 0o700, (0o077, 0o700): 0o700,
                    (0o002, 0o755): 0o755, (0o022, 0o755): 0o755, (0o077, 0o755): 0o700}
        for (mask, mode), result in expected.items():
            with self.subTest(mask=oct(mask), mode=oct(mode)):
                base = Path(tempfile.mkdtemp(dir=self.root))
                previous = os.umask(mask)
                try:
                    made = private_directories.private_directory(base / "a/b/c", mode)
                finally:
                    os.umask(previous)
                self.assertEqual(made, base / "a/b/c")
                self.assertEqual([_mode(base / level) for level in ("a", "a/b", "a/b/c")], [oct(result)] * 3)

    def test_a_mask_with_owner_bits_narrows_the_owner_as_the_caller_asked(self):
        previous = os.umask(0o277)
        try:
            made = private_directories.private_directory(self.root / "only", 0o700)
        finally:
            os.umask(previous)
        self.assertEqual(_mode(made), oct(0o500))

    def test_a_level_is_made_by_the_creating_call_and_never_changed_afterwards(self):
        (self.root / "shared").mkdir()
        (self.root / "shared").chmod(0o2775)
        made = private_directories.private_directory(self.root / "shared/own")
        self.assertTrue(made.stat().st_mode & stat.S_ISGID, "the inherited setgid bit was cleared")
        self.assertEqual(_mode(self.root / "shared"), "0o2775")
        self.assertNotIn("chmod", inspect.getsource(private_directories.private_directory).split('"""')[2])

    def test_an_existing_directory_is_refused_unless_it_may_exist_and_a_file_always(self):
        (self.root / "made").mkdir(mode=0o750)
        with self.assertRaises(FileExistsError):
            private_directories.private_directory(self.root / "made")
        self.assertEqual(private_directories.private_directory(self.root / "made", exist_ok=True), self.root / "made")
        self.assertEqual(_mode(self.root / "made"), "0o750")
        (self.root / "file").write_bytes(b"")  # atomic-write: exempt an empty file in the way
        with self.assertRaises(FileExistsError):
            private_directories.private_directory(self.root / "file", exist_ok=True)
        with self.assertRaises(NotADirectoryError):
            private_directories.private_directory(self.root / "file/below")

    def test_a_relative_path_whose_working_directory_cannot_be_searched_ends(self):
        looks = iter(range(64))

        def lexists(_path):
            if next(looks, None) is None:
                raise AssertionError("the climb towards the root did not stop")
            return False
        with mock.patch.object(private_directories.os.path, "lexists", side_effect=lexists), \
                mock.patch.object(private_directories.os, "mkdir", side_effect=PermissionError(13, "denied")):
            with self.assertRaises(PermissionError):
                private_directories.private_directory(Path("a/b"))


class PrivateDirectoryForPrograms(unittest.TestCase):
    def setUp(self):
        directory = tempfile.TemporaryDirectory()
        self.addCleanup(directory.cleanup)
        self.root = Path(directory.name)

    def test_the_shell_form_makes_each_missing_level_with_its_mode_and_leaves_the_rest(self):
        (self.root / "shared").mkdir()
        (self.root / "shared").chmod(0o775)
        command = private_directories.private_directory_command('"$BASE/shared/a/b c"', '"$BASE/other"', mode=0o700,
                                                                owner=f"{os.getuid()}:{os.getgid()}")
        for _ in range(2):
            made = subprocess.run(["/bin/sh", "-c", "set -eu; " + command],
                                  env={"BASE": str(self.root), "PATH": "/usr/bin:/bin"},
                                  umask=0o002, capture_output=True, text=True)
            self.assertEqual(made.returncode, 0, made.stderr)
        self.assertEqual({level: _mode(self.root / level) for level in ("shared", "shared/a", "shared/a/b c", "other")},
                         {"shared": "0o775", "shared/a": "0o700", "shared/a/b c": "0o700", "other": "0o700"})

    def test_the_shell_form_reports_a_level_it_cannot_make(self):
        (self.root / "file").write_bytes(b"")  # atomic-write: exempt an empty file in the way
        made = subprocess.run(["/bin/sh", "-c", "set -eu; " + private_directories.private_directory_command(
            str(self.root / "file/below"))], capture_output=True, text=True)
        self.assertNotEqual(made.returncode, 0)

    def test_the_program_form_defines_the_helper_itself_on_the_oldest_python_of_the_guests(self):
        # The guests run Ubuntu 24.04 (Python 3.12), Fedora 44 (3.14) and Arch (the current release): 3.12 is the
        # oldest grammar a program sent alone may use, and the future import keeps the annotations unevaluated.
        program = private_directories.private_directory_program()
        self.assertTrue(program.startswith("from __future__ import annotations\n"))
        ast.parse(program, feature_version=(3, 12))
        self.assertEqual(inspect.getsource(private_directories.private_directory),
                         program.split("from pathlib import Path\n", 1)[1])
        namespace = {}
        exec(compile(program, "program", "exec"), namespace)
        previous = os.umask(0o002)
        try:
            made = namespace["private_directory"](self.root / "a/b")
        finally:
            os.umask(previous)
        self.assertEqual(_mode(self.root / "a"), "0o700")
        self.assertEqual(made, self.root / "a/b")


if __name__ == "__main__":
    unittest.main()
