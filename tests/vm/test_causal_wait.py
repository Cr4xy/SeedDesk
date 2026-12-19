"""Controlled clocks and event ordering for VM readiness and completion."""
from pathlib import Path
from contextlib import redirect_stdout
import io
import json
import sys
import tempfile
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
sys.path.insert(0, str(ROOT / "tests/vm"))
from vm_acceptance.causal_wait import ConditionExpired, await_condition, observe_action
from vm_acceptance import causal_trace
from vm_acceptance.causal_trace import ActionIdentity, ActionKind, ActionLedger, ActionOutcome
from vm_acceptance.causal_trace import activate_ledger, case_boundary, progress_boundary, progress_sample
from vm_acceptance.configuration import Clock
from vm_acceptance.margins import MarginKind, bounded_wait
from vm_acceptance.operation import Deadline, current_deadline, operation_scope
from vm_acceptance.wait_evidence import (MAX_WAIT_NOTES, WAIT_NOTES_OMITTED, wait_evidence,
                                         waiting_for)


class CausalWaitTests(unittest.TestCase):
    def test_a_missed_update_is_a_failure_at_its_boundary(self):
        now = [0.0]
        def sleep(seconds):
            now[0] += seconds
        with self.assertRaises(ConditionExpired) as failed:
            await_condition(lambda: "last-frame.ppm", lambda _: False,
                            boundary="chooser retirement", seconds=1, interval=.3,
                            clock=lambda: now[0], sleep=sleep)
        self.assertEqual(now[0], 1)
        self.assertEqual(failed.exception.last, "last-frame.ppm")
        self.assertIn("chooser retirement", str(failed.exception))

    def test_the_interval_is_kept_for_the_whole_dilated_deadline_under_a_parent(self):
        # Deadline margin must use the capped dilated deadline rather than nominal span: otherwise
        # clamped sleep became 0 s and a 10 s frame settle screendumped a loaded guest every few ms
        # for 90 s.
        from vm_acceptance import operation
        from vm_acceptance.configuration import Clock
        from vm_acceptance.operation import Deadline, operation_scope
        now = [0.0]
        slept = []
        def sleep(seconds):
            slept.append(seconds)
            now[0] += seconds
        clock = Clock(lambda: now[0], sleep)
        observations = [0]
        def observe():
            observations[0] += 1
            if observations[0] > 400:
                raise AssertionError("the wait is observing without sleeping its interval")
            return "frame"
        with mock.patch.object(operation, "dilation", lambda: 10.0), \
                operation_scope(Deadline(now[0] + 1000.0, clock)):
            with self.assertRaises(ConditionExpired):
                await_condition(observe, lambda _: False, boundary="pointer drawn",
                                seconds=10, interval=0.5, clock=clock.monotonic, sleep=sleep)
        self.assertEqual(now[0], 100.0)
        self.assertTrue(all(seconds == 0.5 for seconds in slept), slept[:5])
        self.assertEqual(len(slept), 200)

    def test_a_backed_off_wait_looks_again_soon_then_no_more_often_than_its_bound(self):
        # The point picker's caption usually shows within a tenth of a second;
        # a first look half a second later cost every click that half second.
        now = [0.0]
        slept = []
        def sleep(seconds):
            slept.append(seconds)
            now[0] += seconds
        with self.assertRaises(ConditionExpired):
            await_condition(lambda: "frame", lambda _: False, boundary="picker caption", seconds=3,
                            interval=0.05, max_interval=0.5, clock=lambda: now[0], sleep=sleep)
        # Looks at 0.05, 0.15, 0.35 and then on the half-second grid: never
        # later than sampling every half second would have looked.
        looks = [round(sum(slept[:index + 1]), 6) for index in range(6)]
        self.assertEqual(looks, [0.05, 0.15, 0.35, 0.5, 1.0, 1.5])
        self.assertTrue(all(seconds <= 0.5 for seconds in slept))
        with self.assertRaisesRegex(ValueError, "finite bound"):
            await_condition(lambda: None, bool, boundary="x", seconds=1, interval=0.5, max_interval=0.1)

    def test_batched_leave_and_enter_use_baselines_from_before_the_action(self):
        events = []
        actions = []
        def act():
            actions.append("move")
            events.extend(("Leave", "Enter"))
        def complete(before):
            return await_condition(lambda: events[before:], lambda value: value == ["Leave", "Enter"],
                                   boundary="pointer excursion", seconds=1,
                                   sleep=lambda _: self.fail("already-observed events must not wait"))
        self.assertEqual(observe_action(lambda: len(events), act, complete), ["Leave", "Enter"])
        self.assertEqual(actions, ["move"])

    def test_observation_errors_are_not_retried(self):
        calls = []
        def observe():
            calls.append(1)
            raise ValueError("broken transport")
        with self.assertRaisesRegex(ValueError, "broken transport"):
            await_condition(observe, bool, boundary="completion", seconds=1)
        self.assertEqual(calls, [1])

    def test_a_wait_that_slept_to_its_deadline_reports_its_boundary_not_a_starved_look(self):
        # Guards against ScreenCast waits in reload-vt reading the guest with 0.0003 s or 0.011 s
        # left, where the SSH timeout replaced the boundary failure and hid the client's last
        # published state.
        from vm_acceptance import operation
        for sliver in (0.0, 0.011):
            with self.subTest(sliver=sliver):
                now = [0.0]
                def sleep(seconds):
                    now[0] += seconds
                clock = Clock(lambda: now[0], sleep)
                def observe():
                    remaining = current_deadline().remaining
                    if remaining <= sliver:
                        now[0] += remaining
                        raise RuntimeError("guest command exceeded its deadline")
                    return {"phase": "streaming", "distinct_frames": 1}
                # Looks at 0, 0.33, 0.66 and 0.99: the last starts with 0.01 s.
                with mock.patch.object(operation, "dilation", lambda: 1.0), \
                        operation_scope(Deadline(now[0] + 1000.0, clock)):
                    with self.assertRaises(ConditionExpired) as failed:
                        await_condition(observe, lambda _: False, boundary="a changing stream",
                                        seconds=1, interval=0.33, clock=clock.monotonic, sleep=sleep)
                self.assertIn("a changing stream", str(failed.exception))
                self.assertIsInstance(failed.exception.__cause__, RuntimeError)
                self.assertEqual(failed.exception.last, {"phase": "streaming", "distinct_frames": 1})

    def test_an_operation_deadline_keeps_its_error_and_names_the_wait_and_its_evidence(self):
        # Met in mutator/window-control: a browser wait ran its
        # thirty minutes and was reported only as "operation deadline expired
        # at Guest.ssh", with nothing about what it waited for or last saw.
        from vm_acceptance import operation
        from vm_acceptance.operation import OperationExpired
        now = [0.0]
        def sleep(seconds):
            now[0] += seconds
        clock = Clock(lambda: now[0], sleep)
        def observe():
            current_deadline().check("Guest.ssh")
            return {"scroll_y": 0}
        with mock.patch.object(operation, "dilation", lambda: 1.0):
            with self.assertRaises(OperationExpired) as failed, \
                    operation_scope(Deadline(now[0] + 1.0, clock)):
                await_condition(observe, lambda _: False, boundary="the browser scrolls",
                                seconds=5, interval=0.3, clock=clock.monotonic, sleep=sleep)
        notes = getattr(failed.exception, "__notes__", [])
        self.assertEqual(len(notes), 1, notes)
        self.assertRegex(notes[0], r"^while waiting for the browser scrolls \(condition wait, "
                                   r"1(\.\d+)? s of its 1 s budget, at \S+\.wait\.call_\d+\); "
                                   r"last evidence: \{'scroll_y': 0\}$")

    def test_a_wait_whose_own_error_names_it_is_noted_only_by_the_waits_around_it(self):
        now = [0.0]
        def sleep(seconds):
            now[0] += seconds
        clock = Clock(lambda: now[0], sleep)
        with self.assertRaises(ConditionExpired) as failed, \
                waiting_for("the dialog to close", deadline=Deadline(5.0, clock)):
            await_condition(lambda: "open", lambda _: False, boundary="the dialog's title cleared",
                            seconds=1, interval=.3, clock=clock.monotonic, sleep=sleep)
        self.assertEqual(failed.exception.last, "open")
        notes = getattr(failed.exception, "__notes__", [])
        self.assertEqual(len(notes), 1, notes)
        self.assertTrue(notes[0].startswith("while waiting for the dialog to close (wait, "), notes)

    def test_progress_is_durable_and_bounded_before_failure_handling(self):
        import json
        with tempfile.TemporaryDirectory() as directory:
            progress = Path(directory) / "progress.jsonl"
            ledger = ActionLedger(limit=2, progress=progress)
            # Distinct sites: repeating one would fold into a single row.
            for site in range(5):
                ledger.retain(ledger.now(), ActionIdentity("case", "helper", f"site.call_{site}"),
                              ActionKind.STATE_OBSERVATION, ActionOutcome.OBSERVED, None)
            rows = [json.loads(row) for row in progress.read_text().splitlines()]
            self.assertEqual(sorted(row["sequence"] for row in rows), [4, 5])
            self.assertEqual(progress.stat().st_size, 2 * causal_trace.PROGRESS_ROW_BYTES)

    def test_named_wait_and_phase_survive_ring_wrap_without_tick_log_flood(self):
        now = [1000.0]
        sleeps = []
        def sleep(seconds):
            sleeps.append(seconds)
            now[0] += seconds
        clock = Clock(lambda: now[0], sleep)
        deadline = Deadline(1070.0, clock)
        ledger = ActionLedger(clock=clock.monotonic)
        output = io.StringIO()
        observations = []
        value = object()
        def observe():
            observations.append(value)
            # A distinct site each time, so the ring really wraps: one
            # repeated site would fold into a single row.
            ledger.retain(now[0], ActionIdentity("full.shutdown", "tick", f"tick.call_{len(observations)}"),
                          ActionKind.DEADLINE, ActionOutcome.ELAPSED, None)
            return value
        with redirect_stdout(output), activate_ledger(ledger), case_boundary("full", "shutdown"), \
                operation_scope(deadline), \
                progress_boundary("shutdown.refunit.await_released", clock=clock.monotonic, expires=deadline.expires):
            returned = await_condition(observe, lambda _: len(observations) == 601,
                boundary="private observed text must not be logged", condition_id="installed_unit.original_retirement",
                seconds=70, interval=.1, clock=clock.monotonic, sleep=sleep)
        self.assertIs(returned, value)
        self.assertEqual(len(observations), 601)
        self.assertEqual(len(sleeps), 600)
        self.assertTrue(all(seconds == .1 for seconds in sleeps))
        self.assertAlmostEqual(now[0], 1060.0)
        self.assertEqual(deadline.expires, 1070.0)
        self.assertGreater(ledger.snapshot()[1], 256)
        rows = [json.loads(line.removeprefix("VM progress ")) for line in output.getvalue().splitlines()]
        waits = [row for row in rows if row["kind"] == "wait"]
        self.assertEqual(waits[0]["event"], "begin")
        self.assertEqual(waits[-1]["event"], "end")
        self.assertLessEqual(len(waits), 4)
        self.assertTrue(any(row["event"] == "waiting" for row in waits))
        self.assertTrue(all(row["label"] == "installed_unit.original_retirement" for row in waits))
        self.assertTrue(all(row["phase"] == "shutdown.refunit.await_released" for row in waits))
        self.assertTrue(all(row["deadline_monotonic_s"] == 1070.0 for row in waits))
        self.assertEqual(waits[0]["budget_s"], 70.0)
        self.assertAlmostEqual(waits[-1]["remaining_s"], 10.0)
        self.assertNotIn("private observed text", output.getvalue())
        self.assertEqual([row["event"] for row in rows if row["label"] == "shutdown.refunit.await_released"],
                         ["begin", "end"])

    def test_progress_flushes_before_body_and_keeps_error_and_exit_identity(self):
        class Output(io.StringIO):
            flushed = 0
            def flush(self):
                self.flushed += 1
                super().flush()
        for error in (ValueError("private exception text"), SystemExit(17), KeyboardInterrupt()):
            output = Output()
            try:
                with redirect_stdout(output), activate_ledger(ActionLedger()), \
                        progress_boundary("shutdown.refunit.finish"):
                    self.assertEqual(output.flushed, 1)
                    self.assertIn('"event":"begin"', output.getvalue())
                    raise error
            except BaseException as caught:
                self.assertIs(caught, error)
            else:
                self.fail("the observer swallowed the original failure")
            rows = [json.loads(line.removeprefix("VM progress ")) for line in output.getvalue().splitlines()]
            self.assertEqual([row["event"] for row in rows], ["begin", "error"])
            self.assertEqual(rows[-1]["error_type"], type(error).__name__)
            self.assertNotIn("private exception text", output.getvalue())

    def test_broken_progress_output_preserves_success_and_no_retry_on_observation_error(self):
        class BrokenOutput:
            def write(self, text):
                raise OSError("closed log")
            def flush(self):
                raise OSError("closed log")
        sentinel = RuntimeError("original transport error")
        observed = mock.Mock(side_effect=sentinel)
        with redirect_stdout(BrokenOutput()), activate_ledger(ActionLedger()):
            result = object()
            with progress_boundary("shutdown.success"):
                actual = await_condition(lambda: result, bool, boundary="not logged", seconds=1)
            self.assertIs(actual, result)
            with self.assertRaises(RuntimeError) as failed:
                await_condition(observed, bool, boundary="not logged", seconds=1)
            self.assertIs(failed.exception, sentinel)
        observed.assert_called_once_with()

    def test_existing_sample_is_sparse_cached_on_error_and_projection_failures_are_inert(self):
        now = [0.0]
        output = io.StringIO()
        cause = RuntimeError("original error")
        try:
            with redirect_stdout(output), activate_ledger(ActionLedger()), \
                    progress_boundary("shutdown.wait", kind="wait", clock=lambda: now[0], expires=100) as progress:
                for index in range(601):
                    now[0] = index / 10
                    progress.waiting()
                    progress_sample("shutdown.core", lambda: {"records": index, "full_matches": 0})
                    progress_sample("shutdown.invalid", lambda: {"private": "must not escape"})
                    progress_sample("shutdown.broken", lambda: 1 / 0)
                raise cause
        except RuntimeError as caught:
            self.assertIs(caught, cause)
        else:
            self.fail("logging swallowed the original error")
        rows = [json.loads(line.removeprefix("VM progress ")) for line in output.getvalue().splitlines()]
        self.assertEqual([row["event"] for row in rows], ["begin", "observed", "waiting", "waiting", "error"])
        self.assertEqual(rows[1]["observed"]["values"], {"records": 0, "full_matches": 0})
        self.assertEqual(rows[-1]["observed"]["values"], {"records": 600, "full_matches": 0})
        self.assertNotIn("must not escape", output.getvalue())



