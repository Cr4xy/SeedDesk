"""Owned Explorer navigation over the actual driver and completed-operation engine.

Physical endpoints and application delivery are scheduled; neither navigation,
field replacement, outcome evaluation nor the case ledger is replaced.
"""
import copy
from dataclasses import replace
import json
from types import SimpleNamespace
import unittest
from unittest import mock

from test_scenario_driver import DriverWorld
from vm_acceptance.application_operations import ApplicationInstance, ProcessIdentity
from vm_acceptance.explorer_location import open_explorer_location
from vm_acceptance.operation import OperationExpired, StaleObservation
from vm_acceptance.operation_executor import IncompleteOperation
from vm_acceptance import scenario_driver
from vm_acceptance.ui_outcomes import (
    ContentState, ControlRef, EvaluationStatus, LocationState,
    UnsupportedOutcome, WindowRef, evaluate,
)


class ExplorerWorld(DriverWorld):
    def __init__(self, mode="delayed"):
        super().__init__(mode)
        self.scheduled = []
        self.returned_at = None
        self.ready_at = None
        self.destination = "/home/seedtest/" + "nested/" * 16 + "é"
        self.old = "/home/seedtest"
        source = self.shape.inventory["sources"][0]
        source.update(application_id="file-explorer", status="truncated", nodes_complete=False)
        source["nodes"] = [
            {"parent": None, "role": "window", "label": "File Explorer — " + self.old,
             "control_id": "file-explorer-window", "sources": []},
            {"parent": 0, "role": "toolbar", "label": "Toolbar", "sources": []},
            self.field_node(),
            {"parent": 0, "role": "list", "label": "File list, list — 1 item",
             "control_id": "browser-location", "sources": [{"file": "fixture.rs", "line": 20}],
             "interaction": {"interactive": False, "enabled": False, "supports_press": False,
                             "focused": mode != "partial-selection"},
             "value": {"kind": "location", "address": self.old, "complete": True, "state": "ready"}},
        ]
        if mode in {"chooser", "unidentified-chooser"}:
            source["nodes"][1].update(role="dialog", label="Choose a picture — " + self.old)
            source["nodes"][3]["parent"] = 1
            if mode == "chooser":
                source["nodes"][1]["control_id"] = "file-chooser-panel"
        for record in self.shape.desktop["launches"] + self.shape.desktop["windows"]:
            record["application_id"] = "file-explorer"
        self.owner = WindowRef(ApplicationInstance(
            "file-explorer", "session-one", 1, ProcessIdentity(101, 501), 7, self.token,
            client_process=ProcessIdentity(201, 601)))
        self.context = SimpleNamespace(ui=self.ui, observations=self.observations)
        if mode == "missing-value":
            self.shape.nodes[3].pop("value")

    def field_node(self):
        focused = self.mode == "partial-selection"
        return {"parent": 1, "role": "text-field", "label": "Path: " + self.old,
                "control_id": "browser-path", "sources": [{"file": "fixture.rs", "line": 10}],
                "region": {"spans": [{"rectangle": {
                    "x": 1024, "y": 1024, "width": 102400, "height": 40960}}]},
                "interaction": {"interactive": True, "enabled": True,
                                "supports_press": focused, "focused": focused},
                "value": {"kind": "text", "text": self.old, "complete": True,
                          "selection": {"anchor": 1, "cursor": 3}}}

    def later(self, seconds, kind, value=None):
        self.scheduled.append((self.now + seconds, kind, value))

    def deliver(self, kind, value):
        field, listing = self.shape.nodes[2:4]
        if kind == "focus":
            field["interaction"].update(focused=value, supports_press=value)
            listing["interaction"]["focused"] = not value
            if value:
                field["value"]["selection"] = {"anchor": 0, "cursor": len(field["value"]["text"].encode())}
        elif kind == "selection":
            field["value"]["selection"] = {"anchor": 0, "cursor": len(field["value"]["text"].encode())}
        elif kind == "text":
            field["value"]["text"] = value
            field["value"]["selection"] = {"anchor": len(value.encode()), "cursor": len(value.encode())}
            field["label"] = ("Path being typed: " + value)[:95] + "…"
        elif kind == "location":
            listing["value"] = {"kind": "location", "address": self.destination,
                                "complete": True, "state": value}
            self.shape.nodes[0]["label"] = "File Explorer — " + self.destination
            if self.mode in {"chooser", "unidentified-chooser"}:
                self.shape.nodes[1]["label"] = "Choose a picture — " + self.destination
        elif kind == "provider":
            self.shape.inventory["sources"][0]["build_id"] = "replacement-build"
        elif kind == "epoch":
            self.observation_authority.invalidate()
        else:
            raise AssertionError(kind)

    def ssh(self, command, **kwargs):
        if "seeddeskctl ui-inventory" not in command:
            raise AssertionError("navigation must not inspect pathname existence")
        self.commands.append(command)
        self.sleep(.01)
        due, self.scheduled = ([event for event in self.scheduled if event[0] <= self.now],
                               [event for event in self.scheduled if event[0] > self.now])
        for _, kind, value in sorted(due, key=lambda event: event[0]):
            self.deliver(kind, value)
        return SimpleNamespace(returncode=0, stdout=json.dumps(self.shape.inventory), stderr="")

    def key(self, guest, keys):
        self.inputs.append(("key", keys, self.now))
        if keys == "esc":
            self.later(.1, "focus", False)
        elif keys == "ctrl-l":
            if self.mode != "inert-acquisition":
                self.later(.2, "focus", True)
        elif keys == "ctrl-a":
            self.later(.1, "selection")
        elif keys == "ret":
            self.returned_at = self.now
            self.later(.15, "focus", False)
            if self.mode not in {"inert-navigation", "missing-value", "wrong-window"}:
                self.later(.15, "location", "pending")
                if self.mode == "failed-listing":
                    self.later(.35, "location", "failed")
                elif self.mode == "provider-replaced":
                    self.later(.35, "provider")
                elif self.mode == "epoch-retired":
                    self.later(.35, "epoch")
                else:
                    self.ready_at = self.now + .45
                    self.later(.45, "location", "ready")
            if self.mode == "lost-return-reply":
                raise ConnectionError("Return reply was lost after dispatch")
        else:
            raise AssertionError(keys)

    def type(self, guest, value):
        self.inputs.append(("text", value, self.now))
        field = self.shape.nodes[2]
        if not field["interaction"]["focused"]:
            raise AssertionError("text sent before acquisition")
        if self.mode == "prefix-loss":
            value = value[5:]
        self.later(.1, "text", value)

    def navigate(self):
        with self.endpoints(), mock.patch.object(scenario_driver, "type_text", self.type):
            return open_explorer_location(self.context, self.owner, self.destination,
                                          deadline=self.deadline(3))


