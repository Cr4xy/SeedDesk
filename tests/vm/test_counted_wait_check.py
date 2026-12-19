"""Tests scripts/counted_wait_check.py (run by make tree-check in every gate) and holds the repo to
it: polling a fixed count races cross-thread/process work under load unless justified.
"""

from __future__ import annotations

import unittest

from tree_check_test_support import ScannedPathsContractMixin, TreeCheckContractMixin
import counted_wait_check  # noqa: E402
from counted_wait_check import MARKER  # noqa: E402


class TheCheckerFindsCountedWaits(TreeCheckContractMixin, ScannedPathsContractMixin, unittest.TestCase):
    check_module = counted_wait_check
    default_path = "tests/vm/test_t.py"
    scanned_cases = [(
        ["tests/vm/test_x.py", "tests/vm/helper.py",
         "apps/a/tests/fixture.py", "tools/fresh-install/test_footprint.py",
         "tools/fresh-install/fresh_install.py", "scripts/test_jobs.py", "scripts/gate.py",
         "tests/vm/vm_acceptance/keyboard.py", "tests/vm/vm_transport.py",
         "third-party/x/tests/t.py", "tests/vm/t.rs"],
        ["tests/vm/test_x.py", "tests/vm/helper.py",
         "apps/a/tests/fixture.py", "tools/fresh-install/test_footprint.py"],
    )]
    repo_failure_message = (
        f"wait for the event itself, or mark a real count with `{MARKER} <reason>` where it stands "
        "(scripts/counted_wait_check.py)"
    )

    def test_a_counted_range_that_leaves_early_is_refused(self):
        self.assertEqual(self.found("""
            async def f(self):
                for _ in range(2000):
                    await self.reconcile()
                    if self.closed():
                        break
            """), ["for _ in range(2000):"])
        # A named bound or a parameter such as turns is a count too, and a return leaves as a break does.
        self.assertEqual(self.found("""
            async def f(self, turns=100):
                for _ in range(turns):
                    if await self.settled():
                        return True
                return False
            """), ["for _ in range(turns):"])
        self.assertEqual(self.found("""
            def f(self):
                for attempt in range(1, ATTEMPTS + 1):
                    try:
                        return self.read()
                    except Conflict:
                        log(f"attempt {attempt} lost a race")
                        if attempt == ATTEMPTS:
                            raise
            """), ["for attempt in range(1, ATTEMPTS + 1):"])

    def test_a_counter_while_that_leaves_early_is_refused(self):
        self.assertEqual(self.found("""
            def f(self):
                turns = 0
                while turns < 500:
                    turns += 1
                    if self.ready():
                        break
                    self.poll()
            """), ["while turns < 500:"])

    def test_a_marked_loop_is_accepted_and_a_mark_needs_a_reason_directly_above(self):
        marked = f"""
            def f(self):
                # {MARKER} each turn is one synchronous pass the test runs;
                # the claim is in passes
                for _ in range(8):
                    if self.run_pass():
                        return
            """
        self.assertEqual(self.found(marked), [])
        self.assertEqual(self.found(f"""
            def f(self):
                for _ in range(8):  # {MARKER} each turn is one synchronous pass
                    if self.run_pass():
                        return
            """), [])
        self.assertEqual(self.found(f"""
            def f(self):
                # {MARKER}
                for _ in range(8):
                    if self.run_pass():
                        return
            """), ["for _ in range(8):"])
        self.assertEqual(self.found(f"""
            def f(self):
                # {MARKER} a reason
                x = 1
                for _ in range(8):
                    if self.run_pass():
                        return
            """), ["for _ in range(8):"])

    def test_real_iterations_and_searches_are_not_waits(self):
        # Runs out its count without leaving early: a real number of iterations.
        self.assertEqual(self.found("""
            async def f(self):
                for _ in range(3):
                    await self.one_pass()
            """), [])
        # The loop variable is data: a search over candidates, not the same look again.
        self.assertEqual(self.found("""
            def f(self, frame):
                for y in range(top, bottom):
                    if frame[y] == WHITE:
                        return y
            """), [])
        # Bounded by a collection, not a number.
        self.assertEqual(self.found("""
            def f(self, items):
                for index in range(len(items)):
                    if items[index]:
                        break
            """), [])
        # A counter moved by more than one turn is an offset, not a turn count.
        self.assertEqual(self.found("""
            def f(self, size):
                offset = 0
                while offset < size:
                    chunk = self.read(offset)
                    if not chunk:
                        break
                    offset += len(chunk)
            """), [])
        # An uncounted wait is what the rule asks for.
        self.assertEqual(self.found("""
            async def f(self):
                while not await self.closed():
                    await self.changed.wait()
            """), [])

    def test_an_early_exit_belongs_to_its_own_loop_and_function(self):
        # The break leaves the inner loop only, and the nested function's return is its own.
        self.assertEqual(self.found("""
            async def f(self):
                for _ in range(3):
                    async def passed():
                        return self.done()
                    for item in self.items():
                        if item:
                            break
                    await self.drive_until(passed)
            """), [])
        # A return from an inner loop, or a break in its else clause, leaves this one too.
        self.assertEqual(self.found("""
            async def f(self):
                for _ in range(9):
                    for item in await self.items():
                        if item:
                            return item
            """), ["for _ in range(9):"])
        self.assertEqual(self.found("""
            async def f(self):
                for _ in range(9):
                    for item in await self.items():
                        if not item:
                            break
                    else:
                        break
            """), ["for _ in range(9):"])
