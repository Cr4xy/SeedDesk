from dataclasses import replace
import copy
import unittest

from vm_acceptance.application_operations import ApplicationInstance, ProcessIdentity
from vm_acceptance.operation import ObservationAuthority
from vm_acceptance.semantic_operations import Selector
from vm_acceptance.ui_outcomes import (
    AllOf, ControlFlags, ControlIntent, ControlLabel, ControlPresent, ControlRef, Evaluation, EvaluationStatus,
    ExclusiveSelection, FieldValue, ModalPresent, NewApplication, Observation, ReceiverKind, ReceiverObservation, ReceiverRef,
    ReceiverState, ShellRef, TextContent, TextSelection, UnsupportedOutcome, VisibleText, WindowGone,
    WindowRef, WindowsOrdered, WindowState, _combine, action_ready, changed, evaluate,
    receiver_references, validate_outcome,
)


class OutcomeWorld:
    """A producer-shaped snapshot, with no replacement evaluator or truth callback."""

    def __init__(self):
        self.authority = ObservationAuthority()
        self.token = self.authority.capture()
        self.inventory = {"session_id": "session-one", "sources_complete": True,
            "sources": [{"application_id": "fixture", "window": 7, "build_id": "build-one",
                "status": "complete", "nodes_complete": True, "nodes": [
                    {"parent": None, "role": "window", "label": "Fixture", "sources": []},
                    {"parent": 0, "role": "dialog", "label": "Settings", "sources": []},
                    self.node("button", "Capture", focused=False, selected=False),
                ]}]}
        self.desktop = {"schema": 1, "session_id": "session-one", "windows_complete": True,
            "launches_complete": True, "windows_total": 1, "launches_total": 1,
            "launches": [self.launch(1)], "windows": [self.window(7, 1)]}

    @staticmethod
    def node(role, label, **flags):
        return {"parent": 1, "role": role, "label": label,
                "sources": [{"file": "fixture.rs", "line": 10}],
                "interaction": {"enabled": True, "supports_press": True, **flags}}

    @staticmethod
    def launch(serial):
        return {"serial": serial, "application_id": "fixture",
                "process": {"pid": 100 + serial, "start_ticks": 500 + serial}}

    @staticmethod
    def window(identity, serial, *, focused=True, x=0):
        return {"id": identity, "application_id": "fixture", "launch_serial": serial,
                "mapped": True, "focused": focused,
                "client_process": {"pid": 200 + serial, "start_ticks": 600 + serial},
                "geometry": {"x": x, "y": 0, "width": 100, "height": 100}}

    @property
    def nodes(self):
        return self.inventory["sources"][0]["nodes"]

    def snapshot(self):
        return Observation(self.token, self.inventory, self.desktop)

    def control(self, label="Capture", role="button"):
        selector = Selector("fixture", role, label, window=7, observation=self.token,
                            session="session-one")
        return ControlRef.from_node("fixture", selector.matching(self.inventory)[0])

    def window_ref(self, identity=7, serial=1):
        return WindowRef(ApplicationInstance("fixture", "session-one", serial,
            ProcessIdentity(100 + serial, 500 + serial), identity, self.token,
            client_process=ProcessIdentity(200 + serial, 600 + serial)))

    def field(self, text="old"):
        self.nodes.append({**self.node("text-field", "Search", focused=True), "control_id": "search",
                           "value": {"kind": "text", "text": text, "complete": True,
                                     "selection": {"anchor": 0, "cursor": 0}}})
        return self.control("Search", "text-field")

    def set_source_complete(self, complete=True, *, status=None):
        self.inventory["sources"][0].update(
            status=status or ("complete" if complete else "truncated"),
            nodes_complete=complete,
        )

    def sync_desktop_totals(self):
        for kind in ("windows", "launches"):
            self.desktop[kind + "_total"] = len(self.desktop[kind])

    def receiver_observation(self, receiver, sequence, fields, *, desktop=None):
        return Observation(self.token, desktop=desktop,
                           receivers=(ReceiverObservation(receiver, sequence, fields),))


