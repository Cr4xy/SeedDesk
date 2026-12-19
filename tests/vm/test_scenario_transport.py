"""The real Guest boundary refuses aliases, mixed batches and expired grants."""
from contextvars import copy_context
from threading import Thread
import unittest

from idle_guest import idle_guest
from vm_acceptance.configuration import Clock
from vm_acceptance.operation import Deadline, operation_scope, own_resource
from vm_acceptance.operation_executor import CaseLedger, IncompleteOperation
from vm_acceptance.pointer import double_click_left
from vm_acceptance.scenario_transport import (
    AccessPurpose, TransportRefused, case_transport_scope, transport_access,
)


def key(down, name="a"):
    return {"events": [{"type": "key", "data": {
        "down": down, "key": {"type": "qcode", "data": name}}}]}


class Monitor:
    def __init__(self):
        self.calls = []

    def execute(self, execute, arguments=None):
        self.calls.append((execute, arguments))
        return {"return": {}}

    def execute_many(self, commands, **kwargs):
        self.calls.extend(commands)
        return [{"return": {}} for _ in commands]


def guest(cleanup):
    # The actual Guest, built by its own constructor and never started. Only its
    # remote monitor endpoint is controlled; refused SSH must not reach one.
    value = idle_guest(cleanup)
    value.qmp_session = Monitor()
    return value


