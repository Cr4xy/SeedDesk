from contextlib import ExitStack
import copy
from dataclasses import replace
import json
from types import SimpleNamespace
import unittest
from unittest import mock

from test_ui_outcomes import OutcomeWorld
from vm_acceptance import interactive, scenario_driver
from vm_acceptance.configuration import Clock
from vm_acceptance.operation import Deadline, ObservationAuthority, OperationExpired, StaleObservation
from vm_acceptance.resource_identity import ResourceKey
from vm_acceptance.scheduling import (ENSURE_REPEAT_PRESS_SECONDS, OBSERVATION_QUIET_CEILING,
                                      OBSERVATION_QUIET_FLOOR)
from vm_acceptance.operation_executor import CaseLedger, GiveKeyboard, IncompleteOperation, KeyChord, OperationExecutor, Press
from vm_acceptance.semantic_operations import AimedPoint, Selector
from vm_acceptance.scenario_transport import (AccessPurpose, case_transport_scope, check_qmp, check_transport,
                                              transport_access)
from vm_acceptance.ui_outcomes import (AllOf, ControlFlags, ControlPresent, Evaluation, EvaluationStatus,
                                      FieldValue, ReceiverObservation, ReceiverRef, ReceiverState,
                                      ShellRef, UnsupportedOutcome, WindowState)


class DriverWorld:
    """Fake only Guest data/transport and physical endpoint replies, not the engine."""

    def __init__(self, mode="delayed"):
        self.shape = OutcomeWorld()
        self.observation_authority = self.shape.authority
        self.token = self.shape.token
        self.now = 0.0
        self.clock = Clock(lambda: self.now, self.sleep)
        self.mode = mode
        self.ready_at = None
        self.confirmed = False
        self.moved = False
        self.inputs = []
        self.preparations = []
        # Where the adapter took the pointer away from a control it had
        # placed it on, kept apart from the placements a test counts.
        self.withdrawals = []
        self.readers = []
        self.commands = []
        self.receivers = scenario_driver.ReceiverRegistry(self.token)
        ledger = CaseLedger()
        self.adapter = scenario_driver.GuestOperationAdapter(self, self.receivers, ledger)
        self.executor = OperationExecutor(self.adapter, observation=self.token, ledger=ledger)
        self.observations = scenario_driver.ScenarioObservations(self.adapter, self.executor)
        self.ui = self.executor.facade()
        self.target = self.shape.control()
        self.action = Press(self.target)
        self.outcome = ControlFlags(self.target, selected=True)
        self.shape.nodes[2]["region"] = {"spans": [{"rectangle": {
            "x": 1024, "y": 1024, "width": 102400, "height": 40960}}]}

    def sleep(self, seconds):
        self.now += seconds

    def deadline(self, seconds=1):
        return Deadline.after(seconds, dilate=False, clock=self.clock)

    def ssh(self, command, **kwargs):
        self.commands.append(command)
        if "seeddeskctl ui-inventory" not in command:
            raise AssertionError("unexpected control transport operation")
        self.sleep(.01)
        if self.ready_at is not None and self.now >= self.ready_at:
            self.shape.nodes[2]["interaction"]["selected"] = True
        return SimpleNamespace(returncode=0, stdout=json.dumps(self.shape.inventory), stderr="")

    def observe_desktop(self):
        # After point confirmation, the executor reads canonical state before
        # its final inventory. Dispatch must reject the saved point when this
        # observation moves the actual control into another region.
        if self.mode == "move-after-confirm" and self.confirmed and not self.moved:
            self.shape.nodes[2]["region"]["spans"][0]["rectangle"]["x"] = 400000
            self.moved = True
        if self.mode == "move-after-every-confirm" and self.confirmed:
            self.shape.nodes[2]["region"]["spans"][0]["rectangle"]["x"] += 400000
            self.confirmed = False
            self.moved = True
        if self.mode in {"focus-late", "focus-never"}:
            self.shape.desktop["windows"][0]["focused"] = self.mode == "focus-late" and self.now >= .25
        return copy.deepcopy(self.shape.desktop)

    def position(self, guest, node):
        self.preparations.append("position")
        rectangle = node["region"]["spans"][0]["rectangle"]
        return AimedPoint(rectangle["x"] + 1024, rectangle["y"] + 1024)

    def confirm(self, guest, application, node, deadline, inventory=None):
        self.preparations.append("inspect")
        self.confirmed = True
        if self.mode == "retire-during-inspection":
            self.observation_authority.invalidate()
        return True

    def withdraw(self, guest):
        self.withdrawals.append(self.now)

    def click(self, guest, button, deadline):
        self.inputs.append(("press", button, self.now))
        presses = sum(1 for entry in self.inputs if entry[0] == "press")
        if self.mode == "inert" or (self.mode == "withheld-once" and presses == 1):
            # The desktop consumed the press without effect, as it does with a
            # click that lands on a control that just moved.
            pass
        elif self.mode == "slow":
            self.ready_at = self.now + ENSURE_REPEAT_PRESS_SECONDS * .6
        else:
            self.ready_at = self.now + .25
        if self.mode == "lost-ack":
            raise ConnectionError("the reply was lost after one input")
        if self.mode == "late-ack":
            self.sleep(2)

    def key(self, guest, keys):
        self.inputs.append(("key", keys, self.now))
        self.ready_at = self.now + .25

    def endpoints(self):
        stack = ExitStack()
        # Real semantic_ui_inventory continues to parse Guest.ssh replies;
        # real Navigator, ApplicationObserver, driver and executor stay active.
        for name, endpoint in (("_position_control", self.position),
                               ("_point_confirmation", self.confirm),
                               ("_navigation_click", self.click), ("press_key", self.key)):
            stack.enter_context(mock.patch.object(scenario_driver, name, endpoint))
        stack.enter_context(mock.patch.object(scenario_driver, "_withdraw_pointer", self.withdraw))
        return stack

    def perform(self, *, action=None, outcome=None, seconds=1):
        with self.endpoints():
            return self.ui.perform(action or self.action, outcome or self.outcome,
                                   deadline=self.deadline(seconds))

    def ensure(self, *, action=None, outcome=None, seconds=1):
        with self.endpoints():
            return self.ui.ensure(action or self.action, outcome or self.outcome,
                                  deadline=self.deadline(seconds))


