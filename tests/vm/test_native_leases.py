from contextlib import contextmanager
import json
from types import SimpleNamespace
import unittest
from unittest import mock

import sys as _dilation_sys
from pathlib import Path as _dilation_path
from unittest import mock as _dilation_mock

_dilation_sys.path.insert(0, str(_dilation_path(__file__).resolve().parents[2] / "scripts"))
import host_pressure  # noqa: E402

# Pin host dilation factor to 1 for this module: these fake-clock and subprocess tests assert
# nominal budgets, while generous default dilation is covered by `test_host_pressure`.
_HOST_DILATION_PIN = None


def setUpModule():
    global _HOST_DILATION_PIN
    _HOST_DILATION_PIN = _dilation_mock.patch.object(host_pressure, "GENEROUS_STALL_FACTOR", 1.0)
    _HOST_DILATION_PIN.start()


def tearDownModule():
    if _HOST_DILATION_PIN is not None:
        _HOST_DILATION_PIN.stop()
from test_scenario_driver import DriverWorld
from test_scenario_runtime import ordinary_source
from native_process_fixture import native_request
from vm_acceptance.operation import Deadline, OperationExpired, StaleObservation
from vm_acceptance.operation_executor import IncompleteOperation
from vm_acceptance.scenario_driver import GuestOperationAdapter
from vm_acceptance.scenario_graph import VmCase
from vm_acceptance.scenario_resources import ScenarioResources
from vm_acceptance.ui_outcomes import AllOf, NewApplication, ReceiverObservation, ReceiverRef, ReceiverState, WindowRef


class NativeWorld(DriverWorld):
    """Canonical creation precedes focus, inventory and receiver completion."""

    def __init__(self, mode="normal"):
        super().__init__()
        self.native_mode = mode
        self.native_requests = []
        self.order = []
        self.launched = 0
        self.native_state = "gone"
        self.outcome = NewApplication("fixture")

    def create(self, *, focused=True, mapped=True, root=True, peer=True, application="fixture"):
        self.launched += 1
        serial = self.launched + 1
        launch = self.shape.launch(serial)
        window = self.shape.window(7 + self.launched, serial, focused=focused)
        launch["application_id"] = window["application_id"] = application
        if not root:
            launch["process"] = None
        if not peer:
            window["client_process"] = None
        window["mapped"] = mapped
        self.shape.desktop["launches"].append(launch)
        self.shape.desktop["windows"].append(window)
        self.shape.desktop["launches_total"] += 1
        self.shape.desktop["windows_total"] += 1

    def click(self, guest, button, deadline):
        self.inputs.append(("press", button, self.now))
        self.create(focused=self.native_mode != "unfocused",
                    mapped=self.native_mode != "unmapped",
                    root=self.native_mode not in {"peer-only", "no-birth"},
                    peer=self.native_mode != "no-birth")
        if self.native_mode == "ambiguous":
            self.create(focused=False)
        if self.native_mode == "lost-ack":
            raise ConnectionError("one launch input lost its acknowledgement")

    def observe_desktop(self):
        self.order.append("canonical")
        if getattr(self, "focus_at", None) is not None and self.now >= self.focus_at:
            # The generation decided the arrival a moment after the broker mapped it.
            self.focus_at = None
            newest = self.shape.desktop["windows"][-1]["id"]
            for window in self.shape.desktop["windows"]:
                window["focused"] = window["id"] == newest
        return super().observe_desktop()

    def key(self, guest, keys):
        if keys == "meta_l-q":
            self.inputs.append(("key", keys, self.now))
            self.create(application="seedterm", focused=self.native_mode not in {"unfocused", "focus-late"})
            if self.native_mode == "focus-late":
                self.focus_at = self.now + .25
        else:
            super().key(guest, keys)

    def ssh(self, command, **kwargs):
        if command == "id -u seedtest":
            self.commands.append(command)
            return SimpleNamespace(returncode=0, stdout="1000\n", stderr="")
        request = native_request(command)
        if request is not None:
            self.commands.append(command)
            self.order.append("native-retirement")
            self.native_requests.append(request)
            rows = [{"pid": pid, "start_ticks": birth, "state": self.native_state}
                    for pid, birth in request["processes"]]
            return SimpleNamespace(returncode=0, stdout=json.dumps(rows), stderr="")
        self.order.append("inventory")
        if self.launched and self.native_mode == "inventory-fails":
            raise ConnectionError("inventory failed after the actual launch")
        return super().ssh(command, **kwargs)

    def retire(self):
        self.adapter.native_leases.retire(self.deadline())

    def requested_births(self):
        return {tuple(birth) for request in self.native_requests for birth in request["processes"]}


