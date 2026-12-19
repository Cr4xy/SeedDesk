"""The wait helper agents use instead of a spin: it waits for the event itself."""
from pathlib import Path
import subprocess
import sys
import tempfile
import unittest

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
import atomic_file  # noqa: E402
import wait_until  # noqa: E402


def arguments(**values):
    parsed = {"exists": None, "changes": None, "gone": None, "pid": None, "timeout": 600.0}
    parsed.update(values)
    return type("Arguments", (), parsed)()


class WaitUntil(unittest.TestCase):
    def setUp(self):
        self.temporary = tempfile.TemporaryDirectory()
        self.addCleanup(self.temporary.cleanup)
        self.root = Path(self.temporary.name)

    def test_a_wait_without_anything_to_wait_for_is_refused(self):
        self.assertEqual(wait_until.main(["--timeout", "5"]), 2)
        self.assertEqual(wait_until.main(["--exists", str(self.root), "--timeout", "7200"]), 2,
                         "a wait longer than an hour is a park")

    def acting(self, act):
        """A clock that does `act` the first time the wait asks how long it
        may block, which is after its watch exists and its first look: the
        change then reaches that watch, never a look before it."""
        calls = []

        def clock():
            calls.append(None)
            if len(calls) == 2:
                act()
            return 0.0
        return clock

    def test_a_file_made_in_a_directory_that_did_not_exist_ends_the_wait(self):
        target = self.root / "later/deeper/done"

        def make():
            target.parent.mkdir(parents=True)
            atomic_file.write_text(target, "done")
        self.assertEqual(wait_until.wait(arguments(exists=target), clock=self.acting(make)),
                         (True, f"{target} exists"))

    def test_a_change_a_removal_and_an_ended_process_each_end_their_wait(self):
        written = self.root / "record"
        atomic_file.write_text(written, "before")

        def replace():
            atomic_file.write_text(written, "after")
        self.assertEqual(wait_until.wait(arguments(changes=written), clock=self.acting(replace)),
                         (True, f"{written} changed"))
        removed = self.root / "removed"
        atomic_file.write_text(removed, "here")
        self.assertEqual(wait_until.wait(arguments(gone=removed), clock=self.acting(removed.unlink)),
                         (True, f"{removed} is gone"))
        child = subprocess.Popen(["cat"], stdin=subprocess.PIPE)
        self.addCleanup(child.wait)
        self.assertEqual(wait_until.wait(arguments(pid=child.pid), clock=self.acting(child.stdin.close)),
                         (True, f"process {child.pid} has ended"))

    def test_the_timeout_ends_a_wait_whose_condition_never_holds(self):
        moments = iter((0.0, 601.0))
        self.assertEqual(wait_until.wait(arguments(exists=self.root / "absent"), clock=lambda: next(moments)),
                         (False, "none of the conditions held within 600 s"))


if __name__ == "__main__":
    unittest.main()