class ScenarioDriverContracts(unittest.TestCase):
    @staticmethod
    def _feed(capture, world):
        capture._accept(capture._record(world.shape.snapshot()))

    def diagnostic(self, world):
        world.shape.nodes[0].update(control_id='fixture-root', value={
            'kind': 'scope', 'complete': True, 'modal': None,
            'work': {'identity': '1', 'state': 'succeeded'}})
        world.shape.nodes[2]['control_id'] = 'fixture-action'
        world.target = world.shape.control()
        world.action = Press(world.target)
        world.outcome = ControlFlags(world.target, selected=True)
        return world.observations._capture_operation(
            world.shape.window_ref(), world.shape.control('Fixture', 'window'), world.target,
            control_ids=('visible-notice',), resource_namespaces=('fixture.device',))

    def test_diagnostic_receives_the_same_single_read_and_cannot_mutate_its_provider(self):
        world = DriverWorld()
        capture = self.diagnostic(world)
        before = copy.deepcopy(world.shape.inventory)
        with mock.patch.object(capture, '_record', wraps=capture._record) as record:
            observed = world.adapter.observe(world.deadline())
        self.assertIs(record.call_args.args[0], observed)
        self.assertEqual(len(world.commands), 1)
        self.assertEqual(world.shape.inventory, before)
        self.assertEqual(world.inputs, [])
        self.assertEqual(capture.snapshot()['initial']['owner_current'], True)
        with self.assertRaises(StaleObservation):
            world.observations._capture_operation(
                world.shape.window_ref(identity=8), world.shape.control('Fixture', 'window'), world.target)
        # The retention codec accepts bytes detached from producer dictionaries.
        encoded = capture._record(observed)
        self.assertIs(type(encoded), bytes)
        observed.inventory['sources'][0]['nodes'][0]['label'] = 'later mutation'
        capture._accept(encoded)
        self.assertEqual(capture.snapshot()['final']['nodes'][0]['label'], 'Fixture')

    def test_diagnostic_preserves_real_completion_read_count_and_input_even_when_codec_fails(self):
        plain, captured, broken = DriverWorld(), DriverWorld(), DriverWorld()
        plain.perform()
        capture = self.diagnostic(captured)
        captured.perform()
        failing = self.diagnostic(broken)
        with mock.patch.object(failing, '_accept', side_effect=OSError('diagnostic only')):
            broken.perform()
        for world in (captured, broken):
            self.assertEqual(world.commands, plain.commands)
            self.assertEqual(world.inputs, plain.inputs)
            self.assertEqual(world.now, plain.now)
            world.executor.ledger.assert_accepted()
        self.assertEqual(capture.snapshot()['first_postdispatch']['dispatch'], 'acknowledged')
        self.assertGreater(failing.errors, 0)
        inert = DriverWorld('inert')
        inert_capture = self.diagnostic(inert)
        with mock.patch.object(inert_capture, '_accept', return_value={'satisfied': True}):
            with self.assertRaises(OperationExpired):
                inert.perform()
        self.assertEqual(len(inert.inputs), 1)
        with self.assertRaises(IncompleteOperation):
            inert.perform()
        lost = DriverWorld('lost-ack')
        lost_capture = self.diagnostic(lost)
        with self.assertRaises(ConnectionError):
            lost.perform()
        self.assertEqual(lost_capture.dispatch, 'attempted')
        self.assertIsNone(lost_capture.first_postdispatch)
        self.assertEqual(len(lost.inputs), 1)

    def test_diagnostic_filters_foreign_owners_and_retains_bounded_terminal_evidence(self):
        world = DriverWorld()
        capture = self.diagnostic(world)
        foreign = copy.deepcopy(world.shape.inventory['sources'][0])
        foreign.update(application_id='foreign', window=8)
        foreign['nodes'][0]['label'] = 'foreign content'
        world.shape.inventory['sources'].append(foreign)
        self._feed(capture, world)
        capture.dispatch = 'acknowledged'
        for identity in range(2, 20):
            world.shape.nodes[0]['value']['work'] = {'identity': str(identity), 'state': 'pending'}
            self._feed(capture, world)
        world.shape.nodes[0]['value']['work']['state'] = 'failed'
        self._feed(capture, world)
        value = capture.snapshot()
        self.assertTrue(value['finished'])
        self.assertEqual(len(value['changes']), capture.CHANGES)
        self.assertGreater(value['changes_omitted'], 0)
        self.assertEqual(value['final']['nodes'][0]['value']['work']['state'], 'failed')
        self.assertNotIn('foreign content', json.dumps(value))
        # A missing or replaced canonical owner cannot donate a work result.
        world.shape.desktop['windows'][0]['launch_serial'] = 2
        self.assertEqual(json.loads(capture._record(world.shape.snapshot()))['nodes'], [])
        world.shape.desktop['windows_complete'] = False
        self.assertIsNone(json.loads(capture._record(world.shape.snapshot()))['owner_current'])
        # Entry and byte exhaustion are explicit, never an invented complete view.
        world.shape.desktop['windows_complete'] = True
        world.shape.desktop['windows'][0]['launch_serial'] = 1
        for index in range(capture.NODES + 1):
            world.shape.nodes.append({'control_id': str(index), 'role': 'button', 'label': 'small',
                                      'value': {'namespace': 'fixture.device'}})
        record = json.loads(capture._record(world.shape.snapshot()))
        self.assertEqual(len(record['nodes']), capture.NODES)
        self.assertGreater(record['nodes_omitted'], 0)
        world.shape.nodes[0]['label'] = 'x' * capture.RECORD_BYTES
        record = json.loads(capture._record(world.shape.snapshot()))
        self.assertEqual(record['unavailable'], 'record byte limit')
        self.assertFalse(record['provider_complete'])
        self.assertLessEqual(len(json.dumps(capture.snapshot()).encode()), capture.TOTAL_BYTES)

    def test_diagnostic_unknown_predispatch_scope_never_certifies_old_or_later_terminal_work(self):
        for initial in (None, {'kind': 'scope', 'complete': False, 'modal': None, 'work': None},
                        {'kind': 'other', 'complete': True, 'modal': None, 'work': None}):
            with self.subTest(initial=initial):
                world = DriverWorld()
                capture = self.diagnostic(world)
                world.shape.nodes[0]['value'] = initial
                self._feed(capture, world)
                self.assertFalse(capture.baseline_known)
                raw_initial = capture.initial
                capture.dispatch = 'acknowledged'
                for identity, state in (('1', 'succeeded'), ('2', 'pending'), ('2', 'failed')):
                    world.shape.nodes[0]['value'] = {'kind': 'scope', 'complete': True, 'modal': None,
                                                    'work': {'identity': identity, 'state': state}}
                    self._feed(capture, world)
                    self.assertFalse(capture.finished)
                    self.assertFalse(capture.baseline_known)
                self.assertEqual(capture.initial, raw_initial)
                self.assertEqual(capture.snapshot()['final']['nodes'][0]['value']['work']['state'], 'failed')

    def test_diagnostic_learns_only_positive_predispatch_idle_or_old_work_baselines(self):
        for baseline in (None, {'identity': '1', 'state': 'succeeded'}):
            with self.subTest(baseline=baseline):
                world = DriverWorld()
                capture = self.diagnostic(world)
                world.shape.nodes[0]['value'] = None
                self._feed(capture, world)
                raw_initial = capture.initial
                world.shape.nodes[0]['value'] = {'kind': 'scope', 'complete': True, 'modal': None, 'work': baseline}
                self._feed(capture, world)
                self.assertTrue(capture.baseline_known)
                self.assertEqual(capture.baseline_work, baseline)
                capture.dispatch = 'acknowledged'
                if baseline is not None:
                    self._feed(capture, world)
                    self.assertFalse(capture.finished)
                for state in ('pending', 'failed'):
                    world.shape.nodes[0]['value']['work'] = {'identity': '2', 'state': state}
                    self._feed(capture, world)
                    self.assertEqual(capture.finished, state == 'failed')
                self.assertEqual(capture.initial, raw_initial)

    def test_diagnostic_wrong_token_or_inventory_session_cannot_donate_scope_or_stop_capture(self):
        for fault in ('token', 'inventory-session', 'desktop-session'):
            with self.subTest(fault=fault):
                world = DriverWorld()
                capture = self.diagnostic(world)
                self._feed(capture, world)
                complete = capture.last_complete
                capture.dispatch = 'acknowledged'
                world.shape.nodes[0]['value']['work'] = {'identity': '2', 'state': 'succeeded'}
                observed = world.shape.snapshot()
                if fault == 'token':
                    observed = replace(observed, token=ObservationAuthority().capture())
                elif fault == 'inventory-session':
                    observed.inventory['session_id'] = 'foreign-session'
                else:
                    observed.desktop['session_id'] = 'foreign-session'
                encoded = capture._record(observed)
                value = json.loads(encoded)
                self.assertEqual(value['nodes'], [])
                self.assertFalse(value['provider_complete'])
                capture._accept(encoded)
                self.assertFalse(capture.finished)
                self.assertEqual(capture.last_complete, complete)
        world = DriverWorld()
        capture = self.diagnostic(world)
        world.shape.inventory['sources_complete'] = False
        self._feed(capture, world)
        self.assertFalse(capture.snapshot()['initial']['sources_complete'])
        self.assertTrue(capture.snapshot()['initial']['provider_complete'])
        self.assertTrue(capture.baseline_known)
        last_complete = capture.last_complete
        world.shape.nodes[0]['value'] = {'kind': 'scope', 'complete': False, 'modal': None, 'work': None}
        self._feed(capture, world)
        self.assertEqual(capture.last_complete, last_complete)

    def test_caught_missing_state_cannot_authorize_later_input(self):
        world = DriverWorld()
        with self.assertRaises(OperationExpired):
            world.observations.wait(world.outcome, deadline=world.deadline())
        with self.assertRaises(IncompleteOperation):
            world.perform()
        self.assertEqual(world.inputs, [])

    def test_actual_driver_waits_after_transport_ack_for_the_consumer(self):
        world = DriverWorld()
        result = world.perform()
        self.assertTrue(result.dispatched)
        self.assertEqual([event[:2] for event in world.inputs], [("press", "left")])
        self.assertEqual(world.preparations, ["position", "inspect"])
        self.assertGreaterEqual(world.now, world.ready_at)
        self.assertTrue(world.commands)
        world.executor.ledger.assert_accepted()

    def test_changed_geometry_between_snapshot_domains_refuses_the_old_point_and_prepares_again(self):
        # Regression (desktop/sshfs): listing row moved between executor's post-preparation look and
        # adapter's last look.
        # The saved point must never authorize the press; the control is re-prepared and pressed
        # once at its new position.
        world = DriverWorld("move-after-confirm")
        result = world.perform()
        self.assertTrue(world.moved)
        self.assertTrue(result.dispatched)
        self.assertEqual([event[:2] for event in world.inputs], [("press", "left")])
        self.assertEqual(world.preparations, ["position", "inspect", "position", "inspect"])
        world.executor.ledger.assert_accepted()

    def test_a_control_that_keeps_moving_is_never_pressed(self):
        world = DriverWorld("move-after-every-confirm")
        with self.assertRaises(OperationExpired):
            world.perform()
        self.assertTrue(world.moved)
        self.assertEqual(world.inputs, [])
        self.assertGreater(world.preparations.count("inspect"), 1)

    def test_retired_guest_during_inspection_cannot_rebind_or_dispatch(self):
        world = DriverWorld("retire-during-inspection")
        with self.assertRaises(RuntimeError):
            world.perform()
        self.assertEqual(world.inputs, [])
        self.assertEqual(world.preparations, ["position", "inspect"])

    def test_lost_or_late_acknowledgement_never_replays_an_action(self):
        for mode, error in (("lost-ack", ConnectionError), ("late-ack", OperationExpired),
                            ("inert", OperationExpired)):
            with self.subTest(mode=mode):
                world = DriverWorld(mode)
                with self.assertRaises(error):
                    world.perform()
                self.assertEqual(len(world.inputs), 1)
                with self.assertRaises(IncompleteOperation):
                    world.perform()
                self.assertEqual(len(world.inputs), 1)

    def test_an_expired_press_says_what_its_outcome_and_precondition_last_read(self):
        # Met in the desktop layer's network-shares case: a menu row's press
        # expired after five minutes naming only the outcomes it waited for,
        # so nothing said whether the menu was still open when it ran out.
        world = DriverWorld("inert")
        with world.endpoints(), self.assertRaises(OperationExpired) as raised:
            world.ui.perform(world.action, world.outcome, deadline=world.deadline(),
                             requires=ControlFlags(world.target, enabled=True))
        self.assertEqual(len(world.inputs), 1)
        waits = [note for note in getattr(raised.exception, "__notes__", ())
                 if note.startswith("while waiting for Press for (ControlFlags(")]
        self.assertEqual(len(waits), 1, raised.exception.__notes__)
        self.assertIn("operation wait", waits[0])
        evidence = waits[0].partition("; last evidence: ")[2]
        self.assertTrue(evidence.startswith("after the input: outcome: "), waits[0])
        self.assertIn("selected", evidence)
        self.assertIn(" | precondition: ", evidence)
        self.assertIn("enabled", evidence.partition(" | precondition: ")[2])
        # A field's typed text may be a secret, and is never told.
        typed = FieldValue(world.target, "hunter2")
        pending = Evaluation(EvaluationStatus.PENDING, reason="hunter2")
        seen = world.executor._seen(AllOf((world.outcome, typed)), pending, typed, None)
        self.assertEqual(seen, "outcome: not recorded, since it reads text"
                               " | precondition: not recorded, since it reads text")

    def test_ensure_presses_again_when_the_goal_state_has_not_appeared(self):
        # Regression (full/sshfs): SeedDesk withholds clicks on just-moved controls so misdirected
        # presses are no-ops.
        # Under ensure, once the goal state stays absent for ENSURE_REPEAT_PRESS_SECONDS, the engine
        # re-prepares and presses again.
        world = DriverWorld("withheld-once")
        result = world.ensure(seconds=4 * ENSURE_REPEAT_PRESS_SECONDS)
        self.assertTrue(result.dispatched)
        presses = [entry for entry in world.inputs if entry[0] == "press"]
        self.assertEqual(len(presses), 2)
        self.assertGreaterEqual(presses[1][2] - presses[0][2], ENSURE_REPEAT_PRESS_SECONDS)
        self.assertEqual(world.preparations.count("inspect"), 2)
        self.assertEqual(world.executor.ledger.records[-1].dispatches, 2)
        self.assertEqual(world.executor.ledger.records[-1].state, "completed")

    def test_a_slow_press_is_left_alone_and_perform_never_presses_again(self):
        # Slow effects within ENSURE_REPEAT_PRESS_SECONDS keep observing without re-pressing.
        # perform declares a transition that a second press could trigger twice, so a withheld press
        # there expires after one input.
        world = DriverWorld("slow")
        world.ensure(seconds=4 * ENSURE_REPEAT_PRESS_SECONDS)
        self.assertEqual(len(world.inputs), 1)
        world = DriverWorld("withheld-once")
        with self.assertRaises(OperationExpired):
            world.perform(seconds=4 * ENSURE_REPEAT_PRESS_SECONDS)
        self.assertEqual(len(world.inputs), 1)

    def test_raw_numeric_window_does_not_mint_a_current_owner(self):
        world = DriverWorld()
        raw = Selector("fixture", "button", "Capture", window=7)
        with self.assertRaises(UnsupportedOutcome):
            world.observations.resolve_control(raw, deadline=world.deadline())
        self.assertEqual(world.commands, [])
        with self.assertRaises(IncompleteOperation):
            world.executor.ledger.assert_accepted()
        world = DriverWorld()
        owned = world.shape.window_ref().instance.selector("button", "Capture")
        resolved = world.observations.resolve_control(owned, deadline=world.deadline())
        self.assertEqual(resolved.selector.observation, world.token)
        world.observation_authority.invalidate()
        with self.assertRaises(RuntimeError):
            world.observations.resolve_control(owned, deadline=world.deadline())
        self.assertEqual(world.inputs, [])

    def test_shell_route_cannot_send_a_client_key_or_close_an_unowned_window(self):
        for keys in (("a",), ("alt", "f4"), ("meta_l", "w")):
            with self.subTest(keys=keys):
                world = DriverWorld()
                shell = ShellRef(world.token, "session-one")
                receiver = ReceiverRef("fixture", "own-state", "allocation", "fixture-v1", world.token)
                world.receivers.register(receiver, lambda deadline: ReceiverObservation(receiver, 0, {"done": False}))
                with self.assertRaisesRegex(UnsupportedOutcome, "global shell operation"):
                    world.perform(action=KeyChord(shell, keys),
                                  outcome=ReceiverState(receiver, (("done", True),), fresh=False))
                self.assertEqual(world.inputs, [])
                self.assertEqual(world.preparations, [])

    def test_window_chord_observes_canonical_focus_without_a_hidden_focus_click(self):
        world = DriverWorld("focus-late")
        world.perform(action=KeyChord(world.shape.window_ref(), ("ret",)))
        self.assertEqual([item[:2] for item in world.inputs], [("key", "ret")])
        self.assertGreaterEqual(world.inputs[0][2], .25)
        self.assertEqual(world.preparations, [])
        never = DriverWorld("focus-never")
        with self.assertRaises(OperationExpired):
            never.perform(action=KeyChord(never.shape.window_ref(), ("ret",)))
        self.assertEqual(never.inputs, [])
        self.assertEqual(never.preparations, [])

    def test_only_declared_receiver_interests_are_read_and_wrong_allocation_refuses(self):
        world = DriverWorld()
        wanted = ReceiverRef("fixture", "wanted", "allocation-one", "fixture-v1", world.token)
        unrelated = ReceiverRef("fixture", "unrelated", "allocation-two", "fixture-v1", world.token)
        def read_wanted(deadline):
            world.readers.append("wanted")
            return ReceiverObservation(wanted, 0, {"done": world.ready_at is not None and world.now >= world.ready_at})
        def read_unrelated(deadline):
            raise AssertionError("an unrelated registered receiver was polled")
        world.receivers.register(wanted, read_wanted)
        world.receivers.register(unrelated, read_unrelated)
        world.perform(outcome=ReceiverState(wanted, (("done", True),), fresh=False))
        self.assertTrue(world.readers)
        self.assertEqual(len(world.inputs), 1)
        world.receivers.retire(wanted)
        with self.assertRaises(UnsupportedOutcome):
            world.receivers.read(wanted, world.deadline())
        world.receivers.register(wanted, lambda deadline: ReceiverObservation(unrelated, 0, {"done": True}))
        with self.assertRaises(RuntimeError):
            world.receivers.read(wanted, world.deadline())

    def test_observation_facade_has_no_guest_and_cannot_step_over_failed_input(self):
        world = DriverWorld("inert")
        shell = world.observations.shell(deadline=world.deadline())
        self.assertEqual(shell, ShellRef(world.token, "session-one"))
        evidence = world.observations.wait(ControlPresent(world.target), deadline=world.deadline())
        self.assertEqual(evidence.token, world.token)
        with self.assertRaises(AttributeError):
            world.observations.ssh("ignored")
        with self.assertRaises(OperationExpired):
            world.perform()
        with self.assertRaises(IncompleteOperation):
            world.observations.wait(ControlPresent(world.target), deadline=world.deadline())
        self.assertEqual(len(world.inputs), 1)