class OutcomeContracts(unittest.TestCase):
    def assert_status(self, spec, observation, expected, *, baseline=None):
        result = evaluate(spec, observation, baseline=baseline)
        self.assertEqual(result.status, expected)
        return result

    def assert_ready(self, family, target, observation, expected):
        self.assertEqual(action_ready(family, target, observation).status, expected)

    def assert_unsupported(self, spec, family, target, observation):
        with self.assertRaises(UnsupportedOutcome):
            validate_outcome(spec, family, target, observation)

    def _terminal_case(self, kind, spec_fields, admitted_fields):
        world = OutcomeWorld()
        owner = world.window_ref()
        receiver = ReceiverRef("terminal", "owned-command", "command-one", "terminal-v1", world.token, owner, kind)
        spec = ReceiverState(receiver, spec_fields)
        pending = world.receiver_observation(
            receiver, 0, {"phase": "pending", "nonce": receiver.nonce}, desktop=world.desktop)
        validate_outcome(spec, "submit_line", owner, pending)
        before = evaluate(spec, pending, baseline=pending)
        after = world.receiver_observation(receiver, 1, admitted_fields, desktop=world.desktop)
        return world, owner, receiver, spec, pending, before, after

    def test_future_control_intent_uses_only_its_positively_observed_complete_window_source(self):
        world = OutcomeWorld()
        intent = ControlPresent(ControlIntent(world.window_ref(), "button", "New result"))
        world.inventory["sources_complete"] = False
        before = self.assert_status(intent, world.snapshot(), EvaluationStatus.PENDING)
        self.assertTrue(before.proves_not_satisfied)
        world.nodes.append(world.node("button", "New result"))
        after = self.assert_status(intent, world.snapshot(), EvaluationStatus.SATISFIED)
        self.assertTrue(changed(before, after))
        for fault in ("missing", "truncated", "duplicate"):
            with self.subTest(fault=fault):
                world = OutcomeWorld()
                intent = ControlPresent(ControlIntent(world.window_ref(), "button", "New result"))
                world.inventory["sources_complete"] = False
                if fault == "missing":
                    world.inventory["sources"].clear()
                elif fault == "truncated":
                    world.set_source_complete(False)
                else:
                    world.inventory["sources"].append(copy.deepcopy(world.inventory["sources"][0]))
                result = evaluate(intent, world.snapshot())
                self.assertNotEqual(result.status, EvaluationStatus.SATISFIED)
                self.assertFalse(result.proves_not_satisfied)

    def test_observed_control_label_is_a_known_fact_even_in_a_truncated_provider(self):
        world = OutcomeWorld()
        world.nodes[2].update(control_id="font-choice", label="Interface font: Original")
        target = world.control("Interface font: Original")
        world.inventory["sources_complete"] = False
        world.set_source_complete(False)
        spec = ControlLabel(target, "Interface font: Serif")
        before = self.assert_status(spec, world.snapshot(), EvaluationStatus.PENDING)
        validate_outcome(spec, "press", target, world.snapshot())
        self.assertTrue(before.proves_not_satisfied)
        world.nodes[2]["label"] = "Interface font: Serif"
        after = self.assert_status(spec, world.snapshot(), EvaluationStatus.SATISFIED)
        self.assertTrue(changed(before, after))
        world.nodes.pop()
        missing = self.assert_status(spec, world.snapshot(), EvaluationStatus.PENDING)
        self.assertFalse(missing.proves_not_satisfied)
        world.set_source_complete(True)
        self.assertFalse(evaluate(spec, world.snapshot()).proves_not_satisfied)
        without_id = replace(target, selector=replace(target.selector, control_id=None))
        for invalid in (ControlLabel(without_id, "Serif"), ControlLabel(target, "x" * 97)):
            self.assert_unsupported(invalid, "observe", target, world.snapshot())

    def test_one_complete_owned_source_proves_local_absence_despite_unrelated_clipping(self):
        world = OutcomeWorld()
        target = world.control()
        world.nodes.pop()
        world.inventory["sources_complete"] = False
        world.inventory["sources"].append({"application_id": "other", "window": 8,
            "build_id": "other-build", "status": "truncated", "nodes_complete": False, "nodes": []})
        self.assertTrue(target.selector.absent(world.inventory))
        self.assert_status(ControlPresent(target, present=False), world.snapshot(), EvaluationStatus.SATISFIED)
        self.assertTrue(evaluate(ControlPresent(target), world.snapshot()).proves_not_satisfied)
        self.assertFalse(Selector("fixture", "button", "Capture").absent(world.inventory))
        self.assertFalse(replace(target.selector, build=None).absent(world.inventory))

    def test_shell_local_absence_requires_its_explicit_observed_build_and_present_source(self):
        world = OutcomeWorld()
        source = world.inventory["sources"][0]
        source.update(application_id="seeddesk-desktop", window=None, build_id="shell-build")
        source["nodes"] = [{"parent": None, "role": "output", "label": "Desktop", "sources": []}]
        world.inventory["sources_complete"] = False
        intent = Selector("seeddesk-desktop", "dialog", "Prompt", observation=world.token,
                          session="session-one")
        self.assertFalse(intent.absent(world.inventory))
        saved = replace(intent, build="shell-build")
        self.assertTrue(saved.absent(world.inventory))
        source["nodes_complete"] = False
        self.assertFalse(saved.absent(world.inventory))
        source["nodes_complete"] = True
        world.inventory["sources"].clear()
        self.assertFalse(saved.absent(world.inventory))

    def test_local_absence_refuses_missing_duplicate_partial_or_replaced_provider(self):
        from vm_acceptance.semantic_operations import ChangedProvider

        for fault in ("missing", "truncated", "unavailable", "duplicate", "build", "session"):
            with self.subTest(fault=fault):
                world = OutcomeWorld()
                target = world.control()
                world.nodes.pop()
                world.inventory["sources_complete"] = False
                source = world.inventory["sources"][0]
                if fault == "missing":
                    world.inventory["sources"].clear()
                elif fault in {"truncated", "unavailable"}:
                    world.set_source_complete(False, status=fault)
                elif fault == "duplicate":
                    world.inventory["sources"].append(copy.deepcopy(source))
                elif fault == "build":
                    source["build_id"] = "replaced-build"
                else:
                    world.inventory["session_id"] = "replaced-session"
                if fault in {"duplicate", "build", "session"}:
                    with self.assertRaises(ChangedProvider):
                        target.selector.absent(world.inventory)
                else:
                    self.assertFalse(target.selector.absent(world.inventory))
                    result = self.assert_status(ControlPresent(target), world.snapshot(), EvaluationStatus.PENDING)
                    self.assertFalse(result.proves_not_satisfied)

    def test_receiver_demand_is_closed_bounded_and_deduplicated_by_owned_identity(self):
        world = OutcomeWorld()
        first = ReceiverRef("portal", "one", "one-owner", "portal-v1", world.token)
        second = replace(first, nonce="next-owner")
        state = ReceiverState(first, (("phase", "bound"),), fresh=False)
        spec = AllOf((ControlPresent(world.control()), state,
                      AllOf((replace(state, fields=(("configured", True),)),
                             ReceiverState(second, (("phase", "bound"),), fresh=False)))))
        self.assertEqual(receiver_references(spec), (first, second))
        self.assertEqual(receiver_references(ControlPresent(world.control())), ())
        for invalid in (AllOf(()), AllOf((state, lambda: True)), AllOf((state,) * 33)):
            with self.assertRaises(UnsupportedOutcome):
                receiver_references(invalid)

    def test_consumable_fact_stream_cannot_turn_pending_or_invalid_into_vacuous_success(self):
        world = OutcomeWorld()
        spec = ControlFlags(world.control(), selected=True)
        pending = evaluate(spec, world.snapshot())
        combined = _combine(world.snapshot(), (item for item in (pending, pending)), spec)
        self.assertEqual(combined.status, EvaluationStatus.PENDING)
        self.assertEqual(len(combined.evidence.semantic), 2)
        invalid = Evaluation(EvaluationStatus.INVALID, reason="unavailable observation")
        self.assertEqual(_combine(world.snapshot(), (item for item in (invalid,)), spec).status,
                         EvaluationStatus.INVALID)
        for values in ((), (pending for _ in range(33))):
            with self.assertRaises(UnsupportedOutcome):
                _combine(world.snapshot(), values, spec)

    def test_only_the_same_declared_negative_to_positive_fact_is_a_transition(self):
        world = OutcomeWorld()
        target = world.control()
        spec = ControlFlags(target, selected=True)
        before = self.assert_status(spec, world.snapshot(), EvaluationStatus.PENDING)
        self.assertTrue(before.proves_not_satisfied)
        world.nodes[2]["interaction"]["selected"] = True
        after = evaluate(spec, world.snapshot())
        self.assertTrue(changed(before, after))
        self.assertFalse(changed(after, after))
        self.assertFalse(changed(before, evaluate(ControlFlags(target, enabled=True), world.snapshot())))
        world.authority.invalidate()
        with self.assertRaises(RuntimeError):
            changed(before, after)

    def test_missing_flag_cannot_be_a_false_fact_or_admitted_action_outcome(self):
        world = OutcomeWorld()
        target = world.control()
        world.nodes[2]["interaction"].pop("selected")
        spec = ControlFlags(target, selected=True)
        result = self.assert_status(spec, world.snapshot(), EvaluationStatus.PENDING)
        self.assertFalse(result.proves_not_satisfied)
        self.assert_unsupported(spec, "press", target, world.snapshot())

    def test_a_present_control_the_provider_is_not_taking_input_for_is_waited_on(self):
        # A listing reloading after a paste keeps rows present with interactive=False and None
        # flags, which is unknown state to wait out rather than a missing capability.
        # Guards against ensure failing immediately with "the control does not publish focused".
        world = OutcomeWorld()
        target = world.control()
        world.nodes[2]["interaction"] = {"interactive": False, "enabled": None, "supports_press": None,
                                         "focused": None, "selected": None}
        spec = ControlFlags(target, selected=True, focused=True)
        for family in ("press", "observe"):
            validate_outcome(spec, family, target, world.snapshot())
        result = self.assert_status(spec, world.snapshot(), EvaluationStatus.PENDING)
        self.assertFalse(result.proves_not_satisfied)
        self.assert_ready("press", target, world.snapshot(), EvaluationStatus.PENDING)
        world.nodes[2]["interaction"] = {"interactive": True, "enabled": True, "supports_press": True}
        self.assert_unsupported(spec, "press", target, world.snapshot())

    def test_partial_absence_never_becomes_a_negative_baseline(self):
        world = OutcomeWorld()
        target = world.control()
        world.nodes.pop()
        world.set_source_complete(False)
        pending = self.assert_status(ControlPresent(target), world.snapshot(), EvaluationStatus.PENDING)
        self.assertFalse(pending.proves_not_satisfied)
        self.assert_status(ControlPresent(target, present=False), world.snapshot(), EvaluationStatus.PENDING)
        world.set_source_complete(True)
        self.assertTrue(evaluate(ControlPresent(target), world.snapshot()).proves_not_satisfied)
        self.assert_status(ControlPresent(target, present=False), world.snapshot(), EvaluationStatus.SATISFIED)

    def test_one_known_false_conjunct_arms_a_future_visible_text_transition(self):
        world = OutcomeWorld()
        world.nodes[2]["control_id"] = "capture"
        target = world.control()
        world.set_source_complete(False)
        spec = AllOf((ControlFlags(target, focused=True), VisibleText(target, "Assigned: Ctrl+F9")))
        before = evaluate(spec, world.snapshot())
        self.assertTrue(before.proves_not_satisfied)
        world.nodes[2]["interaction"]["focused"] = True
        incomplete = self.assert_status(spec, world.snapshot(), EvaluationStatus.PENDING)
        self.assertFalse(incomplete.proves_not_satisfied)
        world.nodes.append(world.node("text", "Assigned: Ctrl+F9"))
        self.assertTrue(changed(before, evaluate(spec, world.snapshot())))

    def test_observed_text_slot_proves_old_content_in_a_truncated_provider(self):
        world = OutcomeWorld()
        world.nodes.append({**world.node("text", "Choose a combination."), "control_id": "message"})
        message = world.control("Choose a combination.", "text")
        world.set_source_complete(False)
        spec = TextContent(message, "Combination selected.")
        validate_outcome(spec, "press", world.control(), world.snapshot())
        before = evaluate(spec, world.snapshot())
        self.assertTrue(before.proves_not_satisfied)
        world.nodes[-1]["label"] = "Combination selected."
        self.assertTrue(changed(before, evaluate(spec, world.snapshot())))
        world.nodes.pop()
        self.assertFalse(evaluate(spec, world.snapshot()).proves_not_satisfied)
        world.set_source_complete(True)
        self.assertFalse(evaluate(spec, world.snapshot()).proves_not_satisfied)
        without_id = replace(message, selector=replace(message.selector, control_id=None))
        self.assert_unsupported(TextContent(without_id, "Combination selected."), "observe",
                                world.control(), world.snapshot())

    def test_foreign_text_cannot_supply_an_owned_dialog_subject(self):
        for foreign in ("window", "ancestor", "session", "build", "epoch"):
            with self.subTest(foreign=foreign):
                world = OutcomeWorld()
                target = world.control()
                text = world.node("text", "Assigned: Ctrl+F9")
                if foreign == "window":
                    source = copy.deepcopy(world.inventory["sources"][0])
                    source["window"] = 8
                    source["nodes"].append(text)
                    world.inventory["sources"].append(source)
                else:
                    world.nodes.append(text)
                    if foreign == "ancestor":
                        world.nodes[1]["label"] = "Another dialog"
                    elif foreign == "session":
                        world.inventory["session_id"] = "session-two"
                        world.desktop["session_id"] = "session-two"
                    elif foreign == "build":
                        world.inventory["sources"][0]["build_id"] = "another-build"
                    else:
                        world.authority.invalidate()
                self.assertNotEqual(evaluate(VisibleText(target, text["label"]), world.snapshot()).status,
                                    EvaluationStatus.SATISFIED)

    def test_exclusive_group_needs_all_declared_flags_in_one_snapshot(self):
        world = OutcomeWorld()
        world.nodes[2:] = [world.node("tab", name, selected=name == "Colors")
                           for name in ("Background", "Colors", "Text")]
        members = tuple(world.control(name, "tab") for name in ("Background", "Colors", "Text"))
        spec = ExclusiveSelection(members[1], members)
        world.set_source_complete(False)
        validate_outcome(spec, "press", members[1], world.snapshot())
        self.assert_status(spec, world.snapshot(), EvaluationStatus.SATISFIED)
        world.nodes.pop()
        self.assert_status(spec, world.snapshot(), EvaluationStatus.PENDING)
        world.nodes.append(world.node("tab", "Text", selected=True))
        self.assertTrue(evaluate(spec, world.snapshot()).proves_not_satisfied)
        world.nodes[-1]["interaction"]["selected"] = False
        for label in ("Colors", "Undeclared"):
            world.nodes.append(world.node("tab", label, selected=False))
            self.assert_status(spec, world.snapshot(), EvaluationStatus.INVALID)
            world.nodes.pop()

    def test_input_requires_actual_receiver_state_and_canonical_keyboard_focus(self):
        world = OutcomeWorld()
        target = world.control()
        self.assert_ready("press", target, world.snapshot(), EvaluationStatus.SATISFIED)
        self.assert_ready("key_chord", target, world.snapshot(), EvaluationStatus.PENDING)
        world.nodes[2]["interaction"]["focused"] = True
        world.desktop["windows"][0]["focused"] = False
        self.assert_ready("key_chord", target, world.snapshot(), EvaluationStatus.PENDING)
        world.desktop["windows"][0]["focused"] = True
        self.assert_ready("key_chord", target, world.snapshot(), EvaluationStatus.SATISFIED)
        world.nodes[2]["interaction"].pop("supports_press")
        self.assert_ready("press", target, world.snapshot(), EvaluationStatus.INVALID)
        world.nodes[2]["interaction"]["supports_press"] = True
        world.nodes[2]["interaction"]["enabled"] = False
        self.assert_ready("press", target, world.snapshot(), EvaluationStatus.PENDING)

    def test_field_focus_is_not_a_value_or_selection_receipt(self):
        for fault in ("absent", "incomplete", "no-selection", "no-id"):
            with self.subTest(fault=fault):
                world = OutcomeWorld()
                field = world.field()
                if fault == "absent":
                    world.nodes[-1].pop("value")
                elif fault == "incomplete":
                    world.nodes[-1]["value"]["complete"] = False
                elif fault == "no-selection":
                    world.nodes[-1]["value"]["selection"] = None
                else:
                    world.nodes[-1].pop("control_id")
                    field = world.control("Search", "text-field")
                self.assert_ready("enter_text", field, world.snapshot(), EvaluationStatus.INVALID)
        world = OutcomeWorld()
        field = world.field()
        self.assert_unsupported(ControlFlags(field, focused=True), "enter_text", field, world.snapshot())

    def test_field_identity_survives_presentation_and_selection_uses_utf8_bytes(self):
        world = OutcomeWorld()
        field = world.field("aé")
        spec = FieldValue(field, "éx")
        before = evaluate(spec, world.snapshot())
        world.nodes[-1]["label"] = "éx"
        world.nodes[-1]["value"].update(text="éx", selection={"anchor": 0, "cursor": 3})
        validate_outcome(spec, "enter_text", field, world.snapshot())
        self.assertTrue(changed(before, evaluate(spec, world.snapshot())))
        self.assert_status(TextSelection(field, 0, 3), world.snapshot(), EvaluationStatus.SATISFIED)
        world.nodes[-1]["value"]["selection"]["cursor"] = 1
        self.assert_status(TextSelection(field, 0, 1), world.snapshot(), EvaluationStatus.INVALID)

    def test_plain_field_wire_bound_is_4096_utf8_bytes_and_masked_roles_are_not_admitted(self):
        world = OutcomeWorld()
        text = "é" * 2048
        field = world.field(text)
        spec = FieldValue(field, text)
        validate_outcome(spec, "observe", field, world.snapshot())
        self.assert_status(spec, world.snapshot(), EvaluationStatus.SATISFIED)
        self.assert_unsupported(FieldValue(field, text + "x"), "observe", field, world.snapshot())
        world.nodes[-1]["value"]["text"] += "x"
        self.assert_status(spec, world.snapshot(), EvaluationStatus.INVALID)
        world.nodes[-1]["value"]["text"] = text
        world.nodes[-1]["role"] = "password-field"
        masked = world.control("Search", "password-field")
        self.assert_unsupported(FieldValue(masked, text), "observe", masked, world.snapshot())

    def test_new_application_requires_new_lineage_and_complete_baseline(self):
        for fault in (None, "old-launch", "reused-window", "incomplete", "unmapped", "wrong-app"):
            with self.subTest(fault=fault):
                world = OutcomeWorld()
                baseline = world.snapshot()
                spec = NewApplication("fixture")
                before = evaluate(spec, baseline, baseline=baseline)
                self.assertTrue(before.proves_not_satisfied)
                if fault != "old-launch":
                    world.desktop["launches"].append(world.launch(2))
                world.desktop["windows"].append(world.window(8, 1 if fault == "old-launch" else 2))
                if fault == "reused-window":
                    world.desktop["windows"].pop(0)
                    world.desktop["windows"][0]["id"] = 7
                elif fault == "incomplete":
                    world.desktop["windows_complete"] = False
                elif fault == "unmapped":
                    world.desktop["windows"][-1]["mapped"] = False
                elif fault == "wrong-app":
                    world.desktop["launches"][-1]["application_id"] = "another"
                    world.desktop["windows"][-1]["application_id"] = "another"
                world.sync_desktop_totals()
                after = evaluate(spec, world.snapshot(), baseline=baseline)
                self.assertEqual(changed(before, after), fault is None)
                if fault is None:
                    self.assertEqual((after.evidence.windows[0].instance.launch_serial,
                                      after.evidence.windows[0].instance.window), (2, 8))

    def test_a_launch_is_its_window_and_cannot_demand_the_keyboard(self):
        # vm-desktop-sshfs-recovery (item 47): a launch made at a program's request gets the keyboard only if its
        # window arrives within FOREGROUND_LAUNCH_MICROS (foreground.rs), so a launch outcome that demanded it
        # waited for a focus that could not come.
        with self.assertRaises(TypeError):
            NewApplication("fixture", focused=True)
        world = OutcomeWorld()
        baseline = world.snapshot()
        spec = NewApplication("fixture")
        before = evaluate(spec, baseline, baseline=baseline)
        world.desktop["launches"].append(world.launch(2))
        world.desktop["windows"].append(world.window(8, 2, focused=False))
        world.sync_desktop_totals()
        after = evaluate(spec, world.snapshot(), baseline=baseline)
        self.assertTrue(changed(before, after))
        instance, = after.evidence.applications
        self.assertEqual((instance.launch_serial, instance.window, instance.focused), (2, 8, False))

    def test_headless_launch_retains_the_actual_canonical_instance(self):
        world = OutcomeWorld()
        baseline = world.snapshot()
        spec = NewApplication("fixture", require_window=False)
        before = evaluate(spec, baseline, baseline=baseline)
        world.desktop["launches"].append(world.launch(2))
        world.desktop["launches_total"] = 2
        after = evaluate(spec, world.snapshot(), baseline=baseline)
        self.assertTrue(changed(before, after))
        self.assertEqual(after.evidence.windows, ())
        instance, = after.evidence.applications
        self.assertEqual((instance.launch_serial, instance.window, instance.process),
                         (2, None, ProcessIdentity(102, 502)))

    def test_window_close_requires_complete_absence_and_rejects_native_peer_replacement(self):
        world = OutcomeWorld()
        window = world.window_ref()
        spec = WindowGone(window)
        before = evaluate(spec, world.snapshot())
        world.desktop["windows"][0]["client_process"]["start_ticks"] += 1
        self.assert_status(spec, world.snapshot(), EvaluationStatus.INVALID)
        world.desktop["windows"] = []
        world.desktop["windows_complete"] = False
        self.assertFalse(changed(before, evaluate(spec, world.snapshot())))
        world.desktop.update(windows_complete=True, windows_total=0)
        self.assertTrue(changed(before, evaluate(spec, world.snapshot())))

    def test_window_geometry_names_the_two_owned_instances(self):
        world = OutcomeWorld()
        world.desktop["launches"].extend((world.launch(2), world.launch(3)))
        world.desktop["windows"].extend((world.window(8, 2, x=-20), world.window(9, 3, x=100)))
        world.sync_desktop_totals()
        spec = WindowsOrdered(world.window_ref(), world.window_ref(8, 2))
        self.assertTrue(evaluate(spec, world.snapshot()).proves_not_satisfied)
        world.desktop["windows"][1]["geometry"]["x"] = 30
        self.assert_status(spec, world.snapshot(), EvaluationStatus.SATISFIED)

    def test_receiver_sequence_alone_cannot_authorize_or_complete_another_request(self):
        world = OutcomeWorld()
        receiver = ReceiverRef("terminal", "owned-pty", "request-one", "terminal-v1", world.token)
        spec = ReceiverState(receiver, (("nonce", "request-one"), ("completed", True)))

        def observation(sequence, complete):
            return world.receiver_observation(receiver, sequence, {"nonce": "request-one", "completed": complete})

        complete = observation(1, True)
        before = self.assert_status(spec, complete, EvaluationStatus.SATISFIED, baseline=complete)
        self.assertFalse(changed(before, evaluate(spec, observation(2, True), baseline=complete)))
        pending = observation(1, False)
        known_false = evaluate(spec, pending, baseline=pending)
        self.assertFalse(changed(known_false, evaluate(spec, observation(1, True), baseline=pending)))
        self.assertTrue(changed(known_false, evaluate(spec, observation(2, True), baseline=pending)))
        self.assert_unsupported(ReceiverState(receiver, (("completed", True),)), "observe", receiver, complete)

    def test_unsequenced_owned_receiver_requires_a_real_state_change(self):
        world = OutcomeWorld()
        receiver = ReceiverRef("portal", "owned-state", "fixture-owner", "portal-v1", world.token)
        expected = [["talk", "Ctrl+F9"]]
        spec = ReceiverState(receiver, (("shortcuts", expected),), fresh=False)
        expected[0][1] = "wrong"
        before = world.receiver_observation(receiver, 0, {"shortcuts": [["talk", "Ctrl+y"]]})
        after = world.receiver_observation(receiver, 0, {"shortcuts": [["talk", "Ctrl+F9"]]})
        self.assertTrue(changed(evaluate(spec, before), evaluate(spec, after, baseline=before)))
        self.assertFalse(changed(evaluate(spec, after), evaluate(spec, after, baseline=after)))
        other = replace(receiver, nonce="another-owner")
        self.assertFalse(evaluate(ReceiverState(other, (("shortcuts", spec.fields[0][1]),), fresh=False),
                                  after).proves_not_satisfied)

    def test_missing_receiver_field_is_unknown_unless_another_published_field_contradicts(self):
        world = OutcomeWorld()
        receiver = ReceiverRef("portal", "owned-state", "fixture-owner", "portal-v1", world.token)
        spec = ReceiverState(receiver, (("configured", True),), fresh=False)
        observation = world.receiver_observation(receiver, 0, {"phase": "bound"})
        result = self.assert_status(spec, observation, EvaluationStatus.PENDING)
        self.assertFalse(result.proves_not_satisfied)
        self.assertTrue(evaluate(ReceiverState(receiver, (("phase", "configuring"), ("configured", True)),
                                               fresh=False), observation).proves_not_satisfied)

    def test_future_controls_are_presence_intents_and_cannot_be_input_destinations(self):
        world = OutcomeWorld()
        target = world.control()
        future = ControlIntent(world.window_ref(), "text-field", "New page field")
        spec = ControlPresent(future)
        validate_outcome(spec, "press", target, world.snapshot())
        before = evaluate(spec, world.snapshot())
        self.assertTrue(before.proves_not_satisfied)
        world.nodes.append(world.node("text-field", "New page field", focused=False))
        self.assertTrue(changed(before, evaluate(spec, world.snapshot())))
        self.assert_unsupported(spec, "press", future, world.snapshot())
        self.assert_unsupported(FieldValue(future, "typed"), "observe", target, world.snapshot())
        foreign = replace(future, owner=world.window_ref(8, 2))
        self.assert_unsupported(ControlPresent(foreign), "press", target, world.snapshot())

    def test_future_parent_role_is_explicit_for_menus_and_dialogs(self):
        world = OutcomeWorld()
        world.nodes[1].update(role="menu", label="Start menu")
        world.nodes.append(world.node("text-field", "Search programs"))
        intent = ControlIntent(world.window_ref(), "text-field", "Search programs", ("menu", "Start menu"))
        self.assert_status(ControlPresent(intent), world.snapshot(), EvaluationStatus.SATISFIED)
        wrong = replace(intent, ancestor=("dialog", "Start menu"))
        self.assertTrue(evaluate(ControlPresent(wrong), world.snapshot()).proves_not_satisfied)
        self.assert_unsupported(ControlPresent(replace(intent, ancestor="Start menu")), "observe",
                                world.window_ref(), world.snapshot())

    def test_cross_provider_modal_requires_exact_dialog_and_subjects(self):
        world = OutcomeWorld()
        opener = world.control()
        shell = ShellRef(world.token, "session-one")
        intent = ControlIntent(shell, "dialog", "Application shortcuts")
        spec = ModalPresent(intent, ("Application: Fixture", "Action 1 of 1: Talk"))
        validate_outcome(spec, "press", opener, world.snapshot())
        before = evaluate(spec, world.snapshot())
        self.assertTrue(before.proves_not_satisfied)
        region = {"spans": [{"rectangle": {"x": 0, "y": 0, "width": 100, "height": 100}}]}
        source = {"application_id": "seeddesk-desktop", "window": None, "build_id": "shell-build",
                  "status": "truncated", "nodes_complete": False, "nodes": [
            {"parent": None, "role": "output", "label": "Display", "sources": [], "region": region},
            {"parent": 0, "role": "dialog", "label": "Application shortcuts", "sources": []},
            world.node("text", "Application: Fixture"), world.node("text", "Action 1 of 1: Talk")]}
        world.inventory["sources"].append(source)
        self.assertTrue(changed(before, evaluate(spec, world.snapshot())))
        source["nodes"][3]["parent"] = 0
        self.assert_status(spec, world.snapshot(), EvaluationStatus.PENDING)
        source["nodes"][3]["parent"] = 1
        source["nodes"][2]["label"] = "Application: Another"
        self.assert_status(spec, world.snapshot(), EvaluationStatus.PENDING)
        source["nodes"][2]["label"] = "Application: Fixture"
        world.inventory["sources"].append(copy.deepcopy(source))
        self.assert_status(spec, world.snapshot(), EvaluationStatus.INVALID)

    def test_terminal_submission_requires_its_own_nonce_shell_and_business_completion(self):
        complete = {"phase": "completed", "nonce": "command-one", "shell_pid": 300,
                    "shell_start_ticks": 800, "tty": 34817, "status": 0, "business_present": True}
        world, owner, receiver, spec, pending, before, after = self._terminal_case(
            ReceiverKind.TERMINAL_COMMAND,
            (("phase", "completed"), ("nonce", "command-one"), ("status", 0), ("business_present", True)),
            complete,
        )
        self.assert_ready("submit_line", owner, pending, EvaluationStatus.SATISFIED)
        self.assertTrue(before.proves_not_satisfied)
        self.assertTrue(changed(before, evaluate(spec, after, baseline=pending)))
        for missing in ("shell_pid", "shell_start_ticks", "tty"):
            malformed = {key: value for key, value in complete.items() if key != missing}
            self.assert_status(spec, world.receiver_observation(receiver, 1, malformed),
                               EvaluationStatus.INVALID, baseline=pending)
        for wrong in (replace(receiver, owner=world.window_ref(8, 2)), replace(receiver, kind=ReceiverKind.STATE)):
            self.assert_unsupported(replace(spec, receiver=wrong), "submit_line", owner, pending)
        self.assert_unsupported(replace(spec, fields=(("phase", "completed"), ("nonce", receiver.nonce))),
                                "submit_line", owner, pending)

    def test_terminal_started_is_exact_admission_and_never_business_or_launch_completion(self):
        admitted = {"phase": "started", "nonce": "command-one", "shell_pid": 300,
                    "shell_start_ticks": 800, "tty": 34817}
        world, owner, receiver, spec, pending, before, after = self._terminal_case(
            ReceiverKind.TERMINAL_STARTED,
            (("phase", "started"), ("nonce", "command-one")),
            admitted,
        )
        self.assertTrue(changed(before, evaluate(spec, after, baseline=pending)))
        for invalid in (AllOf((spec, NewApplication("fixture"))),
                        replace(spec, fields=spec.fields + (("status", 0), ("business_present", True))),
                        replace(spec, fields=(("phase", "completed"), ("nonce", receiver.nonce))),
                        replace(spec, receiver=replace(receiver, owner=world.window_ref(8, 2)))):
            self.assert_unsupported(invalid, "submit_line", owner, pending)
        for key, value in (("shell_pid", True), ("shell_start_ticks", None), ("tty", 0), ("status", 0),
                           ("phase", "completed"), ("nonce", "previous")):
            malformed = dict(admitted, **{key: value})
            observation = world.receiver_observation(receiver, 1, malformed, desktop=world.desktop)
            self.assert_status(spec, observation, EvaluationStatus.INVALID, baseline=pending)

    def test_closed_outcomes_reject_callbacks_empty_groups_and_malformed_schema(self):
        world = OutcomeWorld()
        target = world.control()
        class Pretend(ControlFlags):
            pass
        for invalid in (lambda: True, AllOf(()), ControlFlags(target),
                        ControlFlags(target, selected=1), Pretend(target, selected=True)):
            with self.subTest(kind=type(invalid).__name__):
                self.assert_unsupported(invalid, "press", target, world.snapshot())
        world.desktop["windows"][0]["id"] = True
        self.assert_status(WindowState(world.window_ref(), focused=True), world.snapshot(), EvaluationStatus.INVALID)

    def test_observation_owns_its_snapshot_and_shell_is_an_explicit_key_route(self):
        world = OutcomeWorld()
        snapshot = world.snapshot()
        world.nodes[2]["interaction"]["selected"] = True
        self.assertFalse(snapshot.inventory["sources"][0]["nodes"][2]["interaction"]["selected"])
        shell = ShellRef(world.token, "session-one")
        self.assert_ready("key_chord", shell, snapshot, EvaluationStatus.SATISFIED)
        self.assert_ready("press", shell, snapshot, EvaluationStatus.INVALID)
        with self.assertRaises(RuntimeError):
            Observation(world.token, world.inventory, {**world.desktop, "session_id": "different"})
