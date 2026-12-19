from contextlib import contextmanager, ExitStack
import json
from types import SimpleNamespace
import unittest
from unittest import mock

import sys as _dilation_sys
from pathlib import Path as _dilation_path
from unittest import mock as _dilation_mock

_dilation_sys.path.insert(0, str(_dilation_path(__file__).resolve().parents[2] / "scripts"))
import host_pressure  # noqa: E402

# Fake-clock/real-subprocess tests assert nominal budgets; pin host dilation to 1 here
# (test_host_pressure covers dilation) so budgets read as written.
_HOST_DILATION_PIN = None


def setUpModule():
    global _HOST_DILATION_PIN
    _HOST_DILATION_PIN = _dilation_mock.patch.object(host_pressure, "GENEROUS_STALL_FACTOR", 1.0)
    _HOST_DILATION_PIN.start()


def tearDownModule():
    if _HOST_DILATION_PIN is not None:
        _HOST_DILATION_PIN.stop()
from test_native_leases import NativeWorld
from test_scenario_runtime import ordinary_source
from vm_acceptance import scenario_runtime
from vm_acceptance.continuity_pool import RunFixturePool
from vm_acceptance.continuity_fixtures import ContinuityKind, OwnedFixtureRef
from vm_acceptance.fixture_values import FrozenFixtures, validate
from native_process_fixture import native_request
from vm_acceptance.operation import Deadline, OperationExpired, StaleObservation
from vm_acceptance.operation_executor import IncompleteOperation
from vm_acceptance.scenario_graph import VM_FIXTURE_SPECS, VmCase, VmFixture, VmScenarioGraph
from vm_acceptance.scenario_resources import ScenarioResources


_NATIVE = VmFixture.DESKTOP_NATIVE_CONTINUITY
_SOURCE = '''from vm_acceptance.operation_executor import KeyChord
from vm_acceptance.ui_outcomes import NewApplication, WindowState
from vm_acceptance.continuity_fixtures import OwnedFixtureRef

def launch(context):
    deadline = context.deadline(1, dilate=False)
    shell = context.observations.shell(deadline=deadline)
    result = context.ui.perform(KeyChord(shell, ('meta_l', 'q')),
                                NewApplication('seedterm'), deadline=deadline)
    return result.evidence.windows[0]

def body(context):
    window = launch(context)
    reference = context.continuity.retain('desktop_native_continuity', window,
                                         deadline=context.deadline(1, dilate=False))
    return reference

def middle(context):
    launch(context)

def consumer(context, reference):
    window = context.continuity.window(reference, deadline=context.deadline(1, dilate=False))
    context.observations.wait(WindowState(window, mapped=True),
                              deadline=context.deadline(1, dilate=False))
'''


