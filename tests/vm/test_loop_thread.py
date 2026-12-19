from __future__ import annotations

import asyncio
import threading
import unittest

from loop_thread import LoopThread


class LoopThreadEnds(unittest.TestCase):
    def test_its_end_waits_for_the_threads_its_loop_handed_work_to(self):
        # The work is held until the loop's executor is shut down waiting for its threads, as asyncio.run shuts it
        # down: an end that only stops and closes the loop returns while that work still runs.
        entered, proceed, finished = threading.Event(), threading.Event(), threading.Event()
        self.addCleanup(proceed.set)
        def work():
            entered.set()
            proceed.wait()
            finished.set()
        running = LoopThread("fixture-loop")
        self.addCleanup(running.end)
        async def hand_over():
            await asyncio.to_thread(work)
        asyncio.run_coroutine_threadsafe(hand_over(), running.loop)
        entered.wait()
        executor = running.loop._default_executor
        shutdown = executor.shutdown
        def shutting(wait=True, **options):
            if wait:
                proceed.set()
            return shutdown(wait=wait, **options)
        executor.shutdown = shutting
        running.end()
        self.assertTrue(finished.is_set(), "the loop ended while a thread it handed work to still ran")
        self.assertTrue(running.loop.is_closed())
        self.assertFalse(running.thread.is_alive())

    def test_its_end_cancels_and_awaits_what_still_runs_on_it(self):
        running = LoopThread.in_test(self, "fixture-loop")
        ended = []
        async def waits_for_ever():
            try:
                await asyncio.get_running_loop().create_future()
            finally:
                ended.append("cleaned up")
        task = running.call(self._started(waits_for_ever))
        running.end()
        self.assertTrue(task.cancelled())
        self.assertEqual(ended, ["cleaned up"])

    @staticmethod
    async def _started(function):
        task = asyncio.get_running_loop().create_task(function())
        await asyncio.sleep(0)  # sleep: exempt one loop turn so the task reaches its await; no elapsed-time wait
        return task

    def test_it_ends_once_and_calls_back_into_its_loop(self):
        running = LoopThread.in_test(self, "fixture-loop")
        async def answer():
            return threading.current_thread().name
        self.assertEqual(running.call(answer()), "fixture-loop")
        self.assertFalse(running.ended)
        running.end()
        running.end()
        self.assertTrue(running.ended)


if __name__ == "__main__":
    unittest.main()
