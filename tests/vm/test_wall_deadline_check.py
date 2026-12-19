"""Tests scripts/wall_deadline_check.py (run in every gate via make tree-check) and holds the repo
to it: added after SupervisorTests.tick_until in tests/vm/test_flake_hunt.py failed on busy
machines, refusing real-clock failure loops unless justified.
"""

from __future__ import annotations

import unittest

from tree_check_test_support import ScannedPathsContractMixin, TreeCheckContractMixin, UnreadableFileContractMixin
import wall_deadline_check  # noqa: E402
from wall_deadline_check import MARKER, PENDING, findings, gone, scanned, stale_findings  # noqa: E402

PATH = "tests/vm/test_some_wait.py"


class TheCheckerFindsRealTimeDeadlines(
    TreeCheckContractMixin, ScannedPathsContractMixin, UnreadableFileContractMixin, unittest.TestCase
):
    check_module = wall_deadline_check
    default_path = PATH
    repo_check_tracked_gone = True
    scanned_cases = [(
        [PATH, "scripts/flake_hunt.py", "tools/fresh-install/fresh_install.py",
         "tests/vm/vm_acceptance/audio_actor.py"],
        [PATH, "tests/vm/vm_acceptance/audio_actor.py"],
    )]
    unreadable_samples = (b"def f(:\n",)

    def test_a_loop_failing_inside_once_the_clock_passes_its_deadline_is_refused(self):
        self.assertEqual(self.found('''
            def tick_until(self, condition, what):
                deadline = time.monotonic() + dilated(60.0)
                while not condition():
                    if time.monotonic() > deadline:
                        self.fail(f"gave up waiting for {what}")
                    self.hunt.tick()
            def other():
                while True:
                    if time.time() >= limit:
                        raise TimeoutError("late")
                    poll()
            '''), ["while not condition():", "while True:"])

    def test_a_loop_on_the_clock_followed_by_a_failure_is_refused(self):
        self.assertEqual(self.found('''
            def wait(self):
                while time.monotonic() < deadline:
                    if ready():
                        return
                    poll()
                self.fail("never ready")
            def other(self):
                while time.monotonic() < deadline:
                    if ready():
                        break
                else:
                    raise AssertionError("never ready")
            '''), ["while time.monotonic() < deadline:", "while time.monotonic() < deadline:"])

    def test_a_fixture_clock_an_event_wait_and_a_plain_loop_are_no_finding(self):
        self.assertEqual(self.found('''
            def tick_until(self, condition, what):
                started = self.host.now
                while not condition():
                    if self.host.now - started > PATIENCE:
                        self.fail(what)
                    wait_until(ended, seconds=None, what="a run ending", exits=pids)
            def measured():
                while time.monotonic() < deadline:
                    samples.append(read())
                return samples
            def nested():
                while True:
                    def late():
                        if time.monotonic() > deadline:
                            raise TimeoutError
                    step(late)
            '''), [])

    def test_a_loop_saying_why_is_accepted_and_needs_a_reason(self):
        self.assertEqual(self.found(f'''
            def console(self):
                # {MARKER} the guest's serial console offers no event to wait on
                while True:
                    if time.monotonic() > deadline:
                        self.fail("no prompt")
            '''), [])
        self.assertEqual(self.found(f'''
            def console(self):
                # {MARKER}
                while True:
                    if time.monotonic() > deadline:
                        self.fail("no prompt")
            '''), ["while True:"])

    def test_the_pending_list_keeps_its_count_and_only_shrinks(self):
        path, count = sorted(PENDING.items())[0]
        loop = "def wait(self):\n    while True:\n        if time.monotonic() > deadline:\n            self.fail('late')\n"
        self.assertEqual(findings(path, (loop * count).encode()), [])
        self.assertEqual(len(findings(path, (loop * (count + 1)).encode())), count + 1)
        self.assertEqual(stale_findings({other: (loop * held).encode() for other, held in PENDING.items()}), [])
        self.assertEqual(stale_findings({}), [], "a tree without the listed files has nothing of them to convert")
        fewer = {other: (loop * held).encode() for other, held in PENDING.items()}
        fewer[path] = (loop * (count - 1)).encode()
        self.assertEqual([finding for _path, finding, _rule in stale_findings(fewer)],
                         [f"PENDING[{path!r}]: {count}, holds {count - 1}"])

    def test_a_listed_file_that_left_the_repository_is_gone(self):
        path = sorted(PENDING)[0]
        self.assertEqual(gone([path]), sorted(set(PENDING) - {path}))
        self.assertEqual(gone(list(PENDING)), [])

    def test_an_assertion_on_the_clock_inside_a_loop_is_refused(self):
        self.assertEqual(self.found('''
            def running_run(self):
                deadline = time.monotonic() + 30
                while True:
                    if ready():
                        return
                    self.assertLess(time.monotonic(), deadline, "never ready")
            def orphan(self):
                while Path("/proc/1").exists():
                    assert time.monotonic() < deadline, "never reaped"
            def measured(self):
                while pending:
                    self.assertEqual(pending.pop(), expected)
            '''), ["while True:", 'while Path("/proc/1").exists():'])

    def test_harness_code_raising_on_the_real_clock_is_refused_and_an_injected_clock_is_not(self):
        harness = "tests/vm/vm_acceptance/some_actor.py"
        self.assertEqual(scanned([harness]), [harness])
        self.assertEqual(self.found('''
            class Actor:
                def _remaining(self, end):
                    remaining = end - time.monotonic()
                    if remaining <= 0:
                        raise TimeoutError("the command exhausted its budget")
                    return remaining
                def _remaining_on_its_clock(self, end):
                    remaining = end - self.clock.monotonic()
                    if remaining <= 0:
                        raise TimeoutError("the command exhausted its budget")
                    return remaining
            ''', harness), ["if remaining <= 0:"])
        self.assertEqual(self.found('''
            def _remaining(end):
                # wall deadline: the guest's own budget, which no host test drives in process
                if end - time.monotonic() <= 0:
                    raise TimeoutError("late")
            ''', harness), [])

    def test_a_clock_read_into_a_name_in_the_loop_is_read_through_it(self):
        self.assertEqual(self.found('''
            def request(self):
                deadline = time.monotonic() + self.timeout
                while b"\\n" not in self.buffer:
                    remaining = deadline - time.monotonic()
                    if remaining <= 0 or not select.select([out], [], [], remaining)[0]:
                        raise ProbeError("no answer")
                    self.buffer.extend(os.read(fd, 4096))
            def unrelated(self):
                while pending:
                    size = len(pending)
                    if size > 3:
                        raise ValueError("too many")
                    pending.pop()
            '''), ['while b"\\n" not in self.buffer:'])


if __name__ == "__main__":
    unittest.main()
