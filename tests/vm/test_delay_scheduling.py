"""Exercise scheduling decisions independently of the timing observer."""
from __future__ import annotations

import hashlib
import json
from pathlib import Path
import tempfile
import unittest
from unittest import mock

from vm_acceptance.causal_trace import ActionIdentity, fixed_identity
from vm_acceptance.causal_wait import ConditionExpired, await_condition
from vm_acceptance.configuration import Clock
from vm_acceptance.operation import Deadline, OperationExpired, operation_scope
from vm_acceptance.light_observer import _ObservedScenarioTime
from vm_acceptance import repetition
from vm_acceptance.scheduling import DelayLane, RepetitionJitter, injecting_jitter, jitter_pause, sleep_for


class VirtualClock:
    def __init__(self):
        self.now = 0.0
        self.sleeps = []
        self.extra_delay = 0.0

    def monotonic(self):
        return self.now

    def sleep(self, seconds):
        self.sleeps.append(seconds)
        self.now += seconds + self.extra_delay


class SchedulingContracts(unittest.TestCase):
    def test_observed_and_plain_waits_have_the_same_schedule_and_verdict(self):
        def execute(observed, ready_at):
            clock = VirtualClock()
            sleeper = _ObservedScenarioTime(clock, "desktop").sleep if observed else clock.sleep
            jitter = RepetitionJitter("controlled-readiness", 10)
            try:
                with injecting_jitter(jitter), fixed_identity(ActionIdentity("desktop.fixture", "wait", "fixture.wait.call_1")):
                    with operation_scope(Deadline.after(.012, dilate=False, clock=Clock(clock.monotonic, sleeper))):
                        await_condition(lambda: clock.now >= ready_at, bool,
                                        boundary="fixture readiness", seconds=.012, interval=.001,
                                        clock=clock.monotonic, sleep=sleeper)
                outcome = "matched"
            except (OperationExpired, ConditionExpired):
                outcome = "expired"
            return outcome, clock.sleeps, jitter.draws, jitter.document()

        for ready_at, expected in ((.001, "matched"), (.020, "expired")):
            with self.subTest(ready_at=ready_at):
                plain = execute(False, ready_at)
                observed = execute(True, ready_at)
                self.assertEqual(plain, observed)
                self.assertEqual(plain[0], expected)
                self.assertEqual(plain[2], len(plain[1]))
                self.assertTrue(all(record["scheduled_seconds"] <= record["remaining_before_sleep_seconds"]
                                    for record in plain[3]["delays"]))

    def test_extra_read_only_polling_does_not_shift_future_input_delays(self):
        def input_delays(extra_polls):
            clock = VirtualClock()
            jitter = RepetitionJitter("one-trial", 10)
            with injecting_jitter(jitter):
                for _ in range(extra_polls):
                    with fixed_identity(ActionIdentity("desktop.fixture", "inventory", "fixture.inventory.call_1")):
                        sleep_for(.001, lane=DelayLane.OBSERVATION,
                                  clock=Clock(clock.monotonic, clock.sleep))
                with fixed_identity(ActionIdentity("desktop.fixture", "press", "fixture.press.call_2")):
                    for _ in range(3):
                        sleep_for(0, lane=DelayLane.INPUT, clock=Clock(clock.monotonic, clock.sleep))
            return [record["assigned_jitter_seconds"] for record in jitter.document()["delays"]
                    if record["lane"] == "input"]

        self.assertEqual(input_delays(0), input_delays(7))
        self.assertEqual(len(set(input_delays(0))), 3)

    def test_input_cannot_follow_a_delay_that_exhausted_its_operation(self):
        clock = VirtualClock()
        clock.extra_delay = 1.0  # The host wakes later than the requested sleep.
        sent = []
        jitter = RepetitionJitter("input-delay", 10)
        with injecting_jitter(jitter), self.assertRaises(OperationExpired):
            with operation_scope(Deadline.after(.1, dilate=False, clock=Clock(clock.monotonic, clock.sleep))):
                sleep_for(0, lane=DelayLane.INPUT, clock=Clock(clock.monotonic, clock.sleep))
                sent.append("input")
        self.assertEqual(sent, [])
        record = jitter.document()["delays"][0]
        self.assertLess(record["scheduled_seconds"], .1)
        self.assertGreater(record["elapsed_seconds"], .1)

    def test_input_entrypoint_inherits_the_operation_clock_and_refuses_expired_input(self):
        for deadline_seconds, extra_delay in ((.001, 0.0), (.1, 1.0)):
            with self.subTest(deadline=deadline_seconds, extra_delay=extra_delay):
                clock = VirtualClock()
                clock.extra_delay = extra_delay
                jitter = RepetitionJitter("actual-input-entrypoint", 1000)
                sent = []
                with injecting_jitter(jitter), self.assertRaises(OperationExpired):
                    with operation_scope(Deadline.after(
                        deadline_seconds, clock=Clock(clock.monotonic, clock.sleep)
                    )):
                        jitter_pause()
                        sent.append("input")
                self.assertEqual(sent, [])
                self.assertEqual(len(clock.sleeps), 1)
                record = jitter.document()["delays"][0]
                self.assertEqual(record["scheduled_seconds"], clock.sleeps[0])
                self.assertEqual(record["elapsed_seconds"], clock.now)
                self.assertGreaterEqual(clock.now, deadline_seconds)

    def test_observation_entrypoint_cannot_leave_its_parent_clock_behind(self):
        clock = VirtualClock()
        samples = []

        def observed():
            samples.append(clock.now)
            return len(samples) >= 3

        with self.assertRaises((OperationExpired, ConditionExpired)):
            with operation_scope(Deadline.after(.001, dilate=False, clock=Clock(clock.monotonic, clock.sleep))):
                await_condition(observed, bool, boundary="owned observation clock",
                                seconds=1, interval=.005)
        self.assertEqual(clock.sleeps, [.001])
        self.assertLess(len(samples), 3)

    def test_one_millisecond_budget_gets_one_clamped_delay_through_the_observer(self):
        clock = VirtualClock()
        observed = _ObservedScenarioTime(clock, "desktop")
        jitter = RepetitionJitter("audit", 10)
        with injecting_jitter(jitter), self.assertRaises(OperationExpired):
            with operation_scope(Deadline.after(.001, dilate=False, clock=Clock(clock.monotonic, observed.sleep))):
                sleep_for(.001, lane=DelayLane.OBSERVATION, clock=Clock(clock.monotonic, observed.sleep))
        self.assertEqual(clock.sleeps, [.001])
        self.assertEqual(jitter.draws, 1)

    def test_explicit_and_input_pauses_share_the_same_owner(self):
        jitter = RepetitionJitter("owned-pauses", 1)
        with injecting_jitter(jitter):
            jitter.pause()
            jitter_pause()
        self.assertEqual(jitter.draws, 2)
        records = jitter.document()["delays"]
        self.assertEqual([r["lane"] for r in records], ["input", "input"])
        self.assertEqual([r["requested_seconds"] for r in records], [0, 0])

    def test_bounded_schedule_survives_success_without_expanding_the_receipt(self):
        clock = VirtualClock()
        jitter = RepetitionJitter("retained-trial", 10)
        with injecting_jitter(jitter):
            for _ in range(jitter.TRACE_LIMIT + 4):
                sleep_for(0, lane=DelayLane.INPUT, clock=Clock(clock.monotonic, clock.sleep))
        outcome = repetition.RepetitionOutcome(index=2, outcome=repetition.PASSED, seed=jitter.seed,
                                               profile=repetition.machine_profile("paced"))
        with tempfile.TemporaryDirectory() as directory:
            record_root = Path(directory) / "records"
            with mock.patch.object(repetition, "repetition_record_directory", return_value=record_root):
                repetition._retain_schedule(outcome, jitter, Path(directory) / "disposable")
            receipt = outcome.dictionary()
            self.assertLess(len(json.dumps(receipt)), 1000)
            data = (record_root / receipt["schedule"]["file"]).read_bytes()
            self.assertEqual(hashlib.sha256(data).hexdigest(), receipt["schedule"]["sha256"])
            document = json.loads(data)
            self.assertEqual(document["omitted"], 4)
            self.assertEqual(len(document["delays"]), jitter.TRACE_LIMIT)
            self.assertEqual(document["delays"][-1]["sequence"], jitter.TRACE_LIMIT + 4)