class ExplorerLocationContracts(unittest.TestCase):
    def test_chooser_folder_label_changes_retain_the_exact_identified_panel(self):
        world = ExplorerWorld("chooser")
        result = world.navigate()
        self.assertTrue(result.dispatched)
        self.assertGreaterEqual(world.now, world.ready_at)
        self.assertEqual(sum(event[:2] == ("key", "ret") for event in world.inputs), 1)
        world.executor.ledger.assert_accepted()

        # An unidentified dialog is still a boundary. Do not globally ignore
        # dialog labels to make a navigation outcome appear to complete.
        replaced = ExplorerWorld("unidentified-chooser")
        with self.assertRaises(OperationExpired):
            replaced.navigate()
        self.assertEqual(sum(event[:2] == ("key", "ret") for event in replaced.inputs), 1)
        with self.assertRaises(IncompleteOperation):
            replaced.executor.ledger.assert_accepted()

    def test_focus_full_value_and_accepted_content_complete_in_the_same_owned_window(self):
        world = ExplorerWorld()
        result = world.navigate()
        self.assertTrue(result.dispatched)
        self.assertEqual([event[:2] for event in world.inputs],
                         [("key", "ctrl-l"), ("text", world.destination), ("key", "ret")])
        self.assertGreaterEqual(world.now, world.ready_at)
        self.assertEqual(world.shape.nodes[2]["value"]["text"], world.destination)
        self.assertFalse(world.shape.nodes[2]["interaction"]["focused"])
        world.executor.ledger.assert_accepted()

    def test_already_focused_partial_selection_uses_the_shared_replacement_chain(self):
        world = ExplorerWorld("partial-selection")
        world.navigate()
        self.assertEqual([event[:2] for event in world.inputs],
                         [("key", "esc"), ("key", "ctrl-l"),
                          ("text", world.destination), ("key", "ret")])

    def test_an_inert_acquisition_or_partial_text_never_submits_a_path(self):
        for mode in ("inert-acquisition", "prefix-loss"):
            with self.subTest(mode=mode):
                world = ExplorerWorld(mode)
                with self.assertRaises(OperationExpired):
                    world.navigate()
                self.assertNotIn(("key", "ret"), [event[:2] for event in world.inputs])
                with self.assertRaises(IncompleteOperation):
                    world.executor.ledger.assert_accepted()

    def test_a_typed_path_and_released_editor_do_not_substitute_for_content(self):
        for mode in ("inert-navigation", "missing-value", "wrong-window", "failed-listing"):
            with self.subTest(mode=mode):
                world = ExplorerWorld(mode)
                if mode == "wrong-window":
                    other = copy.deepcopy(world.shape.inventory["sources"][0])
                    other["window"] = 8
                    other["nodes"][3]["value"]["address"] = world.destination
                    world.shape.inventory["sources"].append(other)
                    launch = copy.deepcopy(world.shape.desktop["launches"][0])
                    launch.update(serial=2, process={"pid": 102, "start_ticks": 502})
                    other_window = copy.deepcopy(world.shape.desktop["windows"][0])
                    other_window.update(id=8, launch_serial=2, focused=False,
                                        client_process={"pid": 202, "start_ticks": 602})
                    world.shape.desktop["launches"].append(launch)
                    world.shape.desktop["windows"].append(other_window)
                    world.shape.desktop.update(launches_total=2, windows_total=2)
                with self.assertRaises(OperationExpired):
                    world.navigate()
                self.assertEqual(sum(event[:2] == ("key", "ret") for event in world.inputs), 1)
                with self.assertRaises(IncompleteOperation):
                    world.executor.ledger.assert_accepted()

    def test_lost_reply_replaced_provider_and_retired_epoch_never_replay(self):
        for mode, error in (("lost-return-reply", ConnectionError),
                            ("provider-replaced", UnsupportedOutcome), ("epoch-retired", StaleObservation)):
            with self.subTest(mode=mode):
                world = ExplorerWorld(mode)
                with self.assertRaises(error):
                    world.navigate()
                self.assertEqual(sum(event[:2] == ("key", "ret") for event in world.inputs), 1)
                before = list(world.inputs)
                with self.assertRaises((IncompleteOperation, RuntimeError)):
                    world.navigate()
                self.assertEqual(world.inputs, before)

    def test_incomplete_missing_and_wrong_provider_locations_never_satisfy(self):
        world = ExplorerWorld()
        listing = ControlRef.from_node("file-explorer", world.owner.instance.selector(
            "list", "File list, list — 1 item").matching(world.shape.inventory)[0])
        spec = LocationState(listing, world.destination)
        for value in (None, {"kind": "location", "address": "", "complete": False, "state": "ready"},
                      {"kind": "location", "address": world.old, "complete": True, "state": "ready"}):
            world.shape.nodes[3]["value"] = value
            self.assertEqual(evaluate(spec, world.shape.snapshot()).status, EvaluationStatus.PENDING)
        world.shape.nodes[3]["value"] = {"kind": "location", "address": world.destination,
                                         "complete": True, "state": "failed"}
        self.assertEqual(evaluate(spec, world.shape.snapshot()).status, EvaluationStatus.PENDING)
        self.assertEqual(evaluate(replace(spec, state=ContentState.FAILED),
                                  world.shape.snapshot()).status, EvaluationStatus.SATISFIED)
        for invalid in ("made-up", ["ready"]):
            world.shape.nodes[3]["value"]["state"] = invalid
            self.assertEqual(evaluate(spec, world.shape.snapshot()).status, EvaluationStatus.INVALID)
