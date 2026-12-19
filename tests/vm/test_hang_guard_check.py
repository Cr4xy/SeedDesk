"""
Tests scripts/hang_guard_check.py (enforced in every gate by make tree-check).
Refuses asyncio wall-clock bounds in tests unless documented as hang-only guards (two scheduler
tests with 5 s wall limits failed on loaded build servers).
"""

from __future__ import annotations

import unittest

from tree_check_test_support import (
    CheckFinderMixin, ExistingCheckContractMixin, ScannedPathsContractMixin, TreeCheckContractMixin,
    UnreadableFileContractMixin,
)
import hang_guard_check  # noqa: E402
from hang_guard_check import MARKER  # noqa: E402

PATH = "tests/vm/test_scheduler_service.py"
LAYER = "tests/vm/vm_transport.py"


class TheCheckerFindsWallBounds(
    TreeCheckContractMixin, ScannedPathsContractMixin, UnreadableFileContractMixin,
    ExistingCheckContractMixin, unittest.TestCase
):
    check_module = hang_guard_check
    default_path = PATH
    scanned_cases = [
        ([PATH, "scripts/scheduler_service.py"], [PATH]),
        (["tests/vm/vm_transport.py", "tests/vm/vm_acceptance/guest.py", "tests/vm/portal_client.py",
          "scripts/scheduler_service.py", "tests/vm/vm_transport.txt"],
         ["tests/vm/vm_transport.py", "tests/vm/vm_acceptance/guest.py", "tests/vm/portal_client.py"]),
    ]
    unreadable_samples = (b"import asyncio\nasync def f(:\n",)
    existing_path = PATH
    existing_entry = PATH + "::Tests.test_old"
    existing_other_path = "tests/vm/test_other.py"
    existing_offending_source = '''
        import asyncio
        class Tests:
            async def test_old(self):
                await asyncio.wait_for(done.wait(), 5)
        '''
    existing_repaired_source = '''
        import asyncio
        class Tests:
            async def test_old(self):
                await done.wait()
        '''

    def test_every_bounded_asyncio_wait_is_refused(self):
        self.assertEqual(self.found('''
            import asyncio
            async def exercise():
                await asyncio.wait_for(failed.wait(), 5)
                await asyncio.wait_for(failed.wait(), timeout=LIMIT)
                await asyncio.wait({task}, timeout=60)
                async with asyncio.timeout(3):
                    pass
                async with asyncio.timeout_at(deadline):
                    pass
            '''), ["await asyncio.wait_for(failed.wait(), 5)", "await asyncio.wait_for(failed.wait(), timeout=LIMIT)",
                   "await asyncio.wait({task}, timeout=60)", "async with asyncio.timeout(3):",
                   "async with asyncio.timeout_at(deadline):"])

    def test_an_unbounded_wait_and_other_calls_are_no_finding(self):
        self.assertEqual(self.found('''
            import asyncio
            async def exercise():
                await asyncio.wait_for(failed.wait(), None)
                await asyncio.wait({task}, return_when=asyncio.FIRST_COMPLETED)
                async with asyncio.timeout(None):
                    pass
                await failed.wait()
                event.wait(5)
                process.communicate(timeout=5)
            '''), [])

    def test_a_hang_guard_saying_why_is_accepted_and_needs_a_reason(self):
        self.assertEqual(self.found(f'''
            import asyncio
            async def happened():
                # {MARKER} only a wait with no end reaches it
                await asyncio.wait(watched, timeout=GUARD, return_when=asyncio.FIRST_COMPLETED)
            '''), [])
        self.assertEqual(self.found(f'''
            import asyncio
            async def happened():
                # {MARKER}
                await asyncio.wait(watched, timeout=GUARD, return_when=asyncio.FIRST_COMPLETED)
            '''), ["await asyncio.wait(watched, timeout=GUARD, return_when=asyncio.FIRST_COMPLETED)"])


class TheCheckerFindsFixedCapsInTheVmLayer(CheckFinderMixin, unittest.TestCase):
    """QmpSession capped every monitor exchange at a fixed ten seconds inside an operation that still had
    minutes: on a loaded server a late screendump answer failed vm-full-protocols at 185.7 s of 300 s."""

    check_module = hang_guard_check
    default_path = LAYER

    def test_a_fixed_cap_is_refused(self):
        self.assertEqual(self.found('''
            class QmpSession:
                def _bound_exchange(self, boundary):
                    self._connection.settimeout(bounded_seconds(self.timeout, boundary))
                def connect(self):
                    connection.settimeout(operation.bounded_seconds(10.0, "QMP connection"))
                    ready(seconds=bounded_seconds(SCREENDUMP_READY_SECONDS, "screen publication"))
            '''), ['self._connection.settimeout(bounded_seconds(self.timeout, boundary))',
                   'connection.settimeout(operation.bounded_seconds(10.0, "QMP connection"))',
                   'ready(seconds=bounded_seconds(SCREENDUMP_READY_SECONDS, "screen publication"))'])

    def test_a_generous_cap_a_passed_budget_a_pause_and_a_quiet_window_are_no_finding(self):
        self.assertEqual(self.found('''
            def wait(seconds, transport):
                deadline = time.monotonic() + bounded_seconds(dilated(15.0), "transport readiness")
                deadline = time.monotonic() + bounded_seconds(seconds, "observer wait")
                time.sleep(bounded_seconds(0.05, "QMP listener readiness"))
                clock.sleep(bounded_seconds(min(0.25, transport.remaining), "SSH recovery"))
                seconds = bounded_seconds(QUIET_SECONDS, "journal observation", negative=True)
            '''), [])

    def test_a_hang_guard_saying_why_is_accepted(self):
        self.assertEqual(self.found(f'''
            def exchange(self):
                # {MARKER} a wedged monitor; the guest's end closes the socket first
                self._connection.settimeout(bounded_seconds(self.timeout, "QMP send"))
            '''), [])

    def test_the_tests_of_the_layer_may_call_the_cap_with_numbers(self):
        self.assertEqual(self.found('''
            def test_the_cap():
                assert bounded_seconds(60, "device") == 5
            ''', "tests/vm/test_operation_runtime.py"), [])


if __name__ == "__main__":
    unittest.main()
