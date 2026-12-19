"""Tests scripts/stage_name_check.py and enforces it via make tree-check: patterns matching
atomic_file stage names can delete a live writer's stage unless exempted with a reason.
"""

from __future__ import annotations

import unittest

from tree_check_test_support import ScannedPathsContractMixin, TreeCheckContractMixin
import stage_name_check  # noqa: E402
from stage_name_check import MARKER  # noqa: E402


class TheCheckerFindsStagePatterns(TreeCheckContractMixin, ScannedPathsContractMixin, unittest.TestCase):
    check_module = stage_name_check
    default_path = "scripts/example.py"
    scanned_cases = [(
        ["scripts/scheduler_outputs.py", "tools/fresh-install/fresh_install.py",
         "scripts/atomic_file.py", "scripts/stage_name_check.py", "tests/vm/test_x.py",
         "tools/x/tests/helper.py", "tools/x/test_y.py", "scripts/test_jobs.py",
         "crates/a/build.py", "scripts/third-party/x/y.py", "scripts/notes.txt"],
        ["scripts/scheduler_outputs.py", "tools/fresh-install/fresh_install.py", "scripts/test_jobs.py"],
    )]

    def test_a_pattern_that_removes_stages_is_refused(self):
        # The proof collection that took a live retention's stage matched it so.
        self.assertEqual(self.found(r'''
            STAGE = re.compile(r"\.[0-9a-f]{64}\.json\.[0-9a-f]{12}\.partial")
            def sweep(directory):
                for entry in os.scandir(directory):
                    if entry.name.startswith(".") and entry.name.endswith(".partial"):
                        os.unlink(entry.path)
            '''), [r'STAGE = re.compile(r"\.[0-9a-f]{64}\.json\.[0-9a-f]{12}\.partial")',
                   'if entry.name.startswith(".") and entry.name.endswith(".partial"):'])

    def test_a_pattern_saying_why_no_live_writer_is_touched_is_accepted_and_needs_a_reason(self):
        self.assertEqual(self.found(rf'''
            # {MARKER} every writer of this directory holds the lock held here
            STAGE = re.compile(r"\.[0-9a-f]{{12}}\.partial")
            SKIP = name.endswith(".partial")  # {MARKER} only skipped, never removed
            '''), [])
        # A mark without a reason, or one separated from the pattern by code, is no exemption.
        self.assertEqual(self.found(rf'''
            # {MARKER}
            STAGE = re.compile(r"\.[0-9a-f]{{12}}\.partial")
            # {MARKER} a reason, but not for this line
            other = 1
            SKIP = name.endswith(".partial")
            '''), [r'STAGE = re.compile(r"\.[0-9a-f]{12}\.partial")', 'SKIP = name.endswith(".partial")'])

    def test_a_writer_naming_its_own_stage_is_no_pattern(self):
        self.assertEqual(self.found('''
            stage = target.with_name(f".{target.name}.{secrets.token_hex(6)}.partial")
            temporary = ".result-" + token + ".partial"
            partial = root / "source.partial"
            done = name.endswith(".json")
            '''), [])

if __name__ == "__main__":
    unittest.main()
