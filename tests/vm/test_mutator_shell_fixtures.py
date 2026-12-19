from pathlib import Path
from contextlib import redirect_stdout
import io
import json
import re
import tempfile
import unittest
from unittest import mock

from vm_acceptance import mutator_process, mutator_shell_fixture_backend, shell_window
from vm_acceptance.application_operations import ApplicationInstance, ProcessIdentity
from vm_acceptance.causal_wait import ConditionExpired
from vm_acceptance.configuration import Clock
from vm_acceptance.fixture_values import FrozenFixtures, validate
from vm_acceptance.mutator_conversations_fixture_backend import GuestMutatorConversationsFixtures
from vm_acceptance.mutator_shell_experiments import KILL_MUTATOR_GUARDIAN
from vm_acceptance.mutator_shell_fixture_backend import (
    CRASH_ORIGIN_SUFFIX, CRASH_STORE, RETAINED_BIRTHS,
    GuestMutatorShellFixtures, capsule_matches_launch, mutator_shell_fixtures,
    new_crash_incidents,
)
from vm_acceptance.mutator_process import mutator_chat_host_pid
from vm_acceptance.operation import Deadline, ObservationAuthority, operation_scope
from vm_acceptance.registry import VM_SCENARIO_GRAPHS
from vm_acceptance.scenario_graph import VmFixture, VM_FIXTURE_SPECS
from vm_acceptance.semantic_operations import AmbiguousControl, ChangedProvider
import atomic_file