class WaitEvidenceTests(unittest.TestCase):
    """A failure names the waits it interrupted and what each last saw."""

    def test_a_failure_inside_a_bounded_wait_names_it_its_budget_and_last_evidence(self):
        # Previously, desktop/printing reported only a pointer read's own
        # 0.1-second timeout, after a press had spent five minutes refused.
        now = [0.0]
        failure = RuntimeError("guest command exceeded its 0.115-second deadline")
        for description, head in (("the marker file", "while waiting for the marker file"),
                                  (None, "while waiting")):
            with self.subTest(description=description):
                with self.assertRaises(RuntimeError) as failed:
                    with bounded_wait(MarginKind.GUEST_PATH, 30.0, clock=lambda: now[0],
                                      description=description) as wait:
                        wait.evidence = "absent"
                        now[0] += 30.25
                        raise failure
                self.assertIs(failed.exception, failure)
                self.assertRegex(failure.__notes__[-1],
                                 "^" + head + r" \(guest_path_state wait, 30\.25 s of its 30 s budget, "
                                 r"at WaitEvidenceTests\.test_a_failure_inside_a_bounded_wait_\S+"
                                 r"\.wait\.call_\d+\); last evidence: absent$")

    def test_nested_waits_are_named_innermost_first_keeping_the_outermost(self):
        names = [f"step {index}" for index in range(MAX_WAIT_NOTES + 2)]
        failure = ValueError("the transport closed")

        def nest(remaining):
            if not remaining:
                raise failure
            with waiting_for(remaining[0]):
                nest(remaining[1:])

        with self.assertRaises(ValueError):
            nest(names)
        heads = [note.split(" (")[0] for note in failure.__notes__]
        kept = MAX_WAIT_NOTES - 1
        self.assertEqual(heads, [f"while waiting for {name}" for name in reversed(names[-kept:])]
                         + [WAIT_NOTES_OMITTED, f"while waiting for {names[0]}"])

    def test_evidence_reaches_only_the_innermost_open_wait(self):
        wait_evidence("no wait is open, so this goes nowhere")
        with waiting_for("the outer step") as outer:
            with waiting_for("the inner step") as inner:
                wait_evidence("deep")
            wait_evidence("shallow")
        self.assertEqual((inner.evidence, outer.evidence), ("deep", "shallow"))
        wait_evidence("after both closed")
        self.assertEqual(outer.evidence, "shallow")

    def test_cancellation_is_never_annotated_and_an_unnameable_wait_keeps_the_failure(self):
        with self.assertRaises(KeyboardInterrupt) as cancelled:
            with waiting_for("an interrupted step"):
                raise KeyboardInterrupt
        self.assertFalse(hasattr(cancelled.exception, "__notes__"))

        class Unprintable:
            def __str__(self):
                raise RuntimeError("evidence that cannot be printed")
        readings = iter((0.0,))
        def clock():
            # Fails after the start, as a clock torn down mid-run would.
            return next(readings)
        failure = OSError("the original failure")
        with self.assertRaises(OSError) as failed:
            with bounded_wait(MarginKind.CONDITION, 5.0, clock=clock) as wait:
                wait.evidence = Unprintable()
                raise failure
        self.assertIs(failed.exception, failure)
        self.assertTrue(failure.__notes__[-1].startswith("while waiting (condition wait, at "))
        self.assertTrue(failure.__notes__[-1].endswith("; last evidence: <unavailable>"))
