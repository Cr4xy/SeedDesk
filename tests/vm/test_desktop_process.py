"""Exercise worker discovery against real child processes and executable paths."""
from __future__ import annotations

from contextlib import ExitStack, contextmanager
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest

from vm_acceptance.desktop_process import DESKTOP_WORKER_PROBE


@contextmanager
def worker(root, relative):
    executable = root / relative
    executable.parent.mkdir(parents=True, exist_ok=True)
    shutil.copy2("/bin/sleep", executable)
    child = subprocess.Popen([str(executable), "infinity"])
    try:
        yield child
    finally:
        child.terminate()
        child.wait(timeout=5)


class DesktopProcessTests(unittest.TestCase):
    def probe(self, root):
        return subprocess.run([sys.executable, "-c", DESKTOP_WORKER_PROBE,
                               str(os.getpid()), str(root)],
                              capture_output=True, text=True, timeout=5)

    def test_identifies_original_and_reloaded_workers_among_other_children(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            with worker(root, "unrelated/seeddesk-desktop"):
                for relative in ("seeddesk-desktop", "generation-snapshots/candidate-lease/seeddesk-desktop"):
                    with self.subTest(relative=relative), worker(root, relative) as child:
                        result = self.probe(root)
                        self.assertEqual(result.returncode, 0, result.stderr)
                        self.assertEqual(result.stdout.strip(), str(child.pid))

    def test_missing_or_competing_workers_are_explicit_failures(self):
        with tempfile.TemporaryDirectory() as directory, ExitStack() as stack:
            root = Path(directory)
            missing = self.probe(root)
            self.assertNotEqual(missing.returncode, 0)
            self.assertIn("found 0", missing.stderr)
            stack.enter_context(worker(root, "seeddesk-desktop"))
            stack.enter_context(worker(root, "generation-snapshots/candidate-lease/seeddesk-desktop"))
            competing = self.probe(root)
            self.assertNotEqual(competing.returncode, 0)
            self.assertIn("found 2", competing.stderr)