_PERFORM_BODY = "def body(context, action, outcome, deadline):\n    context.ui.perform(action, outcome, deadline=deadline)\n"
_PASS_BODY = "def body(context):\n    pass\n"


def _scenario_bridge(world):
    from vm_acceptance.scenario_bridge import GuestScenarioBridge
    return GuestScenarioBridge(world, world.adapter, world.executor, world.observations,
                               world.receivers, lambda *_args, **_kwargs: world.deadline())


def _launched_seedterm():
    world, bridge, watch = _start_native_launch("seedterm")
    instance = watch.await_instance(deadline=world.deadline(), require_window=True)
    return world, bridge, instance


def _start_native_launch(application="fixture", *, focused=True):
    world = NativeWorld()
    bridge = _scenario_bridge(world)
    watch = bridge.native_launch(application, world.deadline())
    watch.dispatching()
    world.create(application=application, focused=focused)
    return world, bridge, watch


def _assert_reap_only(case, world):
    case.assertTrue(all(request["require_reaped"] and not request["terminate"]
                        for request in world.native_requests))


class NativeLeaseContracts(unittest.TestCase):
    def test_unready_or_failed_launch_is_owned_before_later_observation_failures(self):
        for mode, failure in (("unmapped", OperationExpired),
                              ("inventory-fails", ConnectionError), ("lost-ack", ConnectionError)):
            with self.subTest(mode=mode):
                world = NativeWorld(mode)
                with self.assertRaises(failure):
                    world.perform()
                world.retire()
                world.adapter.native_leases.require_retired()
                self.assertEqual(world.requested_births(), {(102, 502), (202, 602)})
                self.assertEqual(len(world.inputs), 1)
                with self.assertRaises(IncompleteOperation):
                    world.perform()
                self.assertEqual(len(world.inputs), 1)

    def test_canonical_acquisition_precedes_a_demanded_receiver_failure(self):
        world = NativeWorld()
        receiver = ReceiverRef("fixture", "external", "allocation", "fixture-v1", world.token)
        def read(deadline):
            world.order.append("receiver")
            if world.launched:
                raise ConnectionError("external consumer unavailable")
            return ReceiverObservation(receiver, 0, {"done": False})
        world.receivers.register(receiver, read)
        with self.assertRaises(ConnectionError):
            world.perform(outcome=AllOf((world.outcome, ReceiverState(receiver, (("done", True),), fresh=False))))
        world.retire()
        self.assertEqual(world.requested_births(), {(102, 502), (202, 602)})
        self.assertEqual(len(world.inputs), 1)
        self.assertEqual(world.order[0:3], ["canonical", "inventory", "receiver"])

    def test_two_launches_are_ambiguous_even_when_only_one_window_is_focused(self):
        world = NativeWorld("ambiguous")
        with self.assertRaisesRegex(StaleObservation, "more than one new"):
            world.perform()
        with self.assertRaisesRegex(RuntimeError, "incomplete"):
            world.retire()
        with self.assertRaisesRegex(RuntimeError, "not all proven retired"):
            world.adapter.native_leases.require_retired()
        self.assertEqual(world.native_requests, [])
        self.assertEqual(len(world.inputs), 1)

    def test_settled_acquisition_does_not_absorb_a_later_legitimate_launch(self):
        world = NativeWorld()
        first = world.perform().evidence.applications[0]
        second = world.perform().evidence.applications[0]
        world.adapter.native_leases.require(first, world.deadline())
        world.adapter.native_leases.require(second, world.deadline())
        world.retire()
        self.assertEqual((first.launch_serial, second.launch_serial), (2, 3))
        self.assertEqual(world.requested_births(), {(102, 502), (202, 602), (103, 503), (203, 603)})
        self.assertEqual(len(world.inputs), 2)

    def test_unmap_retains_every_acquired_peer_until_actual_exit_and_never_adopts_old_app(self):
        world = NativeWorld()
        owned = world.perform().evidence.applications[0]
        peer = world.shape.window(19, 2, focused=False)
        peer["client_process"] = {"pid": 303, "start_ticks": 703}
        world.shape.desktop["windows"].append(peer)
        world.shape.desktop["windows_total"] += 1
        world.adapter.observe(world.deadline())
        for row in world.shape.desktop["windows"]:
            if row["launch_serial"] == 2:
                row["mapped"] = False
        world.shape.desktop["launches"][1]["process"] = None
        world.adapter.native_leases.await_exit(owned, world.deadline())
        world.adapter.native_leases.require_ended(owned)
        with self.assertRaisesRegex(StaleObservation, "did not acquire"):
            world.adapter.native_leases.require(world.shape.window_ref().instance, world.deadline())
        self.assertEqual(world.requested_births(), {(102, 502), (202, 602), (303, 703)})
        self.assertTrue(all(not request["terminate"] for request in world.native_requests))

    def test_root_absence_with_live_peer_is_owned_but_never_observed_birth_is_incomplete(self):
        world = NativeWorld("peer-only")
        world.perform()
        world.retire()
        world.adapter.native_leases.require_retired()
        self.assertEqual(world.requested_births(), {(202, 602)})
        empty = NativeWorld("no-birth")
        empty.perform()
        with self.assertRaises(RuntimeError) as raised:
            empty.retire()
        self.assertTrue(any("never exposed" in note for note in raised.exception.__notes__))
        with self.assertRaises(RuntimeError):
            empty.adapter.native_leases.require_retired()
        self.assertEqual(empty.native_requests, [])

    def test_external_launch_watch_requires_a_trigger_and_never_replays_it(self):
        world = NativeWorld()
        tracker = world.adapter.native_leases
        deadline = world.deadline()
        watch = tracker.begin("fixture", tracker.read(deadline), deadline)
        with self.assertRaisesRegex(RuntimeError, "not been consumed"):
            watch.await_instance(deadline=deadline)
        watch.dispatching()
        world.create(focused=False)
        instance = watch.await_instance(deadline=deadline)
        self.assertFalse(instance.focused)
        tracker.require(instance, deadline)
        with self.assertRaisesRegex(RuntimeError, "already consumed"):
            watch.dispatching()
        world.retire()
        self.assertEqual(world.inputs, [])
        self.assertEqual(world.requested_births(), {(102, 502), (202, 602)})

    def test_foreign_tracker_and_retired_epoch_refuse_before_transport(self):
        world = NativeWorld()
        other = NativeWorld()
        with self.assertRaises(StaleObservation):
            GuestOperationAdapter(world, world.receivers, world.executor.ledger,
                                  native_leases=other.adapter.native_leases)
        world.perform()
        commands = tuple(world.commands)
        world.observation_authority.invalidate()
        with self.assertRaises(StaleObservation):
            world.retire()
        with self.assertRaises(StaleObservation):
            world.adapter.native_leases.require_retired()
        self.assertEqual(tuple(world.commands), commands)
        self.assertEqual(world.native_requests, [])

    def test_final_geometry_refusal_does_not_arm_a_native_acquisition(self):
        world = NativeWorld()
        # Every refused final look withholds the press and prepares again; a
        # control that keeps moving ends at the deadline, never pressed.
        world.mode = "move-after-every-confirm"
        with self.assertRaises(OperationExpired):
            world.perform()
        world.create()
        world.retire()
        world.adapter.native_leases.require_retired()
        self.assertEqual(world.inputs, [])
        self.assertEqual(world.native_requests, [])