class LateReleaseWorld(DriverWorld):
    """
    Models desktop reading a button release after the guest kernel shows it.
    The adapter's real click runs here; only press/release transport acknowledgment is faked.
    """

    RELEASE_READ_AFTER = .1

    class Follower:
        def __init__(self, world):
            self.world = world

        def press_receipt_of_newest_release(self, codes):
            # The click of BTN_LEFT on the USB mouse (kernel input 7): its
            # press was received at 4.5 s of the guest's monotonic clock.
            return (7, 4_500_000_000) if self.world.released_at is not None and 0x110 in codes else None

    def __init__(self):
        super().__init__()
        self.events = []
        self.released_at = None
        self.input_state_follower = self.Follower(self)

    def observe_desktop(self):
        observation = super().observe_desktop()
        read = self.released_at is not None and self.now >= self.released_at + self.RELEASE_READ_AFTER
        if read and "release read" not in self.events:
            self.events.append("release read")
        observation["input"] = {"devices": [{"event": {
            "kernel_input_id": 7, "kind": "pointer_button",
            "source_micros": 5_000_000 if read else 4_000_000}}]}
        return observation

    def deliver(self, guest, button, deadline):
        self.click(guest, button, deadline)
        self.released_at = self.now
        self.events.append("release acknowledged")

    def withdraw(self, guest):
        super().withdraw(guest)
        self.events.append("withdraw")

    def endpoints(self):
        stack = super().endpoints()
        stack.enter_context(mock.patch.object(scenario_driver, "_navigation_click", interactive._navigation_click))
        stack.enter_context(mock.patch.object(interactive, "_deliver_navigation_click", self.deliver))
        return stack