class ScenarioTransportContracts(unittest.TestCase):
    def test_unknown_and_alternate_monitor_commands_do_not_gain_observation_authority(self):
        for execute in ("send-key", "future-input-command", "system_reset"):
            vm = guest(self.addCleanup)
            with case_transport_scope(vm, CaseLedger()), transport_access(vm, AccessPurpose.OBSERVATION):
                with self.assertRaises(TransportRefused):
                    vm.qmp(execute, {"keys": [{"type": "qcode", "data": "a"}]})
            self.assertEqual(vm.qmp_session.calls, [])

    def test_command_carried_gesture_cannot_escape_through_fixture_ssh(self):
        vm = guest(self.addCleanup)
        with case_transport_scope(vm, CaseLedger()), transport_access(vm, AccessPurpose.FIXTURE):
            with self.assertRaises(TransportRefused):
                double_click_left(vm)
        self.assertEqual(vm.qmp_session.calls, [])

    def test_retained_raw_guest_alias_is_refused_and_failure_is_sticky(self):
        vm = guest(self.addCleanup)
        send = vm.ssh
        ledger = CaseLedger()
        with case_transport_scope(vm, ledger):
            with self.assertRaises(TransportRefused):
                send("must never reach a shell")
            with self.assertRaises(IncompleteOperation):
                ledger.assert_accepted()
        self.assertEqual(vm.qmp_session.calls, [])

    def test_mixed_batch_is_checked_before_even_its_observational_prefix(self):
        for purpose in (AccessPurpose.OBSERVATION, AccessPurpose.FIXTURE):
            with self.subTest(purpose=purpose):
                vm = guest(self.addCleanup)
                ledger = CaseLedger()
                with case_transport_scope(vm, ledger), transport_access(vm, purpose):
                    with self.assertRaises(TransportRefused):
                        vm.qmp_many([("query-status", None), ("input-send-event", key(True))])
                    with self.assertRaises(IncompleteOperation):
                        ledger.assert_accepted()
                self.assertEqual(vm.qmp_session.calls, [])

    def test_human_monitor_input_commands_are_refused_in_scenarios(self):
        for command in ("sendkey ctrl-f9 20", "mouse_move 0 0", "mouse_button 1"):
            for purpose in (AccessPurpose.FIXTURE, AccessPurpose.EXPERIMENT):
                with self.subTest(command=command, purpose=purpose):
                    vm = guest(self.addCleanup)
                    with case_transport_scope(vm, CaseLedger()), transport_access(vm, purpose):
                        with self.assertRaises(TransportRefused):
                            vm.qmp("human-monitor-command", {"command-line": command})
                    self.assertEqual(vm.qmp_session.calls, [])

    def test_copied_access_context_expires_with_its_lexical_owner(self):
        vm = guest(self.addCleanup)
        with case_transport_scope(vm, CaseLedger()):
            with transport_access(vm, AccessPurpose.OBSERVATION):
                retained = copy_context()
                vm.qmp("query-status")
            with self.assertRaises(TransportRefused):
                retained.run(vm.qmp, "query-status")
        self.assertEqual(vm.qmp_session.calls, [("query-status", None)])

    def test_thread_without_inherited_context_cannot_use_the_bound_guest(self):
        vm = guest(self.addCleanup)
        failures = []
        def attempt():
            try:
                vm.qmp("query-status")
            except TransportRefused as error:
                failures.append(error)
        with case_transport_scope(vm, CaseLedger()), transport_access(vm, AccessPurpose.OBSERVATION):
            thread = Thread(target=attempt)
            thread.start()
            thread.join()
            self.assertFalse(thread.is_alive())
        self.assertEqual(len(failures), 1)
        self.assertEqual(vm.qmp_session.calls, [])

    def test_owned_resource_retains_release_only_after_dispatch_access_ends(self):
        vm = guest(self.addCleanup)
        with case_transport_scope(vm, CaseLedger()):
            with operation_scope(Deadline.after(1, dilate=False, clock=Clock(lambda: 0, lambda seconds: None))):
                with transport_access(vm, AccessPurpose.DISPATCH):
                    own_resource("owned-key", lambda: vm.qmp("input-send-event", key(False)))
            self.assertEqual(vm.qmp_session.calls, [("input-send-event", key(False))])
        vm = guest(self.addCleanup)
        with case_transport_scope(vm, CaseLedger()):
            with self.assertRaises(TransportRefused):
                with operation_scope(Deadline.after(1, dilate=False, clock=Clock(lambda: 0, lambda seconds: None))):
                    with transport_access(vm, AccessPurpose.DISPATCH):
                        own_resource("bad-retirement", lambda: vm.qmp("input-send-event", key(True)))
        self.assertEqual(vm.qmp_session.calls, [])

    def test_preparation_can_confirm_the_picker_but_cannot_capture_a_business_chord(self):
        vm = guest(self.addCleanup)
        with case_transport_scope(vm, CaseLedger()), transport_access(vm, AccessPurpose.PREPARATION):
            vm.qmp("input-send-event", key(True, "ret"))
            vm.qmp("input-send-event", key(False, "ret"))
            with self.assertRaises(TransportRefused):
                vm.qmp("input-send-event", key(True, "f9"))
        self.assertEqual(vm.qmp_session.calls, [
            ("input-send-event", key(True, "ret")), ("input-send-event", key(False, "ret"))])

    def test_copied_context_stays_retired_after_guest_release_and_cannot_borrow_the_next_case(self):
        vm = guest(self.addCleanup)
        first = CaseLedger()
        with case_transport_scope(vm, first):
            with transport_access(vm, AccessPurpose.OBSERVATION, owner=first):
                retained = copy_context()
                vm.qmp("query-status")
        records = first.records
        with self.assertRaises(TransportRefused):
            retained.run(vm.qmp, "query-status")
        second = CaseLedger()
        with case_transport_scope(vm, second):
            with self.assertRaises(TransportRefused):
                retained.run(vm.qmp, "query-status")
            with self.assertRaises(IncompleteOperation):
                second.assert_accepted()
        self.assertEqual(first.records, records)
        self.assertEqual(vm.qmp_session.calls, [("query-status", None)])

    def test_an_old_private_adapter_cannot_mint_access_to_a_later_cases_guest(self):
        from test_scenario_driver import DriverWorld
        world = DriverWorld()
        first = world.executor.ledger
        with case_transport_scope(world, first):
            retained = copy_context()
        second = CaseLedger()
        with case_transport_scope(world, second):
            with self.assertRaises(TransportRefused):
                retained.run(world.adapter.observe, world.deadline())
            with self.assertRaises(IncompleteOperation):
                second.assert_accepted()
        self.assertEqual(world.commands, [])
        self.assertEqual(world.inputs, [])