class MutatorShellFixtureTests(unittest.TestCase):
    def test_manager_status_accepts_the_bundled_protocol_and_refuses_older_versions(self):
        source = (Path(__file__).resolve().parents[2]
                  / 'crates/seeddesk-workflow/src/merge_manager_protocol.rs').read_text()
        declaration = re.search(r'pub const MERGE_MANAGER_PROTOCOL_VERSION: u32 = (\d+);', source)
        self.assertIsNotNone(declaration, 'the bundled manager must declare its status protocol')
        current = int(declaration.group(1))
        for version in (current, current - 1):
            with self.subTest(version=version):
                guest = mock.Mock()
                status = json.dumps({
                    'response': 'snapshot',
                    'snapshot': {'protocol_version': version,
                                 'repository_root': '/home/seedtest/SeedDesk'},
                })
                guest.ssh.side_effect = [mock.Mock(returncode=0, stdout=status),
                                         mock.Mock(returncode=0)]
                backend = GuestMutatorShellFixtures(guest, None, None, None, None)
                if version == current:
                    backend.assert_merge_manager_online(deadline=Deadline.after(30))
                    self.assertEqual(guest.ssh.call_count, 2)
                else:
                    with self.assertRaisesRegex(RuntimeError, 'merge-manager service online'):
                        backend.assert_merge_manager_online(deadline=Deadline.after(30))
                    self.assertEqual(guest.ssh.call_count, 1)

    def test_discovered_guardian_text_crosses_the_actual_registry_and_snapshot_boundary(self):
        case = next(case for case in VM_SCENARIO_GRAPHS['full'].cases
                    if case.case_id == 'mutator-shell')
        with tempfile.TemporaryDirectory() as work:
            empty = Path(work) / 'empty.ppm'
            initial = Path(work) / 'initial.ppm'
            atomic_file.write_bytes(empty, b'P6\n1 1\n255\n\x00\x00\x00')
            atomic_file.write_bytes(initial, b'P6\n1 1\n255\n\xff\xff\xff')
            produced = mutator_shell_fixtures('incident', empty, '1234', initial, 'journal', 5678)
            self.assertEqual(len(produced), len(case.provides))
            values = dict(zip(case.provides, produced, strict=True))
            values.update({VmFixture.FULL_FRAME: empty,
                           VmFixture.FULL_NORMAL_APPLICATIONS: '',
                           VmFixture.FULL_TYPED: initial})
            for fixture, value in values.items():
                validate(VM_FIXTURE_SPECS[fixture].codec, value)
            restored = FrozenFixtures.capture(values, VM_FIXTURE_SPECS).realize(Path(work) / 'trial')
            self.assertIs(type(restored[VmFixture.FULL_MUTATOR_GUARDIAN_PID]), int)
            self.assertEqual(restored[VmFixture.FULL_MUTATOR_GUARDIAN_PID], 1234)
            self.assertEqual(restored[VmFixture.FULL_MUTATOR_PID], 5678)
            self.assertEqual(restored[VmFixture.FULL_MUTATOR_EMPTY].read_bytes(), empty.read_bytes())
            self.assertEqual(restored[VmFixture.FULL_MUTATOR_INITIAL].read_bytes(), initial.read_bytes())

            consumers = [case for graph in VM_SCENARIO_GRAPHS.values() for case in graph.cases
                         if VmFixture.FULL_MUTATOR_GUARDIAN_PID in case.requires]
            self.assertEqual([case.case_id for case in consumers], ['mutator-conversations'])
            # The numeric snapshot value is only an inherited lookup key. The
            # conversation source pins its canonical birth before the first
            # send, and never selects the latest host from old journal rows.
            guardian = restored[VmFixture.FULL_MUTATOR_GUARDIAN_PID]
            source = 'vm_acceptance.mutator_conversations_fixture_backend'
            for current_pid in (guardian, guardian + 1):
                with self.subTest(current_pid=current_pid), \
                        mock.patch(source + '.ApplicationObserver') as observe, \
                        mock.patch(source + '._unit_invocation', return_value='a' * 32), \
                        mock.patch.object(mutator_process, 'capture_mutator_guardians',
                                          return_value={ProcessIdentity(current_pid, 99): mock.Mock()}), \
                        mock.patch.object(ProcessIdentity, 'require_current'), \
                        mock.patch.object(GuestMutatorConversationsFixtures, '_capture_completed_chat',
                                          return_value=6002) as capture:
                    observe.return_value.read.return_value = {
                        'launches': [{'application_id': 'mutator'}],
                    }
                    observe.return_value.process.return_value = ProcessIdentity(current_pid, 99)
                    backend = GuestMutatorConversationsFixtures(mock.Mock(), None, None)
                    backend.begin('journal', deadline=Deadline.after(30))
                    if current_pid == guardian:
                        backend.retain_live_session(guardian, deadline=Deadline.after(30))
                        self.assertEqual(backend.correlate_codex_host(guardian, deadline=Deadline.after(30)), 6002)
                        capture.assert_called_once_with('codex', 1, deadline=mock.ANY)
                    else:
                        with self.assertRaisesRegex(RuntimeError, 'exact current canonical guardian'):
                            backend.retain_live_session(guardian, deadline=Deadline.after(30))
                        capture.assert_not_called()

    def test_missing_nonpositive_and_nondecimal_guardian_identities_are_refused(self):
        for guardian in ('', '0', '-1', '1.5', ' 12', '12\n', '\u0661', None, True, 1234):
            with self.subTest(guardian=guardian), self.assertRaisesRegex(RuntimeError, 'positive process identity'):
                mutator_shell_fixtures('incident', Path('empty'), guardian, Path('initial'), 'journal', 5678)

    def test_journal_pid_rendering_accepts_only_typed_or_canonical_positive_identities(self):
        identity = 'b' * 32
        journal = f'mutator_chat_host_started chat={identity} guardian_pid=1 host_pid=2\n'
        for guardian in (1, '1'):
            self.assertEqual(mutator_chat_host_pid(journal, identity, guardian), '2')
        for guardian in (True, False, 0, -1, 1.0, '', '0', '01', '-1', '1.0', ' 1', '1\n', '\u0661', object()):
            with self.subTest(guardian=guardian), self.assertRaisesRegex(RuntimeError, 'positive process identity'):
                mutator_chat_host_pid(journal, identity, guardian)


