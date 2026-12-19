"""
Tests `scripts/diverted_sleep_check.py` (`make tree-check`): an event-driven stand-in `sleep` serves
every sleeper on that clock and lets load pick the winner.
Refuses such sleeps unless they name their target task or carry a written reason.
"""

from __future__ import annotations

import unittest

from tree_check_test_support import TreeCheckContractMixin, UnreadableFileContractMixin
import diverted_sleep_check  # noqa: E402
from diverted_sleep_check import MARKER  # noqa: E402


class TheCheckerFindsDivertedSleeps(TreeCheckContractMixin, UnreadableFileContractMixin, unittest.TestCase):
    check_module = diverted_sleep_check
    default_path = "tests/vm/test_t.py"
    unreadable_samples = (b"async def sleep(:\n",)
    repo_failure_message = (
        "name the task a stand-in sleep is for (asyncio.current_task()), or mark a clock "
        f"only one task sleeps on with `{MARKER} <reason>` (scripts/diverted_sleep_check.py)"
    )

    def test_a_stand_in_sleep_that_ends_on_an_event_for_every_sleeper_is_refused(self):
        # lose_host's stand-in as it was: any task sleeping on the monitor's clock waited for the host.
        self.assertEqual(self.found("""
            async def lose_host(self):
                class Unreachable:
                    def monotonic(self):
                        return original.monotonic()
                    async def sleep(self, seconds):
                        await reachable.wait()
                        monitor.clock = original
                monitor.clock = Unreachable()
            """), ["async def sleep(self, seconds):"])
        self.assertEqual(self.found("""
            async def sleep(seconds):
                async with condition:
                    await condition.wait()
            class Gate:
                async def sleep(self, seconds):
                    await asyncio.wait([self.opened], return_when=asyncio.FIRST_COMPLETED)
            """), ["async def sleep(seconds):", "async def sleep(self, seconds):"])

    def test_a_sleep_that_names_its_sleeper_is_accepted(self):
        self.assertEqual(self.found("""
            class Unreachable:
                async def sleep(self, seconds):
                    if asyncio.current_task() is not monitor._task:
                        await original.sleep(seconds)
                        return
                    monitor.clock = original
                    await reachable.wait()
            """), [])

    def test_sleeps_that_end_on_time_are_not_diverted(self):
        self.assertEqual(self.found("""
            class AnnouncingClock(ManualClock):
                async def sleep(self, seconds):
                    self.slept.set()
                    await super().sleep(seconds)
            class Recording:
                async def sleep(self, seconds):
                    slept.append(seconds)
            class Clock:
                async def sleep(self, seconds):
                    future = asyncio.get_running_loop().create_future()
                    self.sleepers.append((self.now + seconds, future))
                    await future
            """), [])
        # A wait inside a nested function is that function's, not the sleep's.
        self.assertEqual(self.found("""
            class Clock:
                async def sleep(self, seconds):
                    async def later():
                        await self.event.wait()
                    self.pending.append(later)
                    await super().sleep(seconds)
            """), [])

    def test_a_marked_sleep_is_accepted_and_a_mark_needs_a_reason_directly_above(self):
        self.assertEqual(self.found(f"""
            class Held:
                # {MARKER} the retry lane is the only task
                # this clock ever serves
                async def sleep(self, seconds):
                    await self.release.wait()
            """), [])
        self.assertEqual(self.found(f"""
            class Held:
                async def sleep(self, seconds):  # {MARKER} only the retry lane sleeps here
                    await self.release.wait()
            """), [])
        self.assertEqual(self.found(f"""
            class Held:
                # {MARKER}
                async def sleep(self, seconds):
                    await self.release.wait()
            """), ["async def sleep(self, seconds):"])
