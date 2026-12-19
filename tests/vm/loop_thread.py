"""Runs an in-process service loop on its own thread and shuts it down like asyncio.Runner.close
(cancelling tasks, closing asyncgens, awaiting default executor threads without a time limit),
preventing background to_thread/run_in_executor work from racing test cleanup (Directory not empty:
'seeddesk'). Enforced by scripts/loop_thread_check.py.
"""

from __future__ import annotations

import asyncio
import threading


class LoopThread:

    def __init__(self, name: str):
        self.loop = asyncio.new_event_loop()
        self.thread = threading.Thread(target=self._run, name=name, daemon=True)
        self.thread.start()  # real thread: the loop of an in-process service that code under test waits for synchronously

    @classmethod
    def in_test(cls, test, name: str) -> "LoopThread":
        running = cls(name)
        test.addCleanup(running.end)
        return running

    def _run(self) -> None:
        asyncio.set_event_loop(self.loop)
        self.loop.run_forever()

    def call(self, coroutine):
        return asyncio.run_coroutine_threadsafe(coroutine, self.loop).result()

    @property
    def ended(self) -> bool:
        return self.loop.is_closed()

    def end(self) -> None:
        """End the loop as `asyncio.run` does, once; a second call does nothing."""
        if self.loop.is_closed():
            return
        async def drained():
            current = asyncio.current_task()
            tasks = [task for task in asyncio.all_tasks() if task is not current]
            for task in tasks:
                task.cancel()
            await asyncio.gather(*tasks, return_exceptions=True)
            await self.loop.shutdown_asyncgens()
            await self.loop.shutdown_default_executor()
        try:
            self.call(drained())
        finally:
            self.loop.call_soon_threadsafe(self.loop.stop)
            self.thread.join()
            self.loop.close()
