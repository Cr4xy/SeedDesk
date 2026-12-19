#!/usr/bin/env python3
"""Prove capacity configuration raises floors without reducing host choices."""
from pathlib import Path
import sys
import tempfile
import unittest

sys.path.insert(0, str(Path(__file__).resolve().parents[2] / "scripts"))
import mutator_host_limits
import atomic_file


class MutatorHostLimitsTests(unittest.TestCase):
    def test_configuration_preserves_larger_limits_and_unlimited_pipe_capacity(self):
        with tempfile.TemporaryDirectory() as temporary:
            root = Path(temporary)
            for key, value in {
                "fs.inotify.max_user_instances": 128,
                "fs.inotify.max_user_watches": 2_000_000,
                "fs.pipe-user-pages-soft": 0,
            }.items():
                path = root / key.replace(".", "/")
                path.parent.mkdir(parents=True, exist_ok=True)
                atomic_file.write_text(path, str(value))
            configuration = mutator_host_limits.configuration(root)
            self.assertIn("fs.inotify.max_user_instances = 16384\n", configuration)
            self.assertIn("fs.inotify.max_user_watches = 2000000\n", configuration)
            self.assertIn("fs.pipe-user-pages-soft = 0\n", configuration)
            atomic_file.write_text(root / "fs/pipe-user-pages-soft", "16384")
            self.assertIn("fs.pipe-user-pages-soft = 262144\n", mutator_host_limits.configuration(root))

    def test_missing_or_malformed_live_limits_do_not_emit_a_partial_configuration(self):
        with tempfile.TemporaryDirectory() as temporary:
            with self.assertRaises(OSError):
                mutator_host_limits.configuration(Path(temporary))