class PressReleaseContracts(unittest.TestCase):
    def test_the_first_pause_after_a_press_withdraws_only_after_the_desktop_read_its_release(self):
        # Click returns on kernel button-up before the desktop reads it, while withdrawal moves a
        # separate tablet device.
        # Withdrawing before the desktop reads the release would end the press off its control or
        # turn it into a drag.
        world = LateReleaseWorld()
        result = world.perform()
        self.assertTrue(result.dispatched)
        self.assertEqual(world.events[:3], ["release acknowledged", "release read", "withdraw"])
        self.assertGreaterEqual(world.withdrawals[0], world.released_at + world.RELEASE_READ_AFTER)
        world.executor.ledger.assert_accepted()


class QuestionPressWorld(DriverWorld):
    """
    Models full-screen shutdown modal (ShutdownState::Confirmation in
    crates/seeddesk-desktop/src/desktop/widget_picker.rs: plate + two buttons, no bar/background).
    Runs real withdrawal over faked pointer transport and records where withdrawal places the
    pointer.
    """

    PLATE = (360, 282, 560, 236)
    #: The pressed window fills the output above where the bar was, so it
    #: stands behind the question on every point of the six-point grid.
    WINDOW = (0, 0, 1280, 766)

    def __init__(self):
        super().__init__()
        self.placed = []
        self.shape.nodes[0]["region"] = self.shell_node("window", "Fixture", *self.WINDOW)["region"]

    @staticmethod
    def shell_node(role, label, x, y, width, height, parent=None):
        return {"parent": parent, "role": role, "label": label, "sources": [], "interaction": {},
                "region": {"spans": [{"rectangle": {"x": x * 1024, "y": y * 1024,
                                                    "width": width * 1024, "height": height * 1024}}]}}

    def click(self, guest, button, deadline):
        super().click(guest, button, deadline)
        node = self.shell_node
        self.shape.inventory["sources"].append({
            "application_id": "seeddesk-desktop", "window": None, "build_id": "build-one",
            "status": "complete", "nodes_complete": True, "nodes": [
                node("output", "Desktop output", 0, 0, 1280, 800),
                node("dialog", "Log out confirmation", 0, 0, 1280, 800, 0),
                node("panel", "Log out confirmation panel", *self.PLATE, 1),
                node("button", "Cancel", 380, 467, 256, 32, 2),
                node("button", "Log out", 644, 467, 256, 32, 2)]})

    def endpoints(self):
        stack = super().endpoints()
        spaces = {0: {"guest_rectangle": (0, 0, 1280, 800), "snapshot": (0, 0, 1280, 800)}}
        stack.enter_context(mock.patch.object(scenario_driver, "_withdraw_pointer", interactive._withdraw_pointer))
        stack.enter_context(mock.patch.object(interactive, "guest_pointer_space",
                                              return_value=(spaces, (0, 0, 1280, 800))))
        stack.enter_context(mock.patch.object(interactive, "prepare_pointer_at",
                                              side_effect=lambda guest, point, bounds: self.placed.append(point)))
        return stack


