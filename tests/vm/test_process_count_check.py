"""
Process-wide counters (allocated blocks, frozen objects, GC generations) shift with any thread's
allocations, making exact, diff, or margin checks flaky.
scripts/process_count_check.py (run via make tree-check) rejects unannotated test reads unless
justified.
"""

from __future__ import annotations

import unittest

from tree_check_test_support import ScannedPathsContractMixin, TreeCheckContractMixin
import process_count_check  # noqa: E402
from process_count_check import MARKER  # noqa: E402


class TheCheckerFindsProcessWideCounts(TreeCheckContractMixin, ScannedPathsContractMixin, unittest.TestCase):
    check_module = process_count_check
    default_path = "tests/vm/test_example.py"
    scanned_cases = [(
        ["tests/vm/test_scheduler_runtime.py", "tests/vm/notes.md",
         "scripts/scheduler_collector.py", "tools/fresh-install/fresh_install.py"],
        ["tests/vm/test_scheduler_runtime.py"],
    )]

    def test_a_read_of_a_process_wide_count_is_refused(self):
        # The collector's test failed once so: "977 not greater than or equal to 1000".
        self.assertEqual(self.found('''
            before = gc.get_freeze_count()
            while sys.getallocatedblocks() < target:
                pass
            young, middle, old = gc.get_count()
            self.assertEqual(gc.get_stats()[2]["collections"], 1)
            '''), ["before = gc.get_freeze_count()", "while sys.getallocatedblocks() < target:",
                   "young, middle, old = gc.get_count()", 'self.assertEqual(gc.get_stats()[2]["collections"], 1)'])

    def test_what_reads_no_process_wide_count_is_no_finding(self):
        self.assertEqual(self.found('''
            count = gc.get_freeze_count
            with mock.patch.object(gc, "get_freeze_count", counted):
                pass
            collector = Collector(blocks=lambda: self.blocks[0])
            self.assertNotIn(id(kept[0]), {id(value) for value in gc.get_objects()})
            gc.collect()
            '''), [])

    def test_a_read_saying_why_no_thread_moves_it_is_accepted_and_needs_a_reason(self):
        self.assertEqual(self.found(f'''
            # {MARKER} zero right after unfreeze, and frees cannot raise it
            self.assertEqual(gc.get_freeze_count(), 0)
            size = gc.get_freeze_count() // 2  # {MARKER} only sizes the work
            '''), [])
        self.assertEqual(self.found(f'''
            # {MARKER}
            first = gc.get_freeze_count()
            # {MARKER} a reason, but not for this line
            unrelated = 1
            second = sys.getallocatedblocks()
            '''), ["first = gc.get_freeze_count()", "second = sys.getallocatedblocks()"])

if __name__ == "__main__":
    unittest.main()