class RetirementFixture:
    """Finite fixture endpoints; runner, native tracker and ledger stay real."""

    def __init__(self, world, bridge, mode):
        self.world, self.bridge, self.mode = world, bridge, mode
        world.bridge = bridge
        self.resolve_client = lambda value: value

    def retire_dependents(self, *, deadline):
        self.world.order.append("dependents")
        if self.mode == "dependent-timeout":
            self.world.sleep(deadline.remaining)
            deadline.check("controlled held child termination")
        if self.mode == "dependent-failure":
            raise RuntimeError("controlled held child failed")

    def restore_resources(self, *, deadline):
        self.world.order.append("restore")
        try:
            self.bridge.require_native_retired()
            self.world.order.append("restored-settings")
        finally:
            self.world.order.append("removed-own-rule")


@contextmanager
def native_case(world, *, mode="normal"):
    factory = lambda guest, bridge, observations: RetirementFixture(world, bridge, mode)
    # Only finite fixture construction and the clock are controlled. Actual
    # guarded case invocation and all three cleanup stages remain in charge.
    original_after = Deadline.after
    def after(seconds, **kwargs):
        return original_after(seconds, clock=world.clock)
    with mock.patch("vm_acceptance.shortcut_fixture_backend.GuestShortcutFixtures", factory), \
            mock.patch("vm_acceptance.shortcut_experiments.bind_shortcut_experiments", return_value={}), \
            mock.patch("vm_acceptance.scenario_runtime.Deadline.after", after), world.endpoints():
        yield