class QuestionPressContracts(unittest.TestCase):
    def test_the_first_pause_after_a_press_that_opened_a_question_withdraws_onto_its_curtain(self):
        # Regression (vm-desktop-account-session, account-broker): Start->Log out left only the
        # confirmation modal listed.
        # Withdrawal found "no point of the desktop ... outside every application window and shell
        # control" and failed the case.
        world = QuestionPressWorld()
        result = world.perform()
        self.assertTrue(result.dispatched)
        self.assertEqual(len(world.placed), 1, "the first pause took the pointer away once")
        (x, y), (left, top, width, height) = world.placed[0], world.PLATE
        self.assertTrue(0 <= x < 1280 and 0 <= y < 800, "the pointer is on the output")
        self.assertFalse(left <= x < left + width and top <= y < top + height,
                         "the pointer is off the question's plate, so on neither of its buttons")
        left, top, width, height = world.WINDOW
        self.assertFalse(left <= x < left + width and top <= y < top + height,
                         "the pointer is off the pressed control's window behind the question")
        world.executor.ledger.assert_accepted()


class GatedWorld(DriverWorld):
    """
    Enforces scenario_transport grants like real Guest, failing the case on ungranted commands or
    monitor inputs.
    Withdrawal both reads inventory over SSH and moves the tablet, so it requires grants for both.
    """

    ABSOLUTE_MOVE = {"events": [{"type": "abs", "data": {"axis": "x", "value": 0}}]}
    PRESS = {"events": [{"type": "btn", "data": {"down": True, "button": "left"}}]}

    def ssh(self, command, **kwargs):
        check_transport(self)
        return super().ssh(command, **kwargs)

    def observe_desktop(self):
        check_transport(self)
        return super().observe_desktop()

    def position(self, guest, node):
        check_qmp(self, "input-send-event", self.ABSOLUTE_MOVE)
        return super().position(guest, node)

    def click(self, guest, button, deadline):
        check_qmp(self, "input-send-event", self.PRESS)
        return super().click(guest, button, deadline)

    def withdraw(self, guest):
        check_transport(self)
        check_qmp(self, "input-send-event", self.ABSOLUTE_MOVE)
        super().withdraw(guest)