class MutatorShellCorrelationTests(unittest.TestCase):
    def setUp(self):
        self.now = 0.0
        self.clock = Clock(lambda: self.now, self.sleep)
        self.guest = mock.Mock(observation_authority=ObservationAuthority())
        self.bridge = mock.Mock()
        self.backend = GuestMutatorShellFixtures(self.guest, self.bridge, None, None, None)
        self.instance = ApplicationInstance(
            'mutator', 'session-one', 7, ProcessIdentity(1, 11), 9,
            self.guest.observation_authority.capture(), focused=True,
            client_process=ProcessIdentity(2, 22))
        self.backend._disposable_guardians[(self.instance.session, self.instance.launch_serial,
                                           self.instance.window)] = ProcessIdentity(4, 44)

    def sleep(self, seconds):
        self.now += seconds

    def deadline(self):
        return Deadline.after(1, dilate=False, clock=self.clock)

    def summary(self, incident):
        return {'incident_id': incident, 'application_id': 'mutator',
                'run_id': self.instance.session, 'pid': 1, 'start_ticks': 11}

    @staticmethod
    def event(kind, incident, **fields):
        return json.dumps({'fields': {'event': kind, 'incident': incident, **fields}},
                          separators=(',', ':')) + '\n'

    @staticmethod
    def menu(label='Working chats', *, complete=True):
        return {'session_id': 'session-one', 'sources': [{
            'application_id': 'seeddesk-desktop', 'window': None, 'build_id': 'desktop-build',
            'status': 'complete' if complete else 'truncated', 'nodes_complete': complete,
            'nodes': [{'role': 'menu', 'label': 'Window menu', 'parent': None},
                      {'role': 'menu_item', 'label': label, 'parent': 0,
                       'interaction': {'enabled': True, 'supports_press': True}}]}]}

    def test_second_window_census_uses_its_retained_guardian_not_the_canonical_wrapper(self):
        class ReachedMenu(Exception):
            pass

        current = ('{"event":"application_mapped","application_id":"mutator"}\n'
                   'mutator_window_configure activated=true\n'
                   'mutator_window_configure activated=false\n')
        for census, accepted in (({'10', '4'}, True), ({'10', '1'}, False), ({'10', '5'}, False)):
            with self.subTest(census=census):
                guest = mock.Mock(work=Path('/unused'), input_state_follower=None, held_keys=set())
                guest.qmp.return_value = {'return': {}}
                backend = mock.Mock()
                owned = backend.reserve_disposable.return_value
                owned.await_instance.return_value = self.instance
                backend.await_keyboard_on_arrival.side_effect = lambda instance, *, deadline: instance
                backend.require_disposable.return_value = ProcessIdentity(4, 44)
                def completed(_guest, previous, predicate, seconds):
                    self.assertEqual(previous, '')
                    self.assertFalse(predicate(previous))
                    self.assertTrue(predicate(current))
                    return current, True
                with mock.patch.object(shell_window, 'mutator_guardian_pids', side_effect=[{'10'}, census]), \
                        mock.patch.object(shell_window, 'ppm_image', return_value=(1280, 800, b'')), \
                        mock.patch.object(shell_window, 'guest_pointer_space', return_value=([], (0, 0, 1, 1))), \
                        mock.patch.object(shell_window, 'window_menu_panel', return_value=None), \
                        mock.patch.object(shell_window, 'wait_for_journal', side_effect=completed), \
                        mock.patch.object(shell_window, 'focused_bar_button', side_effect=ReachedMenu) as menu, \
                        mock.patch.object(shell_window, 'press_key') as pressed:
                    if accepted:
                        with self.assertRaises(ReachedMenu):
                            shell_window.verify_bar_tab_menu(guest, '', backend=backend, deadline=self.deadline())
                        menu.assert_called_once()
                    else:
                        with self.assertRaisesRegex(RuntimeError, 'second Mutator window never opened'):
                            shell_window.verify_bar_tab_menu(guest, '', backend=backend, deadline=self.deadline())
                        menu.assert_not_called()
                pressed.assert_called_once_with(guest, 'meta_l-a')
                owned.dispatching.assert_called_once_with()
                owned.await_instance.assert_called_once_with(deadline=mock.ANY)
                backend.await_keyboard_on_arrival.assert_called_once_with(self.instance, deadline=mock.ANY)
                self.assertTrue(all(call.args == (self.instance,) for call in backend.require_disposable.call_args_list))

    def test_incident_selection_ignores_history_even_when_the_journal_is_trimmed(self):
        old, new = 'a' * 32, 'b' * 32
        baseline = self.event('application_crash_capsule_started', old, application_id='mutator')
        repeated_old = json.dumps({'event': 'application_crash_capsule_started',
                                   'application_id': 'mutator', 'incident': old},
                                  separators=(',', ':')) + '\n'
        fresh = self.event('application_crash_capsule_started', new, application_id='mutator')
        unrelated = self.event('application_crash_capsule_started', 'c' * 32,
                               application_id='seedterm')
        malformed = self.event('application_crash_capsule_started', 'not-an-incident',
                               application_id='mutator')
        for observed in (baseline + fresh, repeated_old + unrelated + fresh + fresh + malformed,
                         fresh):
            with self.subTest(observed=observed):
                self.assertEqual(new_crash_incidents(baseline, observed), [new])
        self.assertEqual(new_crash_incidents(baseline, repeated_old), [])

    def test_capsule_requires_the_retained_session_and_strict_process_birth(self):
        incident = 'a' * 32
        summary = self.summary(incident)
        self.assertTrue(capsule_matches_launch(summary, incident, self.instance))
        for key, value in (('incident_id', 'b' * 32), ('application_id', 'seedterm'),
                           ('run_id', 'session-two'), ('pid', 3), ('pid', True),
                           ('pid', '1'), ('start_ticks', 12), ('start_ticks', '11'),
                           ('start_ticks', None)):
            with self.subTest(key=key, value=value):
                self.assertFalse(capsule_matches_launch({**summary, key: value},
                                                       incident, self.instance))

    def test_completed_capsule_and_final_transcript_are_independent_publication_fences(self):
        old, incident, identity = 'a' * 32, 'b' * 32, 'c' * 32
        self.backend._crash_target = self.instance
        self.backend._crash_baseline = self.event(
            'application_crash_capsule_started', old, application_id='mutator')
        start = self.event('application_crash_capsule_started', incident, application_id='mutator')
        completed = self.event('application_crash_capsule_completed', incident)
        origin = identity + CRASH_ORIGIN_SUFFIX
        for recorder_done, published, right_birth, expected in (
                (False, True, True, False), (True, False, True, False),
                (True, True, False, False), (True, True, True, True)):
            with self.subTest(recorder_done=recorder_done, published=published,
                              right_birth=right_birth):
                def ssh(command, **_kwargs):
                    if command == f'cat /home/seedtest/.local/share/seeddesk/runtime/data/application-crashes/{incident}/summary.json':
                        self.assertTrue(recorder_done, 'a start event cannot publish a capsule')
                        summary = self.summary(incident)
                        if not right_birth:
                            summary['start_ticks'] += 1
                        return mock.Mock(stdout=json.dumps(summary))
                    if command.startswith(f'find {CRASH_STORE} '):
                        return mock.Mock(stdout=origin + '\n')
                    if command == f'/bin/cat {CRASH_STORE}/{origin}':
                        return mock.Mock(stdout=incident)
                    if command == f'/usr/bin/test -f {CRASH_STORE}/{identity}.jsonl':
                        return mock.Mock(returncode=0 if published else 1)
                    self.fail('unexpected evidence request: ' + command)

                self.guest.ssh.side_effect = ssh
                with mock.patch.object(mutator_shell_fixture_backend, 'journal_snapshot',
                                       return_value=start + (completed if recorder_done else '')):
                    state = self.backend._crash_state()
                self.assertEqual(self.backend._crash_settled(state), expected)
                self.assertEqual(state['incidents'], [incident] if recorder_done and right_birth else [])

    def test_menu_waits_for_the_complete_committed_label_without_resending_input(self):
        observations = [self.menu('Archived chats'), self.menu(complete=False), self.menu()]
        deadline = self.deadline()
        with operation_scope(deadline), mock.patch.object(
                shell_window, 'semantic_ui_inventory', side_effect=observations) as collect:
            row = shell_window.await_committed_menu_row(
                self.guest, 'Working chats', session=self.instance.session, deadline=deadline)
        self.assertEqual(row['label'], 'Working chats')
        self.assertEqual(collect.call_count, 3)
        self.assertGreater(self.now, 0)
        self.guest.hmp.assert_not_called()
        self.guest.qmp.assert_not_called()

    def test_an_uncommitted_or_unknown_menu_never_passes(self):
        for inventory in (self.menu('Archived chats'), self.menu(complete=False)):
            with self.subTest(inventory=inventory):
                deadline = self.deadline()
                with self.assertRaises(ConditionExpired), operation_scope(deadline), \
                        mock.patch.object(shell_window, 'semantic_ui_inventory', return_value=inventory):
                    shell_window.await_committed_menu_row(
                        self.guest, 'Working chats', session=self.instance.session,
                        deadline=deadline)
        self.guest.hmp.assert_not_called()

    def test_a_menu_cannot_belong_to_another_session_provider_or_ancestor(self):
        stale = self.menu(complete=False)
        stale['session_id'] = 'session-two'
        with self.assertRaises(ChangedProvider):
            shell_window.committed_menu_row(stale, 'Working chats', session=self.instance.session)
        for field, value in (('application_id', 'mutator'), ('window', 9), ('nodes_complete', False)):
            inventory = self.menu()
            inventory['sources'][0][field] = value
            with self.subTest(field=field):
                self.assertIsNone(shell_window.committed_menu_row(
                    inventory, 'Working chats', session=self.instance.session))
        inventory = self.menu()
        inventory['sources'][0]['nodes'][0]['label'] = 'Another menu'
        self.assertIsNone(shell_window.committed_menu_row(
            inventory, 'Working chats', session=self.instance.session))
        inventory = self.menu()
        inventory['sources'][0]['nodes'].append(inventory['sources'][0]['nodes'][1].copy())
        with self.assertRaises(AmbiguousControl):
            shell_window.committed_menu_row(inventory, 'Working chats', session=self.instance.session)

    def test_menu_observation_failure_is_not_retried(self):
        deadline = self.deadline()
        with operation_scope(deadline), mock.patch.object(
                shell_window, 'semantic_ui_inventory', side_effect=OSError('broken collector')) as collect, \
                self.assertRaisesRegex(OSError, 'broken collector'):
            shell_window.await_committed_menu_row(
                self.guest, 'Working chats', session=self.instance.session, deadline=deadline)
        self.assertEqual(collect.call_count, 1)

    def test_disposable_retirement_waits_for_wrapper_guardian_and_frontend_after_exit(self):
        self.guest.ssh.side_effect = [mock.Mock(stdout=json.dumps(rows)) for rows in (
            [[1, 11], [4, 44], [2, 22]], [[4, 44], [2, 22]], [[4, 44]], [])]
        deadline = self.deadline()
        with operation_scope(deadline):
            self.backend.await_disposable_retired(self.instance, deadline=deadline)
        self.bridge.await_native_exit.assert_called_once_with(self.instance, deadline)
        self.assertEqual(self.guest.ssh.call_count, 4)
        self.assertIn('[4, 44]', self.guest.ssh.call_args.args[0])
        self.assertGreater(self.now, 0)

    def test_disposable_retirement_refuses_unknown_or_foreign_birth_results(self):
        for rows in (None, True, [[True, 11]], [[1, 12]], [[3, 33]], [[1, 11], [1, 11]], ['bad']):
            with self.subTest(rows=rows):
                self.guest.ssh.return_value = mock.Mock(stdout=json.dumps(rows))
                deadline = self.deadline()
                with operation_scope(deadline), self.assertRaisesRegex(RuntimeError, 'invalid retained birth'):
                    self.backend.await_disposable_retired(self.instance, deadline=deadline)

    def test_an_exit_receipt_cannot_hide_an_unreaped_birth(self):
        self.guest.ssh.return_value = mock.Mock(stdout='[[2, 22]]')
        deadline = self.deadline()
        with self.assertRaises(ConditionExpired), operation_scope(deadline):
            self.backend.await_disposable_retired(self.instance, deadline=deadline)
        self.bridge.await_native_exit.assert_called_once_with(self.instance, deadline)

    @staticmethod
    def proc_stat(state, ticks):
        return '1 (name with ) punctuation) ' + ' '.join([state] + ['0'] * 18 + [str(ticks)])

    def test_retirement_reader_keeps_zombies_and_refuses_unknown_proc_errors(self):
        for value, expected in ((self.proc_stat('Z', 11), [[1, 11]]),
                                (self.proc_stat('S', 12), []),
                                (FileNotFoundError(), []), (ProcessLookupError(), [])):
            with self.subTest(value=value), mock.patch('sys.argv', ['reader', '[[1, 11]]']), \
                    mock.patch.object(Path, 'read_text', side_effect=[value]), \
                    redirect_stdout(io.StringIO()) as output:
                exec(RETAINED_BIRTHS, {})
                self.assertEqual(json.loads(output.getvalue()), expected)
        with mock.patch('sys.argv', ['reader', '[[1, 11]]']), \
                mock.patch.object(Path, 'read_text', side_effect=PermissionError('denied')), \
                self.assertRaises(PermissionError):
            exec(RETAINED_BIRTHS, {})

    def test_guardian_kill_is_once_by_pidfd_and_never_signals_a_reused_or_dead_birth(self):
        for state, ticks, accepted in (('S', 11, True), ('S', 12, False), ('Z', 11, False)):
            with self.subTest(state=state, ticks=ticks), \
                    mock.patch('sys.argv', ['kill', '1', '11']), \
                    mock.patch.object(Path, 'read_text', return_value=self.proc_stat(state, ticks)), \
                    mock.patch('os.pidfd_open', return_value=99) as opened, \
                    mock.patch('signal.pidfd_send_signal') as signalled, \
                    mock.patch('os.close') as closed:
                if accepted:
                    exec(KILL_MUTATOR_GUARDIAN, {})
                    signalled.assert_called_once_with(99, 9)
                else:
                    with self.assertRaisesRegex(RuntimeError, 'no longer live'):
                        exec(KILL_MUTATOR_GUARDIAN, {})
                    signalled.assert_not_called()
                opened.assert_called_once_with(1)
                closed.assert_called_once_with(99)
