"""Actual shortcut approval operations under delayed consumer observations."""
from contextlib import ExitStack
import copy
import unittest
from unittest import mock

from vm_acceptance import application_shortcuts, interactive, scenario_driver
from vm_acceptance.causal_wait import ConditionExpired
from vm_acceptance.configuration import Clock
from vm_acceptance.operation import (Deadline, ObservationAuthority, OperationExpired,
                                     StaleObservation, operation_scope)
from vm_acceptance.semantic_operations import AimedPoint, AmbiguousControl, ChangedProvider
from vm_acceptance.operation_executor import CaseLedger, IncompleteOperation, OperationExecutor, ScenarioContext
from vm_acceptance.shortcut_fixtures import ShortcutClient, ShortcutState
from vm_acceptance.ui_outcomes import ReceiverObservation, ReceiverRef, UnsupportedOutcome


class ShortcutWorld:
    """Keep the real executor, outcome evaluator and control resolver on one clock."""

    selected_message = "Combination selected. Save to apply these choices."
    capture_message = "Press a combination. Escape cancels capture. Reload and console keys keep their permanent meanings."

    def __init__(self):
        self.now = 0.0
        self.clock = Clock(self.monotonic, self.sleep)
        self.observation_authority = ObservationAuthority()
        self.application = "SeedTerm (seedterm)"
        self.expected = "Ctrl+F9"
        self.assigned = "Unbound"
        self.message = "Choose which actions may work while another window has focus."
        self.capture = False
        self.pending = []
        self.events = []
        self.saved = []
        self.snapshots = []
        self.confirmations = []
        self.phase = "approving"
        self.target = None
        self.fault = None
        self.foreign = None
        self.chosen = False
        self.hidden = False
        # Where the adapter's real withdrawal put the pointer.
        self.withdrawals = []

    def monotonic(self):
        return self.now

    def sleep(self, seconds):
        self.now += seconds

    def advance(self):
        self.sleep(.01)
        ready = [item for item in self.pending if item[0] <= self.now]
        self.pending = [item for item in self.pending if item[0] > self.now]
        for _, action in ready:
            action()

    def choose(self):
        self.chosen = True
        self.assigned = "Ctrl+F8" if self.fault == "wrong-draft" else self.expected
        self.message = self.selected_message

    def finish(self):
        self.phase = "bound"
        self.hidden = True

    def inventory(self, guest, **kwargs):
        self.advance()
        self.snapshots.append((self.assigned, self.capture, self.message))
        whole = {"spans": [{"rectangle": {"x": 0, "y": 0, "width": 2000, "height": 1000}}]}
        nodes = [{"parent": None, "role": "output", "label": "Output", "sources": [],
                  "interaction": {}, "region": whole},
                 # The prompt stands over the whole output: no bar and no
                 # background are in the inventory while it does.
                 {"parent": 0, "role": "overlay", "label": "Application shortcut approval",
                  "sources": [], "interaction": {}, "region": whole},
                 {"parent": 1, "role": "dialog", "label": "Application shortcuts",
                  "sources": [], "interaction": {}, "region": {"spans": [{"rectangle": {
                      "x": 50, "y": 50, "width": 1100, "height": 200}}]}}]
        app = "Another application" if self.foreign == "application" else self.application
        action = "Another action" if self.foreign == "action" else "Push to talk"
        labels = [("button", label) for label in ("Press shortcut", "Use suggestion", "Reassign", "Save")]
        labels.extend(("text", label) for label in (
            f"Application: {app}", f"Action 1 of 1: {action}",
            f"Assigned: {self.assigned}", self.message[:96].strip()))
        for index, (role, label) in enumerate(labels):
            nodes.append({"parent": 2, "role": role, "label": label,
                "sources": [{"file": "shortcut-fixture.rs", "line": index + 1}],
                "interaction": {"enabled": True, "supports_press": role == "button",
                                "focused": self.capture if label == "Press shortcut" else False},
                "region": {"spans": [{"rectangle": {
                    "x": 100 + index * 120, "y": 100, "width": 100, "height": 30}}]}})
            if role == "text" and label.startswith("Assigned: "):
                nodes[-1]["control_id"] = "shortcut-prompt-assigned"
            elif role == "text" and label == self.message[:96].strip():
                nodes[-1]["control_id"] = "shortcut-prompt-message"
        if self.chosen and self.foreign == "ancestor":
            nodes[1]["label"] = "A different approval surface"
        if self.chosen and self.fault == "duplicate-assignment":
            nodes.append(copy.deepcopy(nodes[-2]))
        return {"session_id": "replacement" if self.chosen and self.foreign == "session" else "session",
            "sources_complete": True, "sources": [{"application_id": "seeddesk-desktop",
                "window": None, "build_id": "replacement" if self.chosen and self.foreign == "build" else "build",
                "status": "truncated", "nodes_complete": False,
                "nodes": [nodes[0], {"parent": 0, "role": "background", "label": "Desktop background",
                                     "sources": [], "interaction": {}, "region": whole}]
                         if self.hidden else nodes}]}

    def position(self, guest, node):
        self.target = node["label"]
        rectangle = node["region"]["spans"][0]["rectangle"]
        return AimedPoint(rectangle["x"] + 50, rectangle["y"] + 15)

    def confirm(self, guest, app, node, deadline, inventory=None):
        self.confirmations.append(node["label"])
        if node["label"] == "Save" and self.fault == "changed-in-save-picker":
            self.assigned = "Ctrl+y"
            self.capture = True
            self.message = self.capture_message
        elif node["label"] == "Save" and self.fault in (
                "wrong-application-in-save-picker", "wrong-action-in-save-picker"):
            self.foreign = "application" if self.fault == "wrong-application-in-save-picker" else "action"
        return True

    def click(self, guest, **kwargs):
        self.events.append(self.target)
        if self.target == "Use suggestion":
            if self.fault != "inert-choice":
                self.pending.append((self.now + .25, self.choose))
            if self.foreign == "epoch":
                self.pending.append((self.now + .25, self.observation_authority.invalidate))
        elif self.target == "Save":
            self.saved.append((self.assigned, self.capture, self.message))
            if self.fault != "inert-save":
                self.pending.append((self.now + .25, self.finish))
        else:
            raise AssertionError(f"unexpected shortcut action: {self.target}")
        if self.fault == "lost-ack":
            raise TimeoutError("input acknowledgement was lost after delivery")

    def observe_desktop(self):
        return {"schema": 1,
                "session_id": "replacement" if self.chosen and self.foreign == "session" else "session",
                "windows": [], "windows_total": 0, "windows_complete": True,
                "launches": [], "launches_total": 0, "launches_complete": True}

    def receiver_observation(self, deadline):
        binding = dict(self.binding)
        if self.chosen and self.foreign == "request":
            binding["bind_request"] += "_replacement"
        return ReceiverObservation(self.client.receiver, 2 if self.phase == "bound" else 1, {
            **binding,
            "nonce": self.client.receiver.nonce,
            "phase": self.phase,
            "response": 0 if self.phase == "bound" else None,
            "shortcuts": [["talk", self.assigned]] if self.phase == "bound" else [],
        })

    def navigation_click(self, guest, button, deadline):
        if button != "left":
            raise AssertionError("shortcut approval unexpectedly used a non-left button")
        self.click(guest)

    def adapters(self):
        stack = ExitStack()
        for name, adapter in (("semantic_ui_inventory", self.inventory),
                              ("_position_control", self.position),
                              ("_point_confirmation", self.confirm),
                              ("_navigation_click", self.navigation_click)):
            stack.enter_context(mock.patch.object(scenario_driver, name, adapter))
        # The adapter's real withdrawal runs: it reads this world's inventory
        # and places the pointer through the absolute device's boundary.
        space = {0: {"guest_rectangle": (0, 0, 2, 1), "snapshot": (0, 0, 2000, 1000)}}
        for name, adapter in (("semantic_ui_inventory", self.inventory),
                              ("guest_pointer_space", lambda guest: (space, (0, 0, 2, 1))),
                              ("prepare_pointer_at",
                               lambda guest, point, bounds: self.withdrawals.append(point))):
            stack.enter_context(mock.patch.object(interactive, name, adapter))
        return stack

    def state(self, client):
        if client != self.client:
            raise AssertionError("unexpected receiver")
        return ShortcutState(self.phase, (("talk", self.assigned),), (), False,
                             True, False, False, 101, 99, self.binding, 1, 0)

    def run(self, *, seconds=3):
        self.token = self.observation_authority.capture()
        self.client = ShortcutClient(
            ReceiverRef("shortcuts", "owned-client", "fixture-allocation", "portal-shortcuts-v1", self.token),
            "seedterm", self.application, None)
        self.binding = (("allocation", "a" * 32), ("pid", 101), ("start_ticks", 12),
                        ("sender", ":1.5"), ("portal_owner", ":1.6"),
                        ("session", "/org/freedesktop/portal/desktop/session/1_5/session"),
                        ("bind_request", "/org/freedesktop/portal/desktop/request/1_5/bind"))
        receivers = scenario_driver.ReceiverRegistry(self.token)
        receivers.register(self.client.receiver, self.receiver_observation)
        ledger = CaseLedger()
        adapter = scenario_driver.GuestOperationAdapter(self, receivers, ledger)
        self.executor = OperationExecutor(adapter, observation=self.token, ledger=ledger)
        observations = scenario_driver.ScenarioObservations(adapter, self.executor)
        deadline = Deadline.after(seconds, dilate=False, clock=self.clock)
        context = ScenarioContext(self.executor.facade(), observations, self, None,
            _budget_factory=lambda seconds, dilate: deadline.cap(seconds))
        with self.adapters(), operation_scope(deadline, guest=self):
            result = application_shortcuts.approve_shortcut(
                context, self.client, application_label=self.application, trigger=self.expected,
                result_fields=(("phase", "bound"), ("shortcuts", [["talk", self.expected]])))
        self.executor.ledger.assert_accepted()
        return result