class SettledPressWorld(GatedWorld):
    """A gated world whose press shows its effect at the first look, and whose
    window takes the keyboard a while later."""

    def __init__(self):
        super().__init__("focus-late")

    def click(self, guest, button, deadline):
        super().click(guest, button, deadline)
        self.ready_at = self.now


class TransportGateContracts(unittest.TestCase):
    def test_the_withdrawal_at_a_pause_is_admitted_by_the_case_s_transport_gate(self):
        # The pause hook runs between two adapter calls, where no grant is
        # open. Ungranted, the withdrawal is refused, and the refusal fails
        # the ordinary case at its first pause after a press was prepared.
        world = GatedWorld()
        with case_transport_scope(world, world.executor.ledger):
            result = world.perform()
            self.assertTrue(result.dispatched)
            self.assertTrue(world.withdrawals)
            world.executor.ledger.assert_accepted()

    def test_the_withdrawal_at_a_pause_is_admitted_inside_a_fixture_s_grant(self):
        # A fixture grant around a press admits no pointer move and already consumed its invocation,
        # refusing commands while pressing is pending.
        # The pause hook must open its own grant.
        world = GatedWorld()
        ledger = world.executor.ledger
        with case_transport_scope(world, ledger):
            with transport_access(world, AccessPurpose.FIXTURE, owner=ledger):
                result = world.perform()
            self.assertTrue(result.dispatched)
            self.assertTrue(world.withdrawals)
            ledger.assert_accepted()

    def test_an_observation_wait_that_pauses_with_the_pointer_resting_withdraws_it_under_the_gate(self):
        # REVIEW 120, DY.14: a press whose effect the first look shows leaves
        # the pointer on its control. The next wait that pauses is one of the
        # observation loops, which take the pointer away through the same hook.
        world = SettledPressWorld()
        window = world.shape.window_ref()
        with case_transport_scope(world, world.executor.ledger):
            world.perform()
            self.assertEqual(world.withdrawals, [])
            with world.endpoints():
                world.observations.wait(WindowState(window, mapped=True, focused=True), deadline=world.deadline())
            self.assertEqual(len(world.withdrawals), 1)
            world.executor.ledger.assert_accepted()