class ContinuityWorld(NativeWorld):
    """Only canonical/process transport and finite fixture side effects vary."""

    def __init__(self, fault=None):
        super().__init__()
        self.fault = fault
        self.case_number = 0
        self.events = []
        self.dead = set()
        self.bound = []
        self.late_peer = False
        self.cleanup_bounds = []
        self.natural_at = None
        self.broker_stopped = False
        self.restart_acknowledged = False
        self.stopped_provider_reads = 0
        self.session_controls = False

    def key(self, guest, keys):
        if keys == 'meta_l-q':
            for row in self.shape.desktop['windows']:
                row['focused'] = False
            self.inputs.append(('key', keys, self.now))
            # A launch is its window: the failing second launch maps none.
            self.create(application='seedterm', mapped=not (
                self.fault == 'unmapped' and self.case_number == 2))
            return
        if keys == 'alt-f4' and self.fault == 'natural-finish':
            focused = [row for row in self.shape.desktop['windows'] if row['focused']]
            if len(focused) != 1 or focused[0]['launch_serial'] != 2:
                raise AssertionError('the close did not target the retained terminal')
            self.inputs.append(('key', keys, self.now))
            self.shape.desktop['windows'].remove(focused[0])
            self.shape.desktop['windows_total'] -= 1
            self.natural_at = self.now + .3
            return
        super().key(guest, keys)

    def observe_desktop(self):
        if self.broker_stopped and not self.restart_acknowledged:
            self.stopped_provider_reads += 1
            raise ConnectionError("the original broker no longer serves its provider")
        if self.case_number == 2 and self.fault == 'late-peer' and not self.late_peer:
            row = self.shape.window(19, 2, focused=False)
            row['application_id'] = 'seedterm'
            row['client_process'] = {'pid': 303, 'start_ticks': 703}
            self.shape.desktop['windows'].append(row)
            self.shape.desktop['windows_total'] += 1
            self.late_peer = True
        return super().observe_desktop()

    def ssh(self, command, **kwargs):
        request = native_request(command)
        if request is not None:
            births = {tuple(value) for value in request['processes']}
            self.native_requests.append(request)
            self.events.append(('native', self.case_number, frozenset(births)))
            self.cleanup_bounds.append(request['seconds'])
            if self.natural_at is not None and self.now >= self.natural_at:
                self.dead.update({(102, 502), (202, 602)})
            if request['terminate'] and self.fault != 'native-error':
                self.dead.update(births)
                self.shape.desktop['windows'][:] = [row for row in self.shape.desktop['windows']
                    if (row['client_process']['pid'], row['client_process']['start_ticks']) not in self.dead]
                self.shape.desktop['windows_total'] = len(self.shape.desktop['windows'])
                if self.fault == 'natural-finish' and self.case_number == 2:
                    for row in self.shape.desktop['windows']:
                        row['focused'] = row['launch_serial'] == 2
                for row in self.shape.desktop['launches']:
                    process = row['process']
                    if process is not None and (process['pid'], process['start_ticks']) in self.dead:
                        row['process'] = None
            rows = [{'pid': pid, 'start_ticks': birth,
                     'state': 'gone' if (pid, birth) in self.dead else 'error' if self.fault == 'native-error' else 'live'}
                    for pid, birth in request['processes']]
            return SimpleNamespace(returncode=0, stdout=json.dumps(rows), stderr='')
        if self.case_number == 2 and self.fault == 'late-peer' and 'seeddeskctl ui-inventory' in command:
            raise ConnectionError('inventory failed after the retained peer was published')
        return super().ssh(command, **kwargs)

    def fixture(self, guest, bridge, observations):
        self.case_number += 1
        number = self.case_number
        self.events.append(('construct', number))
        self.bound.append(bridge)
        if self.fault == 'stale' and number == 2:
            self.observation_authority.invalidate()

        def dependents(*, deadline):
            self.events.append(('dependents', number))
            if self.fault == 'dependent-timeout' and number == 2:
                self.sleep(deadline.remaining)
                deadline.check('the controlled finite dependent retirement')

        def restore(*, deadline):
            self.events.append(('restore', number))
            if self.fault == 'writer-restoration' and number == 1:
                bridge.require_native_retired()
            if self.fault == 'restore-error' and number == 2:
                raise RuntimeError('finite restoration refused')

        def stop_original(*, replacement, deadline):
            self.broker_stopped = True
            self.natural_at = self.now + .3
            if replacement:
                self.shape.desktop['session_id'] = 'replacement-session'
            self.shape.desktop.update(launches=[], windows=[], launches_total=0, windows_total=0)

        def acknowledge_restart(*, deadline):
            bridge.session_restarted()
            self.restart_acknowledged = True

        return SimpleNamespace(resolve_client=lambda value: value,
                               retire_dependents=dependents, restore_resources=restore,
                               stop_original=stop_original, acknowledge_restart=acknowledge_restart)

    def endpoints(self):
        stack = ExitStack()
        stack.enter_context(super().endpoints())
        stack.enter_context(mock.patch('vm_acceptance.shortcut_fixture_backend.GuestShortcutFixtures', self.fixture))
        stack.enter_context(mock.patch.object(scenario_runtime, 'scenario_budget',
            lambda seconds, **kwargs: self.deadline(seconds)))
        stack.enter_context(mock.patch.object(scenario_runtime, 'Deadline',
            SimpleNamespace(after=lambda seconds: self.deadline(seconds))))
        if self.session_controls:
            from vm_acceptance import shortcut_fixtures
            # A finite test-only stop/restart endpoint changes the producer's
            # availability. The ordinary ledger, graph and custody stay real.
            methods = {name: value for name, value in vars(shortcut_fixtures.ShortcutFixtures).items()
                       if not name.startswith('_') and callable(value)}
            methods.update(stop_original=lambda: None, acknowledge_restart=lambda: None)
            protocol = type('ControlledSessionFixture', (), methods)
            stack.enter_context(mock.patch.object(shortcut_fixtures, 'ShortcutFixtures', protocol))
            stack.enter_context(mock.patch.object(shortcut_fixtures, 'bind_shortcut_fixtures', lambda value: value))
        return stack