class ShortcutApprovalContracts(unittest.TestCase):
    def test_the_suggestion_waits_for_its_exact_draft_before_one_save(self):
        world = ShortcutWorld()
        result = world.run()
        # The draft is waited for with the pointer withdrawn to the prompt's
        # backdrop (REVIEW 120, DY.2), where it answers nothing.
        self.assertTrue(world.withdrawals)
        self.assertEqual(world.events, ["Use suggestion", "Save"])
        # The dialog was read before the suggestion and with its exact draft
        # before Save was pressed.
        self.assertEqual(world.snapshots[0][0], "Unbound")
        self.assertIn((world.expected, False, world.selected_message), world.snapshots)
        self.assertEqual(world.saved, [(world.expected, False, world.selected_message)])
        self.assertEqual((result.phase, result.shortcuts), ("bound", (("talk", "Ctrl+F9"),)))

    def test_inert_choice_never_saves_and_never_replays(self):
        world = ShortcutWorld()
        world.fault = "inert-choice"
        with self.assertRaises((OperationExpired, ConditionExpired)):
            world.run()
        self.assertEqual(world.events, ["Use suggestion"])
        self.assertEqual(world.saved, [])

    def test_a_wrong_draft_cannot_start_save_inspection(self):
        world = ShortcutWorld()
        world.fault = "wrong-draft"
        with self.assertRaises((OperationExpired, ConditionExpired)):
            world.run()
        self.assertEqual(world.events, ["Use suggestion"])
        self.assertNotIn("Save", world.confirmations)
        self.assertEqual(world.saved, [])

    def test_save_picker_cannot_hide_a_draft_change_from_the_final_guard(self):
        for fault in ("changed-in-save-picker", "wrong-application-in-save-picker",
                      "wrong-action-in-save-picker"):
            with self.subTest(fault=fault):
                world = ShortcutWorld()
                world.fault = fault
                with self.assertRaisesRegex(IncompleteOperation, "precondition changed during preparation"):
                    world.run()
                self.assertEqual(world.events, ["Use suggestion"])
                self.assertIn("Save", world.confirmations)
                self.assertEqual(world.saved, [])
                self.assertLess(world.now, 3)

    def test_other_application_or_action_cannot_authorize_the_suggestion(self):
        for foreign in ("application", "action"):
            with self.subTest(foreign=foreign):
                world = ShortcutWorld()
                world.foreign = foreign
                with self.assertRaises((OperationExpired, ConditionExpired)):
                    world.run()
                self.assertEqual(world.events, [])

    def test_replaced_scope_or_ambiguous_assignment_cannot_authorize_save(self):
        for change in ("ancestor", "session", "build", "epoch", "duplicate-assignment", "request"):
            with self.subTest(change=change):
                world = ShortcutWorld()
                if change == "duplicate-assignment":
                    world.fault = change
                else:
                    world.foreign = change
                with self.assertRaises((OperationExpired, ConditionExpired, ChangedProvider,
                                        StaleObservation, AmbiguousControl, UnsupportedOutcome)):
                    world.run()
                self.assertEqual(world.events, ["Use suggestion"])
                self.assertEqual(world.saved, [])

    def test_lost_suggestion_acknowledgement_never_replays_or_saves(self):
        world = ShortcutWorld()
        world.fault = "lost-ack"
        with self.assertRaisesRegex(TimeoutError, "acknowledgement was lost"):
            world.run()
        self.assertEqual(world.events, ["Use suggestion"])
        self.assertEqual(world.saved, [])

    def test_save_acknowledgement_without_receiver_completion_never_replays(self):
        world = ShortcutWorld()
        world.fault = "inert-save"
        with self.assertRaises((OperationExpired, ConditionExpired)):
            world.run()
        self.assertEqual(world.events, ["Use suggestion", "Save"])
        self.assertEqual(world.phase, "approving")
        self.assertLessEqual(world.now, 3.02)

    def test_suggestion_and_draft_waits_share_the_callers_total_deadline(self):
        world = ShortcutWorld()
        with self.assertRaises((OperationExpired, ConditionExpired)):
            world.run(seconds=.2)
        self.assertEqual(world.events, ["Use suggestion"])
        self.assertEqual(world.saved, [])
        self.assertLessEqual(world.now, .22)