class GatedLateReleaseWorld(GatedWorld, LateReleaseWorld):
    """The gated world with the adapter's real click: the wait for the release
    reads the desktop through the gate, inside the dispatch's grant."""


class GatedClickContracts(unittest.TestCase):
    def test_the_wait_for_the_release_reads_the_desktop_under_the_dispatch_s_grant(self):
        # REVIEW 120, DY.14: the gated world stood in for the whole click, so
        # the fence's own read of the desktop never met the gate in a test.
        world = GatedLateReleaseWorld()
        with case_transport_scope(world, world.executor.ledger):
            result = world.perform()
            self.assertTrue(result.dispatched)
            self.assertEqual(world.events[:3], ["release acknowledged", "release read", "withdraw"])
            world.executor.ledger.assert_accepted()


class CostlyInventoryWorld(DriverWorld):
    """Each inventory reading costs the guest; every observation loop must pace by it."""

    def __init__(self, cost):
        super().__init__("inert")
        self.cost = cost
        self.read_times = []

    def ssh(self, command, **kwargs):
        if "seeddeskctl ui-inventory" in command:
            self.read_times.append(self.now)
            self.sleep(self.cost)
        return super().ssh(command, **kwargs)

    def gaps(self):
        return [later - earlier for earlier, later in zip(self.read_times, self.read_times[1:])]


class ObservationLoopPacingContracts(unittest.TestCase):
    """Every driver loop that polls the guest leaves it as long idle as the reading cost."""

    def test_every_observation_loop_paces_its_polls_by_the_reading_cost(self):
        def wait(world):
            world.observations.wait(world.outcome, deadline=world.deadline(30))

        def field(world):
            field = world.shape.field()
            world.shape.nodes.pop()  # the field is never observable, so the loop polls
            world.observations.field(field, deadline=world.deadline(30))

        def work(world):
            world.shape.nodes[0]["control_id"] = "fixture-root"
            scope = world.shape.control("Fixture", "window")
            world.observations.work(scope, world.shape.window_ref(), deadline=world.deadline(30))

        def resource(world):
            world.observations.resolve_resource_control(
                world.shape.window_ref(), ResourceKey("fixture.device", "/absent", "one:1"),
                "row", "Absent", deadline=world.deadline(30))

        for name, loop in (("wait", wait), ("field", field), ("work", work), ("resource", resource)):
            for cost in (0.0, 0.6, 5.0):
                with self.subTest(loop=name, cost=cost):
                    world = CostlyInventoryWorld(cost)
                    with world.endpoints(), self.assertRaises(OperationExpired):
                        loop(world)
                    gaps = world.gaps()
                    self.assertGreaterEqual(len(gaps), 2, world.read_times)
                    # The DriverWorld read itself costs another 10 ms, and that
                    # is part of what the guest was held busy for.
                    measured = cost + .01
                    quiet = max(OBSERVATION_QUIET_FLOOR, min(measured, OBSERVATION_QUIET_CEILING))
                    for gap in gaps[:-1]:
                        self.assertAlmostEqual(gap, measured + quiet, places=6)
                    self.assertLessEqual(world.now, 30 + measured + 1e-6)
                    self.assertEqual(world.inputs, [])


