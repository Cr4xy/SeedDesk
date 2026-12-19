"""Guards scripts/loop_thread_check.py (run by make tree-check), preventing races like the
capture-composition failure where loop.stop()/loop.close() left executor threads running during
cleanup. Custom event-loop threads are banned outside tests/vm/loop_thread.py.
"""

from __future__ import annotations

import textwrap
import unittest

from tree_check_test_support import ROOT, ScannedPathsContractMixin, TreeCheckContractMixin
import loop_thread_check as check  # noqa: E402

PATH = "tests/vm/test_fixture.py"


def _lines(source: str, path: str = PATH) -> list[str]:
    return [finding for finding, _rule in check.findings(path, textwrap.dedent(source).encode())]


def _forever(line: int, path: str = PATH) -> str:
    return f"{path}:{line}: runs an event loop until another thread stops it (run_forever), not through LoopThread"


def _by_hand(line: int, path: str = PATH) -> str:
    return (f"{path}:{line}: runs an event loop by hand (run_until_complete), whose close does not wait for the "
            "threads it handed work to")


def _started(line: int, path: str = PATH) -> str:
    return f"{path}:{line}: starts a thread that runs an event loop (asyncio.run), not through LoopThread"


def _subclass(line: int, path: str = PATH) -> str:
    return f"{path}:{line}: a Thread subclass whose run runs an event loop (asyncio.run), not through LoopThread"


class ALoopEndedByHandIsRefused(unittest.TestCase):
    def test_the_met_case_is_refused_by_name(self):
        self.assertEqual(_lines('''
            import asyncio, threading
            class CaptureCompositionTests:
                def setUp(self):
                    self.loop = asyncio.new_event_loop()
                    self.thread = threading.Thread(target=self.loop.run_forever, name="capture-runtime")
                    self.thread.start()
        '''), [_forever(6)])

    def test_a_loop_run_by_hand_on_the_test_s_own_thread_and_closed_is_refused(self):
        # The same defect without a thread of its own: loop.close() shuts its executor down without waiting.
        self.assertEqual(_lines('''
            import asyncio, unittest
            class Composition(unittest.TestCase):
                def setUp(self):
                    loop = asyncio.new_event_loop()
                    self.addCleanup(loop.close)
                    loop.run_until_complete(runtime.start())
        '''), [_by_hand(7)])

    def test_every_way_of_running_a_loop_on_a_started_thread_is_refused(self):
        self.assertEqual(_lines('''
            import asyncio, functools, threading, _thread
            from threading import Thread
            def runs(loop, work):
                loop.run_until_complete(work())
            class Fixture:
                def serve(self):
                    asyncio.run(self.main())
                def start(self, loop, work):
                    Thread(target=asyncio.run, args=(work(),)).start()
                    threading.Thread(target=loop.run_until_complete, args=(work(),)).start()
                    threading.Thread(target=functools.partial(asyncio.run, work())).start()
                    threading.Thread(target=lambda: loop.run_until_complete(work())).start()
                    threading.Thread(target=runs, args=(loop, work)).start()
                    threading.Thread(target=self.serve).start()
                    threading.Thread(None, asyncio.run).start()
                    _thread.start_new_thread(asyncio.run, (work(),))
        '''), [_by_hand(5), _started(10), _by_hand(11), _started(12), _by_hand(13), _started(15), _started(16),
               _started(17)])

    def test_a_partial_of_a_helper_an_executor_s_submit_and_a_thread_subclass_are_refused(self):
        self.assertEqual(_lines('''
            import asyncio, concurrent.futures, functools, threading
            def serve(work):
                asyncio.run(work())
            class Serving(threading.Thread):
                def run(self):
                    asyncio.run(self.work())
            def start(loop, work):
                threading.Thread(target=functools.partial(serve, work)).start()
                concurrent.futures.ThreadPoolExecutor(1).submit(asyncio.run, work())
                concurrent.futures.ThreadPoolExecutor(1).submit(serve, work)
                loop.run_in_executor(None, asyncio.run, work())
        '''), [_subclass(6), _started(9), _started(10), _started(11), _started(12)])

    def test_a_loop_run_forever_is_refused_wherever_it_stands(self):
        self.assertEqual(_lines('''
            import asyncio, concurrent.futures
            class Runner(threading.Thread):
                def run(self):
                    self.loop.run_forever()
            def start(loop):
                concurrent.futures.ThreadPoolExecutor(1).submit(loop.run_forever)
        '''), [_forever(5), _forever(7)])

    def test_a_loop_asyncio_ends_on_the_test_s_own_thread_is_not_refused(self):
        self.assertEqual(_lines('''
            import asyncio, threading
            def test(work):
                asyncio.run(work())
                with asyncio.Runner() as runner:
                    runner.run(work())
                threading.Thread(target=print).start()
                threading.Thread(target=lambda: print("asyncio.run")).start()
        '''), [])


class TheFixtureIsToldApartByWhatItIs(TreeCheckContractMixin, ScannedPathsContractMixin, unittest.TestCase):
    check_module = check
    repo_include_path = True
    scanned_cases = [(
        ["scripts/sdscheduler_client.py", "tests/vm/loop_thread.py",
         "tests/vm/test_loop_thread.py", "tools/x/test_y.py"],
        ["tests/vm/loop_thread.py", "tests/vm/test_loop_thread.py", "tools/x/test_y.py"],
    )]

    def test_the_fixture_runs_its_loop_until_it_ends_it_and_nowhere_else(self):
        source = (ROOT / check.FIXTURE).read_text()
        self.assertIn("run_forever", source)
        self.assertEqual(_lines(source, check.FIXTURE), [])
        # Only LoopThread._run of the module at FIXTURE may run a loop until it is stopped: the same text under any
        # other path is refused, and so is a run_forever anywhere else in that module.
        self.assertEqual(len(_lines(source, "tests/vm/another_fixture.py")), 1)
        added = source + "\n\ndef elsewhere(loop):\n    loop.run_forever()\n"
        self.assertEqual(_lines(added, check.FIXTURE), [_forever(len(added.splitlines()), check.FIXTURE)])


if __name__ == "__main__":
    unittest.main()