class ContinuityPoolContracts(unittest.TestCase):
    @contextmanager
    def graph(self, source=_SOURCE, *, raw_middle=False):
        with ordinary_source(source) as producer:
            functions = producer.__globals__
            cases = (
                VmCase('producer', producer, provides=(_NATIVE,), resources=ScenarioResources.SHORTCUTS),
                VmCase('middle', functions['middle'], depends_on=('producer',),
                       resources=None if raw_middle else ScenarioResources.SHORTCUTS),
                VmCase('consumer', functions['consumer'], depends_on=('middle',), requires=(_NATIVE,),
                       resources=ScenarioResources.SHORTCUTS),
            )
            yield VmScenarioGraph('fixture', cases)

    def test_owned_terminal_a_survives_successful_b_then_retires_at_declared_final_use(self):
        world = ContinuityWorld()
        with self.graph() as graph, world.endpoints():
            values = graph.execute(world, graph.plan())
        self.assertEqual(set(values), {_NATIVE})
        self.assertEqual([event for event in world.events if event[0] == 'native'], [
            ('native', 2, frozenset({(103, 503), (203, 603)})),
            ('native', 3, frozenset({(102, 502), (202, 602)})),
        ])
        self.assertEqual(len(world.inputs), 2)
        self.assertNotIn((101, 501), world.dead)
        self.assertNotIn((201, 601), world.dead)
        self.assertTrue(all(seconds <= 10 for seconds in world.cleanup_bounds))
        for bridge in world.bound:
            with self.assertRaises(IncompleteOperation):
                bridge.require_native_retired()

    def test_final_use_reaps_retained_births_after_stop_or_atomic_replacement_without_old_provider(self):
        for replacement in (False, True):
            with self.subTest(replacement=replacement):
                source = _SOURCE.split('def consumer(context, reference):', 1)[0] + f'''
def consumer(context, reference):
    deadline = context.deadline(1, dilate=False)
    context.continuity.window(reference, deadline=deadline)
    context.fixtures.stop_original(replacement={replacement!r}, deadline=deadline)
    context.continuity.finish(reference, deadline=deadline)
    context.fixtures.acknowledge_restart(deadline=deadline)
'''
                world = ContinuityWorld()
                world.session_controls = True
                with self.graph(source) as graph, world.endpoints():
                    graph.execute(world, graph.plan())
                self.assertTrue(world.restart_acknowledged)
                self.assertEqual(world.stopped_provider_reads, 0)
                self.assertGreaterEqual(world.now, world.natural_at)
                final = [request for request in world.native_requests
                         if {tuple(item) for item in request['processes']} == {(102, 502), (202, 602)}]
                self.assertGreaterEqual(len(final), 2)
                self.assertTrue(all(request.get('require_reaped') and not request['terminate'] for request in final))

    def test_reset_before_final_retirement_and_old_reference_after_finish_are_refused(self):
        for action in ('early-reset', 'old-reference', 'repeat-finish'):
            with self.subTest(action=action):
                finish = ('    context.continuity.finish(reference, deadline=deadline)\n'
                          if action != 'early-reset' else '')
                last = ('    context.continuity.window(reference, deadline=deadline)\n'
                        if action == 'old-reference' else
                        '    context.continuity.finish(reference, deadline=deadline)\n'
                        if action == 'repeat-finish' else
                        '    context.fixtures.acknowledge_restart(deadline=deadline)\n')
                source = _SOURCE.split('def consumer(context, reference):', 1)[0] + '''
def consumer(context, reference):
    deadline = context.deadline(1, dilate=False)
    context.continuity.window(reference, deadline=deadline)
    context.fixtures.stop_original(replacement=True, deadline=deadline)
''' + finish + last
                world = ContinuityWorld()
                world.session_controls = True
                failure = RuntimeError if action == 'repeat-finish' else StaleObservation
                with self.graph(source) as graph, world.endpoints(), self.assertRaises(failure):
                    graph.execute(world, graph.plan())
                self.assertFalse(world.restart_acknowledged)
                self.assertEqual(len(world.inputs), 2)

    def test_failed_body_or_whole_return_never_seals_a_reserved_export(self):
        endings = (("raise RuntimeError('body failed')", RuntimeError),
                   ('return reference, False', RuntimeError),
                   ("raise KeyboardInterrupt('case cancelled')", KeyboardInterrupt))
        for ending, failure in endings:
            with self.subTest(ending=ending):
                world = ContinuityWorld()
                source = _SOURCE.replace('    return reference\n', '    ' + ending + '\n')
                with self.graph(source) as graph, world.endpoints(), self.assertRaises(failure):
                    graph.execute(world, graph.plan())
                self.assertEqual(world.case_number, 1)
                self.assertEqual(world.dead, {(102, 502), (202, 602)})
                self.assertEqual(len(world.inputs), 1)
                self.assertIn(('restore', 1), world.events)

    def test_reconstructed_reference_is_not_an_issued_consumer_capability(self):
        world = ContinuityWorld()
        source = _SOURCE.replace('def consumer(context, reference):\n',
            'def consumer(context, reference):\n    reference = OwnedFixtureRef(reference.kind, reference.allocation)\n')
        with self.graph(source) as graph, world.endpoints(), self.assertRaises(StaleObservation):
            graph.execute(world, graph.plan())
        self.assertEqual(world.dead, {(102, 502), (202, 602), (103, 503), (203, 603)})
        self.assertEqual(len(world.inputs), 2)

    def test_failed_launch_b_retires_b_and_the_retained_a_in_one_native_batch(self):
        world = ContinuityWorld('unmapped')
        with self.graph() as graph, world.endpoints(), self.assertRaises(OperationExpired):
            graph.execute(world, graph.plan())
        native = [event for event in world.events if event[0] == 'native']
        self.assertEqual(native, [('native', 2, frozenset({(102, 502), (202, 602), (103, 503), (203, 603)}))])
        self.assertEqual(world.case_number, 2)
        self.assertIn(('restore', 2), world.events)
        self.assertEqual(len(world.inputs), 2)

    def test_late_peer_is_retained_before_unrelated_inventory_failure(self):
        world = ContinuityWorld('late-peer')
        with self.graph() as graph, world.endpoints(), self.assertRaises(ConnectionError):
            graph.execute(world, graph.plan())
        self.assertEqual(world.dead, {(102, 502), (202, 602), (303, 703)})
        self.assertEqual(len(world.inputs), 1)
        self.assertTrue(world.late_peer)

    def test_dependent_timeout_keeps_native_and_restoration_attempts_in_the_original_budget(self):
        world = ContinuityWorld('dependent-timeout')
        with self.graph() as graph, world.endpoints(), self.assertRaises(OperationExpired):
            graph.execute(world, graph.plan())
        self.assertEqual(world.dead, {(102, 502), (202, 602), (103, 503), (203, 603)})
        self.assertIn(('restore', 2), world.events)
        self.assertLess(world.now, 12)
        self.assertEqual(len(world.inputs), 2)

    def test_future_writer_transfer_does_not_authorize_producer_restoration(self):
        world = ContinuityWorld('writer-restoration')
        with self.graph() as graph, world.endpoints(), self.assertRaisesRegex(RuntimeError, 'not all proven retired'):
            graph.execute(world, graph.plan())
        self.assertEqual(world.case_number, 1)
        self.assertEqual(world.dead, {(102, 502), (202, 602)})
        self.assertEqual(len(world.inputs), 1)

    def test_stale_epoch_never_rebinds_old_resource_custody_to_current_transport(self):
        world = ContinuityWorld('stale')
        with self.graph() as graph, world.endpoints(), self.assertRaises(StaleObservation):
            graph.execute(world, graph.plan())
        self.assertEqual(world.native_requests, [])
        self.assertEqual(len(world.inputs), 1)
        self.assertEqual(world.case_number, 2)

    def test_resource_lifetime_refuses_raw_intervening_case_direct_call_and_snapshot_repetition_before_setup(self):
        world = ContinuityWorld()
        with self.graph(raw_middle=True) as graph, world.endpoints():
            with self.assertRaisesRegex(ValueError, 'crosses a case'):
                graph.execute(world, graph.plan())
            with self.assertRaisesRegex(ValueError, 'snapshot ownership transaction'):
                graph.repetition_plan('consumer')
            with self.assertRaisesRegex(RuntimeError, 'inside its declared runner plan'):
                graph.cases[0].invoke(world)
        self.assertEqual(world.case_number, 0)
        self.assertEqual(world.commands, [])
        self.assertEqual(world.inputs, [])

    def test_outer_scope_entry_and_exit_failure_retire_retained_resources_without_replacing_primary_error(self):
        for position in ('entry', 'exit'):
            with self.subTest(position=position):
                world = ContinuityWorld()
                failure = RuntimeError('outer scope failed')
                @contextmanager
                def scope(case):
                    if case.case_id == 'middle' and position == 'entry':
                        raise failure
                    yield
                    if case.case_id == 'middle' and position == 'exit':
                        raise failure
                with self.graph() as graph, world.endpoints(), self.assertRaises(RuntimeError) as raised:
                    graph.execute(world, graph.plan(), case_scope=scope)
                self.assertIs(raised.exception, failure)
                expected = {(102, 502), (202, 602)}
                if position == 'exit':
                    expected |= {(103, 503), (203, 603)}
                self.assertEqual(world.dead, expected)
                self.assertLess(world.now, 2)
                self.assertEqual(world.case_number, 1 if position == 'entry' else 2)


    def test_observing_a_borrowed_window_does_not_make_it_exportable(self):
        world = ContinuityWorld()
        with self.graph() as graph, world.endpoints(), RunFixturePool(world, graph.plan()) as pool:
            case = graph.cases[0]
            pool.enter_case_scope(case)
            with self.assertRaisesRegex(StaleObservation, 'did not acquire'):
                with scenario_runtime.scenario_context(world, case.resources, fixture_pool=pool,
                        fixture_case=case) as context:
                    context.continuity.retain(_NATIVE.value, world.shape.window_ref(),
                                              deadline=world.deadline())
        self.assertEqual(world.inputs, [])
        self.assertEqual(world.native_requests, [])

    def test_an_earlier_consumer_cannot_finish_a_later_consumers_resource(self):
        source = _SOURCE.replace('def middle(context):\n    launch(context)\n',
            'def middle(context, reference):\n'
            '    context.continuity.finish(reference, deadline=context.deadline(1, dilate=False))\n')
        world = ContinuityWorld()
        with ordinary_source(source) as producer:
            functions = producer.__globals__
            graph = VmScenarioGraph('fixture', (
                VmCase('producer', producer, provides=(_NATIVE,), resources=ScenarioResources.SHORTCUTS),
                VmCase('middle', functions['middle'], depends_on=('producer',), requires=(_NATIVE,),
                       resources=ScenarioResources.SHORTCUTS),
                VmCase('consumer', functions['consumer'], depends_on=('middle',), requires=(_NATIVE,),
                       resources=ScenarioResources.SHORTCUTS),
            ))
            with world.endpoints(), self.assertRaisesRegex(RuntimeError, 'later declared consumer'):
                graph.execute(world, graph.plan())
        self.assertEqual(world.case_number, 2)
        self.assertEqual(world.dead, {(102, 502), (202, 602)})
        self.assertEqual(len(world.inputs), 1)

    def test_native_retirement_failure_still_attempts_restoration_and_future_resource_retirement(self):
        world = ContinuityWorld('native-error')
        with self.graph() as graph, world.endpoints(), self.assertRaisesRegex(RuntimeError, 'incomplete'):
            graph.execute(world, graph.plan())
        self.assertIn(('restore', 2), world.events)
        requested = {tuple(birth) for request in world.native_requests for birth in request['processes']}
        self.assertEqual(requested, {(102, 502), (202, 602), (103, 503), (203, 603)})
        self.assertEqual(world.dead, set())
        self.assertEqual(world.case_number, 2)
        self.assertEqual(len(world.inputs), 2)

    def test_outer_exit_failure_cannot_refresh_an_exhausted_cleanup_envelope(self):
        world = ContinuityWorld()
        failure = RuntimeError('outer scope failed after cleanup time elapsed')
        @contextmanager
        def scope(case):
            yield
            if case.case_id == 'middle':
                world.sleep(31)
                raise failure
        with self.graph() as graph, world.endpoints(), self.assertRaises(RuntimeError) as raised:
            graph.execute(world, graph.plan(), case_scope=scope)
        self.assertIs(raised.exception, failure)
        self.assertEqual(world.dead, {(103, 503), (203, 603)})
        self.assertTrue(any('retirement' in note for note in raised.exception.__notes__))
        self.assertEqual(len(world.native_requests), 1)


    def test_cleanup_only_custody_samples_the_last_canonical_peer_before_signalling(self):
        world = ContinuityWorld()
        @contextmanager
        def scope(case):
            if case.case_id == 'middle':
                peer = world.shape.window(19, 2, focused=False)
                peer['application_id'] = 'seedterm'
                peer['client_process'] = {'pid': 303, 'start_ticks': 703}
                world.shape.desktop['windows'].append(peer)
                world.shape.desktop['windows_total'] += 1
                raise RuntimeError('outer entry failed after a new client connected')
            yield
        with self.graph() as graph, world.endpoints(), self.assertRaisesRegex(RuntimeError, 'outer entry failed'):
            graph.execute(world, graph.plan(), case_scope=scope)
        self.assertEqual(world.dead, {(102, 502), (202, 602), (303, 703)})
        self.assertEqual(len(world.inputs), 1)
        self.assertEqual(len(world.native_requests), 1)


    def test_closed_resource_codec_validates_kind_but_never_fakes_snapshot_restoration(self):
        resource = OwnedFixtureRef(ContinuityKind.NATIVE, 'a' * 32)
        spec = VM_FIXTURE_SPECS[_NATIVE]
        validate(spec.codec, resource)
        with self.assertRaises(TypeError):
            validate(spec.codec, OwnedFixtureRef(ContinuityKind.TERMINAL, 'b' * 32))
        with self.assertRaisesRegex(TypeError, 'snapshot ownership transaction'):
            FrozenFixtures.capture({_NATIVE: resource}, VM_FIXTURE_SPECS)


    def test_final_use_waits_for_process_exit_after_the_actual_window_close(self):
        world = ContinuityWorld('natural-finish')
        source = _SOURCE.replace('NewApplication, WindowState', 'NewApplication, WindowState, WindowGone')
        source = source.replace(
            '    context.observations.wait(WindowState(window, mapped=True),\n'
            '                              deadline=context.deadline(1, dilate=False))\n',
            "    context.ui.perform(KeyChord(window, ('alt', 'f4')), WindowGone(window),\n"
            '                       deadline=context.deadline(1, dilate=False))\n'
            '    context.continuity.finish(reference, deadline=context.deadline(1, dilate=False))\n')
        with self.graph(source) as graph, world.endpoints():
            graph.execute(world, graph.plan())
        self.assertEqual(len(world.inputs), 3)
        self.assertEqual(world.inputs[-1][:2], ('key', 'alt-f4'))
        reads = [request for request in world.native_requests if not request['terminate']]
        self.assertGreaterEqual(len(reads), 2)
        self.assertGreaterEqual(world.now, world.natural_at)
        self.assertTrue(all({tuple(birth) for birth in request['processes']} == {(102, 502), (202, 602)}
                            for request in reads))