class CompletedNativeRetirement(unittest.TestCase):
    """An acquired launch settled before its session ends retires without it."""

    def world(self):
        world, bridge, instance = _launched_seedterm()
        world.native_requests.clear()
        return world, bridge, instance

    def test_a_finished_launch_retires_without_asking_the_ended_desktop(self):
        world, bridge, instance = self.world()
        bridge.finish_native(instance, world.deadline())
        self.assertTrue(world.native_requests)
        _assert_reap_only(self, world)
        world.observe_desktop = mock.Mock(side_effect=ConnectionError("the session has ended"))
        world.retire()
        bridge.require_native_retired()
        world.observe_desktop.assert_not_called()

    def test_an_exit_alone_still_leaves_retirement_to_ask_the_desktop(self):
        world, bridge, instance = self.world()
        bridge.await_native_exit(instance, world.deadline())
        world.observe_desktop = mock.Mock(side_effect=ConnectionError("the session has ended"))
        with self.assertRaisesRegex(RuntimeError, "incomplete"):
            world.retire()


class CompletedTerminalRetirement(unittest.TestCase):
    def world(self, *, borrowed=False):
        from vm_acceptance.terminal_command import ShellIdentity
        from vm_acceptance.terminal_operations import PromptReceipt, TerminalStartup, TerminalTransferRecord
        world, bridge, instance = _launched_seedterm()
        terminal = WindowRef(instance)
        record = TerminalTransferRecord(terminal, "ab" * 16, "/home/seedtest/.owned-startup",
            PromptReceipt(ShellIdentity(302, 702, 99), 2), TerminalStartup.LOGIN_INITIALIZER, True)
        bridge.bind_terminal_record(record, borrowed=borrowed)
        ssh = world.ssh
        def transport(command, **kwargs):
            if command.startswith("sudo sh -c ") and "seeddesk-terminal-" in command:
                world.order.append("profile-retired")
                return SimpleNamespace(returncode=0, stdout="", stderr="")
            return ssh(command, **kwargs)
        world.ssh = transport
        bridge.await_native_exit(terminal.instance, world.deadline())
        world.native_requests.clear()
        world.order.clear()
        return world, bridge, terminal, record

    def test_original_wrapper_client_and_bash_reap_precedes_provider_stop(self):
        world, bridge, terminal, record = self.world()
        bridge.finish_native_terminal(terminal, world.deadline())
        self.assertEqual(world.requested_births(), {(102, 502), (202, 602), (302, 702)})
        self.assertEqual(world.order, ["native-retirement", "profile-retired"])
        _assert_reap_only(self, world)
        world.observe_desktop = mock.Mock(side_effect=ConnectionError("original provider stopped"))
        world.retire()
        bridge.require_native_retired()
        world.observe_desktop.assert_not_called()
        with self.assertRaises(StaleObservation):
            bridge.terminal_custody_record(terminal)
        with self.assertRaises(StaleObservation):
            bridge.bind_terminal_record(record, borrowed=False)

    def test_pending_or_failed_strict_birth_read_keeps_terminal_custody(self):
        for state, error in (("live", OperationExpired), ("error", RuntimeError)):
            with self.subTest(state=state):
                world, bridge, terminal, record = self.world()
                world.native_state = state
                with self.assertRaises(error):
                    bridge.finish_native_terminal(terminal, world.deadline())
                self.assertEqual(bridge.terminal_custody_record(terminal), record)
                self.assertNotIn("profile-retired", world.order)
                _assert_reap_only(self, world)

    def test_borrowed_terminal_and_unresolved_acquisition_keep_their_owners(self):
        world, bridge, terminal, _ = self.world(borrowed=True)
        with self.assertRaises(StaleObservation):
            bridge.finish_native_terminal(terminal, world.deadline())
        self.assertEqual(world.native_requests, [])
        world, bridge, terminal, _ = self.world()
        unknown = bridge.native_launch("fixture", world.deadline())
        unknown.dispatching()
        bridge.finish_native_terminal(terminal, world.deadline())
        with self.assertRaisesRegex(RuntimeError, "incomplete"):
            world.retire()
        with self.assertRaisesRegex(RuntimeError, "not all proven retired"):
            bridge.require_native_retired()


