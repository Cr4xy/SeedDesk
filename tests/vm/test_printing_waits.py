"""Guards against budget inversion under host load (seen at 2 fps in desktop/printing and 6 fps in
desktop/appearance, passing on quiet hosts): a fixed outer budget must not wrap an inventory read
whose own budget stretches with load.
"""

from __future__ import annotations

import os
from pathlib import Path
import sys
import unittest
from unittest import mock

ROOT = Path(__file__).resolve().parents[2]
sys.path.insert(0, str(ROOT / "scripts"))
sys.path.insert(0, str(ROOT / "tests/vm"))

import host_pressure  # noqa: E402
from vm_acceptance import interactive, printing_sources  # noqa: E402
from types import SimpleNamespace
from vm_acceptance.application_operations import ApplicationInstance
from vm_acceptance.configuration import Clock as OperationClock
from vm_acceptance.operation import Deadline, ObservationAuthority, OperationExpired, operation_scope
from vm_acceptance.scenario_runtime import scenario_budget
from vm_acceptance.ui_outcomes import WindowRef
from vm_acceptance.visual_constants import ACTION_OUTCOME_TIMEOUT  # noqa: E402


class Clock:

    def __init__(self) -> None:
        self.now = 1000.0

    def monotonic(self) -> float:
        return self.now

    def sleep(self, seconds: float) -> None:
        self.now += seconds


