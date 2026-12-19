"""The console login entry's line about root's test clock, against a guest's keys in a directory of the test's own."""

import contextlib
import importlib.machinery
import importlib.util
import io
import json
import os
from pathlib import Path
import tempfile
import unittest
from unittest.mock import patch

import atomic_file

ROOT = Path(__file__).resolve().parents[2]
WORD = "seeddesk.test_clock=allowed"


def load_entry():
    path = ROOT / "root/package/console/console-login"
    loader = importlib.machinery.SourceFileLoader("console_login_entry", str(path))
    spec = importlib.util.spec_from_loader(loader.name, loader)
    module = importlib.util.module_from_spec(spec)
    loader.exec_module(module)
    return module


ENTRY = load_entry()


class TestClockNoticeTests(unittest.TestCase):
    def setUp(self):
        temporary = tempfile.TemporaryDirectory()
        self.addCleanup(temporary.cleanup)
        self.root = Path(temporary.name)
        self.command_line = self.root / "cmdline"
        atomic_file.write_text(self.command_line, f"BOOT_IMAGE=/vmlinuz root=/dev/vda1 ro {WORD} quiet\n")
        self.run_directory = self.root / "run"
        self.run_directory.mkdir(mode=0o755)
        os.chmod(self.run_directory, 0o755)
        # The test user stands for root.
        self.owner = os.geteuid()

    def write(self, text):
        directory = self.run_directory / "seeddesk-test-clock"
        if not directory.exists():
            directory.mkdir()
            os.chmod(directory, 0o755)
        file = directory / "clock"
        atomic_file.write_text(file, text)
        os.chmod(file, 0o644)
        return directory, file

    def notice(self, owner=None):
        return ENTRY.test_clock_notice(self.command_line, self.run_directory,
                                       self.owner if owner is None else owner)

    def test_a_held_clock_is_named_in_one_line(self):
        self.write("hold account_broker.supervision\nhold login.*\nadvance account_broker.supervision 31000\n")
        self.assertEqual(self.notice(), ENTRY.TEST_CLOCK_NOTICE)
        self.assertTrue(ENTRY.TEST_CLOCK_NOTICE.startswith(
            "Test clock on: SeedDesk will not end a login or desktop that hangs."))

    def test_without_the_kernel_word_there_is_no_line(self):
        self.write("hold login.*\n")
        for line in ("root=/dev/vda1 ro\n", f"root=/dev/vda1 {WORD}x\n", ""):
            atomic_file.write_text(self.command_line, line)
            self.assertIsNone(self.notice(), line)
        self.command_line.unlink()
        self.assertIsNone(self.notice())

    def test_the_environment_alone_gives_no_line(self):
        self.write("hold login.*\n")
        atomic_file.write_text(self.command_line, "root=/dev/vda1 ro\n")
        with patch.dict(os.environ, {"SEEDDESK_TEST_CLOCK": str(self.run_directory / "seeddesk-test-clock/clock"),
                                     "SEEDDESK_KERNEL_COMMAND_LINE": WORD}):
            self.assertIsNone(self.notice())

    def test_a_clock_that_seeddesk_refuses_gives_no_line(self):
        directory, file = self.write("hold login.*\n")
        self.assertIsNotNone(self.notice())
        # Not root's.
        self.assertIsNone(self.notice(owner=self.owner + 1))
        for path in (file, directory, self.run_directory):
            mode = path.stat().st_mode & 0o7777
            os.chmod(path, mode | 0o020)
            self.assertIsNone(self.notice(), path)
            os.chmod(path, mode)
        self.assertIsNotNone(self.notice())
        # A link, as the file or as the directory.
        elsewhere = self.root / "elsewhere"
        file.rename(elsewhere)
        file.symlink_to(elsewhere)
        self.assertIsNone(self.notice())
        file.unlink()
        moved = self.root / "moved"
        directory.rename(moved)
        directory.symlink_to(moved)
        self.assertIsNone(self.notice())
        directory.unlink()
        moved.rename(directory)
        # A file with no 'hold' line holds nothing.
        for text in ("freeze login.*\n", "advance login.* soon\n", "advance login.* 5\n", ""):
            self.write(text)
            self.assertIsNone(self.notice(), text)
        self.write("# padding\n" * 7000)
        self.assertIsNone(self.notice())

    def test_the_line_shows_for_every_file_seeddesk_holds_by_and_never_for_one_holding_nothing(self):
        # The console's line errs towards "on": it shows for every file SeedDesk's readers hold
        # by, and for none that has no 'hold' line; a file they refuse may still show it.
        vectors = json.loads((ROOT / "root/spawner/held_clock_vectors.json").read_text())
        for vector in vectors:
            holds = ENTRY.test_clock_holds(vector["file"].encode())
            if vector["verdict"] == "on":
                self.assertTrue(holds, repr(vector["file"]))
            elif vector["verdict"] == "holds nothing":
                self.assertFalse(holds, repr(vector["file"]))

    def test_a_clock_the_account_could_not_read_gives_no_line(self):
        for which, mode in ((0, 0o600), (1, 0o700), (1, 0o711), (2, 0o700)):
            directory, file = self.write("hold login.*\n")
            path = (file, directory, self.run_directory)[which]
            os.chmod(path, mode)
            self.assertIsNone(self.notice(), (path, oct(mode)))
            os.chmod(path, 0o644 if which == 0 else 0o755)
            self.assertIsNotNone(self.notice())

    def test_the_console_entry_prints_the_line_before_it_dispatches(self):
        printed = io.StringIO()
        with patch.object(ENTRY, "test_clock_notice", return_value=ENTRY.TEST_CLOCK_NOTICE), \
                patch.object(ENTRY.os, "geteuid", return_value=1000), \
                patch.object(ENTRY.pwd, "getpwuid", return_value=type("Entry", (), {"pw_dir": str(self.root)})), \
                patch.object(ENTRY, "account_mode", return_value=None), \
                patch.dict(os.environ), \
                contextlib.redirect_stderr(printed):
            self.assertEqual(ENTRY.main([]), 1)
        self.assertEqual(printed.getvalue().splitlines()[0], ENTRY.TEST_CLOCK_NOTICE)


if __name__ == "__main__":
    unittest.main()