class NativeRunnerContracts(unittest.TestCase):
    def _invoke(self, world, body, *args):
        VmCase("native", body, resources=ScenarioResources.SHORTCUTS).invoke(world, *args)

    def _run_perform(self, world, *, mode="normal"):
        with ordinary_source(_PERFORM_BODY) as body, native_case(world, mode=mode):
            self._invoke(world, body, world.action, world.outcome, world.deadline())

    def test_runner_retires_a_launch_even_when_the_case_forgets_to_adopt_or_close_it(self):
        world = NativeWorld()
        self._run_perform(world)
        self.assertEqual(world.requested_births(), {(102, 502), (202, 602)})
        self.assertEqual([item for item in world.order if item in {
            "dependents", "native-retirement", "restore", "restored-settings", "removed-own-rule"}],
            ["dependents", "native-retirement", "restore", "restored-settings", "removed-own-rule"])
        self.assertEqual(len(world.inputs), 1)

    def test_dependent_failure_or_timeout_cannot_skip_native_retirement_or_safe_restoration(self):
        for mode in ("dependent-failure", "dependent-timeout"):
            with self.subTest(mode=mode):
                world = NativeWorld()
                with self.assertRaises(RuntimeError):
                    self._run_perform(world, mode=mode)
                self.assertEqual(world.requested_births(), {(102, 502), (202, 602)})
                self.assertIn("restored-settings", world.order)
                self.assertIn("removed-own-rule", world.order)
                self.assertLessEqual(world.now, 30)
                self.assertTrue(all(request["seconds"] <= 10 for request in world.native_requests))

    def test_unadopted_failed_focus_writer_blocks_restore_but_not_owned_rule_removal(self):
        world = NativeWorld("unmapped")
        world.native_state = "timed_out"
        with self.assertRaises(OperationExpired) as raised:
            self._run_perform(world)
        self.assertEqual(world.requested_births(), {(102, 502), (202, 602)})
        self.assertIn("removed-own-rule", world.order)
        self.assertNotIn("restored-settings", world.order)
        self.assertTrue(any("retirement" in note for note in raised.exception.__notes__))
        self.assertEqual(len(world.inputs), 1)

    def test_construction_failure_still_retires_a_triggered_native_launch(self):
        world = NativeWorld()
        failure = RuntimeError("fixture attachment failed after its native launch")
        def construct(guest, bridge, observations):
            deadline = world.deadline()
            watch = bridge.native_launch("fixture", deadline)
            watch.dispatching()
            world.create()
            watch.await_instance(deadline=deadline)
            raise failure
        with native_case(world), ordinary_source(_PASS_BODY) as body:
            with mock.patch("vm_acceptance.shortcut_fixture_backend.GuestShortcutFixtures", construct):
                with self.assertRaises(RuntimeError) as raised:
                    self._invoke(world, body)
        self.assertIs(raised.exception, failure)
        self.assertEqual(world.requested_births(), {(102, 502), (202, 602)})
        self.assertEqual(world.inputs, [])

    def test_terminal_startup_attachment_failure_keeps_the_actual_launch_owned(self):
        world = NativeWorld()
        failure = RuntimeError("the terminal startup receipt did not attach")
        attached = []
        @contextmanager
        def startup(owner, *, deadline):
            def attach(window, *, deadline):
                attached.append(window)
                raise failure
            yield SimpleNamespace(attach=attach)
        def construct(guest, bridge, observations):
            bridge.new_terminal(world.deadline())
            raise AssertionError("a failed attachment returned")
        with native_case(world), ordinary_source(_PASS_BODY) as body:
            with mock.patch("vm_acceptance.shortcut_fixture_backend.GuestShortcutFixtures", construct), \
                    mock.patch("vm_acceptance.terminal_operations.TerminalOperations.launch_readiness", startup):
                with self.assertRaises(RuntimeError) as raised:
                    self._invoke(world, body)
        self.assertIs(raised.exception, failure)
        self.assertEqual(len(attached), 1)
        self.assertEqual(attached[0].instance.application, "seedterm")
        self.assertEqual(world.requested_births(), {(102, 502), (202, 602)})
        self.assertEqual([item[:2] for item in world.inputs], [("key", "meta_l-q")])

    def test_saved_native_bridge_cannot_reenter_after_its_runner_has_retired_the_case(self):
        world = NativeWorld()
        with native_case(world), ordinary_source(_PASS_BODY) as body:
            self._invoke(world, body)
        commands = tuple(world.commands)
        with self.assertRaises(IncompleteOperation):
            world.bridge.require_native_retired()
        with self.assertRaises(IncompleteOperation):
            world.bridge.native_launch("fixture", world.deadline())
        self.assertEqual(tuple(world.commands), commands)
        self.assertEqual(world.inputs, [])