class PrintingOutcomeWaitTests(unittest.TestCase):
    def setUp(self) -> None:
        self.clock = Clock()
        self.operation_clock = OperationClock(self.clock.monotonic, self.clock.sleep)
        patch = mock.patch.object(interactive, "time", self.clock)
        patch.start()
        self.addCleanup(patch.stop)
        authority = ObservationAuthority()
        self.guest = SimpleNamespace(observation_authority=authority)
        self.window = WindowRef(ApplicationInstance("settings", "printing-session", 1,
                                                    None, 7, authority.capture()))
        host_pressure.reset_cache()
        self.addCleanup(host_pressure.reset_cache)

    def pinned(self, factor: str):
        patch = mock.patch.dict(os.environ, {host_pressure.PINNED_DILATION_VARIABLE: factor})
        patch.start()
        self.addCleanup(patch.stop)
        host_pressure.reset_cache()

    def find(self, text, *, button=False):
        # The actual runner factory supplies host dilation once. The private
        # reader receives only that remaining deadline and cannot inflate it.
        with operation_scope(Deadline.after(10000, dilate=False, clock=self.operation_clock), guest=self.guest):
            return printing_sources._printing_fragment(self.guest, self.window, text,
                scenario_budget(ACTION_OUTCOME_TIMEOUT), button=button)

    def waited(self, factor: str) -> tuple[float, list[float | None]]:
        self.pinned(factor)
        offered = []
        def inventory(guest, deadline_seconds=30.0, *, within_seconds=None):
            offered.append(within_seconds)
            self.clock.sleep(0.5)
            return {"session_id": "printing-session", "sources": [{
                "application_id": "settings", "window": 7, "build_id": "abc", "nodes": []}]}
        started = self.clock.now
        with mock.patch.object(interactive, "semantic_ui_inventory", inventory):
            with self.assertRaises(OperationExpired):
                self.find("never appears")
        return self.clock.now - started, offered

    def test_a_starved_guest_gets_the_budget_the_host_pressure_rule_grants(self):
        quiet, _ = self.waited("1")
        self.assertAlmostEqual(quiet, ACTION_OUTCOME_TIMEOUT, delta=1.0)
        loaded, _ = self.waited("4")
        self.assertAlmostEqual(loaded, ACTION_OUTCOME_TIMEOUT * 4, delta=1.0)

    def test_the_wait_adopts_the_shared_outcome_policy_rather_than_its_own(self):
        quiet, _ = self.waited("1")
        self.assertGreaterEqual(quiet, ACTION_OUTCOME_TIMEOUT - 1.0)

    def test_no_single_read_may_outlast_the_whole_wait(self):
        _, offered = self.waited("16")
        self.assertTrue(offered)
        self.assertTrue(all(value is not None for value in offered))
        self.assertLessEqual(max(offered), ACTION_OUTCOME_TIMEOUT * 16)
        self.assertGreater(len(offered), 1)
        self.assertLess(offered[-1], offered[0])

    def test_a_reported_node_is_answered_without_waiting_out_the_budget(self):
        self.pinned("1")
        node = {"role": "text", "label": "accepted the cancellation", "parent": None,
                "interaction": {"supports_press": False}}
        inventory = {"session_id": "printing-session", "sources": [{
            "application_id": "settings", "nodes": [node], "window": 7, "build_id": "abc"}]}
        started = self.clock.now
        with mock.patch.object(interactive, "semantic_ui_inventory", lambda guest, **kwargs: inventory):
            answer = self.find("accepted the")
        self.assertEqual(answer["provider_window"], 7)
        self.assertEqual(answer["provider_build_id"], "abc")
        self.assertEqual(self.clock.now, started)

    def test_a_button_fragment_ignores_a_node_that_cannot_be_pressed(self):
        self.pinned("1")
        inventory = {"session_id": "printing-session", "sources": [{
            "application_id": "settings", "window": 7, "build_id": "abc", "nodes": [{
                "role": "button", "parent": None, "label": "Cancel job 2",
                "interaction": {"supports_press": False}}]}]}
        with mock.patch.object(interactive, "semantic_ui_inventory", lambda guest, **kwargs: inventory):
            with self.assertRaises(OperationExpired):
                self.find("Cancel job 2", button=True)

    def test_an_ambiguous_fragment_names_the_rows_it_could_not_tell_apart(self):
        self.pinned("1")
        rows = [{"role": "button", "parent": None, "label": "SeedDeskFixture — " + address,
                 "interaction": {"supports_press": True}}
                for address in ("ipp://sink.local:8631/ipp/print", "ipps://sink.local:8631/ipp/print")]
        inventory = {"session_id": "printing-session", "sources": [{
            "application_id": "settings", "window": 7, "build_id": "abc", "nodes": rows}]}
        with mock.patch.object(interactive, "semantic_ui_inventory", lambda guest, **kwargs: inventory):
            with self.assertRaisesRegex(RuntimeError, r"ambiguous: 'SeedDeskFixture — ipp://sink\.local:8631/ipp/print', "
                                        r"'SeedDeskFixture — ipps://sink\.local:8631/ipp/print'$"):
                self.find("SeedDeskFixture —", button=True)

    def test_another_window_cannot_supply_a_status_or_queue_row(self):
        self.pinned("1")
        inventory = {"session_id": "printing-session", "sources": [{
            "application_id": "settings", "window": 8, "build_id": "abc", "nodes": [{
                "role": "text", "parent": None, "label": "accepted the cancellation",
                "interaction": {"supports_press": False}}]}]}
        with mock.patch.object(interactive, "semantic_ui_inventory", lambda guest, **kwargs: inventory):
            with self.assertRaises(OperationExpired):
                self.find("accepted the")