class GiveKeyboardContracts(unittest.TestCase):
    """
    Focus is given to owned windows by a declared step, never awaited from launch
    (vm-desktop-sshfs-recovery item 47).
    Program launches receive focus only within FOREGROUND_LAUNCH_MICROS
    (crates/seeddesk-desktop/src/desktop/foreground.rs); later windows stay unfocused until
    explicitly switched.
    """

    def world(self, focused):
        world = DriverWorld()
        world.shape.desktop["windows"][0]["focused"] = focused
        world.given = []

        def give(guest, instance, *, deadline, through=None, await_focus=True):
            world.given.append(instance.window)
            world.shape.desktop["windows"][0]["focused"] = True

        return world, world.shape.window_ref(), mock.patch.object(scenario_driver, "focus_owned_window", give,
                                                                  create=True)

    def test_a_window_that_holds_the_keyboard_is_given_nothing(self):
        world, window, keyboard = self.world(True)
        with keyboard:
            result = world.ensure(action=GiveKeyboard(window), outcome=WindowState(window, mapped=True, focused=True))
        self.assertFalse(result.dispatched)
        self.assertEqual((world.given, world.inputs), ([], []))
        world.executor.ledger.assert_accepted()

    def test_a_window_without_the_keyboard_is_given_it_once_through_the_window_switcher(self):
        world, window, keyboard = self.world(False)
        with keyboard:
            result = world.ensure(action=GiveKeyboard(window), outcome=WindowState(window, mapped=True, focused=True))
        self.assertTrue(result.dispatched)
        self.assertEqual(world.given, [7])
        world.executor.ledger.assert_accepted()

    def test_giving_the_keyboard_completes_only_on_that_windows_own_focus(self):
        for name in ("mapped alone", "unfocused", "a control"):
            world, window, keyboard = self.world(False)
            outcome = {"mapped alone": WindowState(window, mapped=True),
                       "unfocused": WindowState(window, focused=False),
                       "a control": ControlFlags(world.target, selected=True)}[name]
            with self.subTest(outcome=name), keyboard, self.assertRaises(UnsupportedOutcome):
                world.ensure(action=GiveKeyboard(window), outcome=outcome)
            self.assertEqual((world.given, world.inputs), ([], []))


class GiveKeyboardThroughAndAgain(unittest.TestCase):
    """
    File-question windows appear in their asker's switcher row with no row of their own, arriving
    unfocused if the request expired.
    Withheld switcher clicks are retried because the switch step is idempotent under ensure.
    """

    def world(self, *, withheld=0):
        world = DriverWorld()
        asker = world.shape.window(9, 1)
        world.shape.desktop["windows"].append(asker)
        world.shape.desktop["windows_total"] += 1
        for row in world.shape.desktop["windows"]:
            row["focused"] = row["id"] == 9
        world.calls = []

        def give(guest, instance, *, deadline, through=None, await_focus=True):
            world.calls.append((instance.window, None if through is None else through.window,
                                await_focus, world.now))
            if len(world.calls) > withheld:
                for row in world.shape.desktop["windows"]:
                    row["focused"] = row["id"] == instance.window

        return world, mock.patch.object(scenario_driver, "focus_owned_window", give, create=True)

    def test_a_question_is_given_the_keyboard_through_its_askers_row(self):
        world, keyboard = self.world()
        question, asker = world.shape.window_ref(7, 1), world.shape.window_ref(9, 1)
        with keyboard:
            result = world.ensure(action=GiveKeyboard(question, through=asker),
                                  outcome=WindowState(question, mapped=True, focused=True))
        self.assertTrue(result.dispatched)
        self.assertEqual([call[:3] for call in world.calls], [(7, 9, False)])

    def test_a_withheld_switch_is_made_again_under_ensure(self):
        world, keyboard = self.world(withheld=1)
        window = world.shape.window_ref(7, 1)
        with keyboard:
            result = world.ensure(action=GiveKeyboard(window), outcome=WindowState(window, mapped=True, focused=True),
                                  seconds=30)
        self.assertTrue(result.dispatched)
        self.assertEqual([call[:3] for call in world.calls], [(7, None, False), (7, None, False)])
        self.assertGreaterEqual(world.calls[1][3] - world.calls[0][3], ENSURE_REPEAT_PRESS_SECONDS)
        world.executor.ledger.assert_accepted()


class SettledPressThenWalkWorld(DriverWorld):
    """
    Models a first-look-settled press followed by a delayed-focus keyboard walk.
    Real focus_owned_window moves the pointer via application_focus's withdrawal, whereas
    world.withdrawals and "withdraw" record only adapter-ordered ones.
    """

    KEYBOARD_AFTER = .25

    def __init__(self):
        super().__init__()
        self.events = []
        self.keyboard_at = None
        self.looks_before_the_keyboard = 0

    def click(self, guest, button, deadline):
        super().click(guest, button, deadline)
        self.ready_at = self.now

    def observe_desktop(self):
        holds = self.keyboard_at is not None and self.now >= self.keyboard_at
        if self.keyboard_at is not None and not holds:
            self.looks_before_the_keyboard += 1
        self.shape.desktop["windows"][0]["focused"] = holds
        return super().observe_desktop()

    def walk(self, guest, instance, *, deadline, through=None, await_focus=True):
        self.events.append("walk")
        self.keyboard_at = self.now + self.KEYBOARD_AFTER

    def withdraw(self, guest):
        super().withdraw(guest)
        self.events.append("withdraw")


class KeyboardWalkContracts(unittest.TestCase):
    def test_the_pause_after_a_keyboard_walk_withdraws_nothing_an_earlier_press_left_resting(self):
        # Bug guard: a first-look-settled press left the adapter's resting flag set even after the
        # subsequent keyboard walk moved the pointer to neutral.
        # The next pause then withdrew redundantly (1 inventory read, layout probe, and 2 tablet
        # moves for nothing).
        world = SettledPressThenWalkWorld()
        window = world.shape.window_ref()
        world.perform()
        self.assertEqual(world.events, [], "the press's effect showed at the first look, so nothing paused")
        with mock.patch.object(scenario_driver, "focus_owned_window", world.walk):
            result = world.ensure(action=GiveKeyboard(window), outcome=WindowState(window, mapped=True, focused=True))
        self.assertTrue(result.dispatched)
        self.assertGreater(world.looks_before_the_keyboard, 0, "the wait after the walk paused")
        self.assertEqual(world.events, ["walk"])
        world.executor.ledger.assert_accepted()