class LaunchesAreWaitedForByTheirWindowAlone(unittest.TestCase):
    """Wait on a launch's window alone and observe keyboard hand-over rather than demanding it: item
    47 (`vm-desktop-sshfs-recovery`) timed out at 450 s because app-requested launches only get
    focus within `FOREGROUND_LAUNCH_MICROS` (`crates/seeddesk-desktop/src/desktop/foreground.rs`),
    whereas desktop launches (`Meta+Q`) get it whenever their window arrives.
    """

    def bridge(self, world):
        return _scenario_bridge(world)

    @contextmanager
    def keyboard_and_startup(self, world):
        def give(guest, instance, *, deadline, through=None, await_focus=True):
            world.inputs.append(("keyboard", instance.window, world.now))
            for window in world.shape.desktop["windows"]:
                window["focused"] = window["id"] == instance.window

        attached = []

        @contextmanager
        def startup(owner, *, deadline):
            yield SimpleNamespace(attach=lambda window, *, deadline: attached.append(window))

        with mock.patch("vm_acceptance.scenario_driver.focus_owned_window", give, create=True), \
                mock.patch("vm_acceptance.terminal_operations.TerminalOperations.launch_readiness", startup):
            yield attached

    def _assert_desktop_terminal_launch(self, mode="normal"):
        world = NativeWorld(mode)
        bridge = self.bridge(world)
        with world.endpoints(), self.keyboard_and_startup(world) as attached:
            terminal = bridge.new_terminal(world.deadline())
        self.assertEqual([entry[:2] for entry in world.inputs], [("key", "meta_l-q")])
        self.assertTrue(terminal.instance.focused)
        self.assertEqual(attached, [terminal])

    def test_a_window_launched_at_a_programs_request_is_given_the_keyboard_after_its_window(self):
        world, bridge, watch = _start_native_launch(focused=False)
        window = WindowRef(watch.await_instance(deadline=world.deadline()))
        with world.endpoints(), self.keyboard_and_startup(world):
            given = bridge.give_keyboard(window, world.deadline())
        self.assertEqual([entry[:2] for entry in world.inputs], [("keyboard", window.instance.window)])
        self.assertTrue(given.focused)

    def test_the_desktops_own_launch_that_never_takes_the_keyboard_is_not_given_it(self):
        # The desktop's promise is what Meta+Q's cases rest on: a terminal it never hands the keyboard is a
        # failure of that promise, reported at the operation's bound, not covered by the case's own input.
        world = NativeWorld("unfocused")
        bridge = self.bridge(world)
        with world.endpoints(), self.keyboard_and_startup(world), self.assertRaises(OperationExpired):
            bridge.new_terminal(world.deadline())
        self.assertEqual([entry[:2] for entry in world.inputs], [("key", "meta_l-q")])

    def test_a_terminal_that_arrives_with_the_keyboard_is_given_nothing(self):
        self._assert_desktop_terminal_launch()

    def test_a_launch_watch_waits_for_the_window_and_cannot_demand_the_keyboard(self):
        world, _, watch = _start_native_launch(focused=False)
        with self.assertRaises(TypeError):
            watch.await_instance(deadline=world.deadline(), focused=True)
        instance = watch.await_instance(deadline=world.deadline())
        self.assertFalse(instance.focused)
        self.assertEqual(world.inputs, [])

    def test_the_desktops_own_launch_is_awaited_until_the_desktop_hands_it_the_keyboard(self):
        # Review 119 DX.5: Meta+Q is the desktop's own launch, which the desktop gives the keyboard whenever its
        # window arrives (handle_window_arrival); the generation can decide that a moment after the window is
        # mapped. The case observes the hand-over and sends nothing of its own.
        self._assert_desktop_terminal_launch("focus-late")