class SharedInventoryWaitTests(unittest.TestCase):

    def setUp(self) -> None:
        self.clock = Clock()
        patch = mock.patch.object(interactive, "time", self.clock)
        patch.start()
        self.addCleanup(patch.stop)
        host_pressure.reset_cache()
        self.addCleanup(host_pressure.reset_cache)

    def pinned(self, factor: str) -> None:
        patch = mock.patch.dict(
            os.environ, {host_pressure.PINNED_DILATION_VARIABLE: factor}
        )
        patch.start()
        self.addCleanup(patch.stop)
        host_pressure.reset_cache()

    def waited(self, factor: str) -> tuple[float, list[float | None]]:
        self.pinned(factor)
        offered: list[float | None] = []

        def inventory(guest, deadline_seconds=30.0, *, within_seconds=None):
            offered.append(within_seconds)
            self.clock.sleep(0.5)
            return {"sources": []}

        started = self.clock.now
        with mock.patch.object(interactive, "semantic_ui_inventory", inventory):
            with self.assertRaises(RuntimeError):
                interactive.wait_inventory_node(
                    object(), "settings", "button", "Apply", enabled=True
                )
        return self.clock.now - started, offered

    def test_the_shared_wait_stretches_with_host_pressure(self) -> None:
        quiet, _ = self.waited("1")
        self.assertAlmostEqual(quiet, ACTION_OUTCOME_TIMEOUT, delta=1.0)

        loaded, _ = self.waited("4")
        self.assertAlmostEqual(loaded, ACTION_OUTCOME_TIMEOUT * 4, delta=1.0)

    def test_each_read_is_bounded_by_what_is_left_of_the_wait(self) -> None:
        _, offered = self.waited("16")
        self.assertTrue(offered, "the helper never read the inventory")
        self.assertTrue(
            all(value is not None for value in offered),
            "a read was left to stretch its own budget past this loop's",
        )
        budget = ACTION_OUTCOME_TIMEOUT * 16
        self.assertLessEqual(max(offered), budget)
        self.assertGreater(len(offered), 1, "the helper stopped polling")
        self.assertLess(offered[-1], offered[0])


class InventoryReadBudgetTests(unittest.TestCase):

    def setUp(self) -> None:
        self.clock = Clock()
        patch = mock.patch.object(interactive, "time", self.clock)
        patch.start()
        self.addCleanup(patch.stop)
        host_pressure.reset_cache()
        self.addCleanup(host_pressure.reset_cache)

    def pinned(self, factor: str) -> None:
        patch = mock.patch.dict(
            os.environ, {host_pressure.PINNED_DILATION_VARIABLE: factor}
        )
        patch.start()
        self.addCleanup(patch.stop)
        host_pressure.reset_cache()

    def refusing_guest(self):

        class Guest:
            calls: list[str] = []

            def ssh(inner, command, *, check=True):
                inner.calls.append(command)
                inner_clock = self.clock
                inner_clock.sleep(0.1)
                return mock.Mock(
                    returncode=1,
                    stdout="",
                    stderr=interactive.INVENTORY_COLLECTION_BUSY,
                )

        guest = Guest()
        guest.calls = []
        return guest

    def waited_out(self, **keywords) -> float:
        guest = self.refusing_guest()
        started = self.clock.now
        with self.assertRaises(RuntimeError):
            interactive.semantic_ui_inventory(guest, **keywords)
        return self.clock.now - started

    def test_a_callers_allowance_is_used_as_given_rather_than_stretched_again(
        self,
    ) -> None:
        """A loop's remaining allowance is already stretched once; stretching it again pushes the
        read's deadline past the bounding loop, which is the inversion within_seconds removes.
        """
        self.pinned("8")
        self.assertAlmostEqual(self.waited_out(within_seconds=4.0), 4.0, delta=0.5)

    def test_the_written_budget_is_still_stretched_when_no_allowance_is_given(
        self,
    ) -> None:
        self.pinned("8")
        self.assertAlmostEqual(self.waited_out(deadline_seconds=3.0), 24.0, delta=0.5)

    def test_one_calls_own_bound_is_not_shortened_by_the_allowance(self) -> None:
        """A slow but healthy collector must not be killed with no answer.

        `INVENTORY_CALL_SECONDS` states how long the generation gets to answer
        one request; it is not a share of the caller's retry window.
        """
        self.pinned("1")
        guest = self.refusing_guest()
        with self.assertRaises(RuntimeError):
            interactive.semantic_ui_inventory(guest, within_seconds=2.0)
        bound = int(guest.calls[0].split("timeout ", 1)[1].split(None, 1)[0])
        self.assertEqual(bound, round(interactive.INVENTORY_CALL_SECONDS))
