"""Snapshot identity, host fixture isolation, and observation publication."""
from __future__ import annotations

import json
from pathlib import Path
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

from test_vm_repetition import FakeGuest
from vm_acceptance import repetition
from vm_acceptance.fixture_values import FrozenFixtures, FixtureCodec, FixtureSpec, validate
from vm_acceptance.observation_epoch import EvidenceSlot, ObservationEpoch
from vm_acceptance.operation import ObservationAuthority, StaleObservation
from vm_acceptance.scenario_graph import VmFixture, VM_FIXTURE_SPECS, VM_FIXTURE_VALIDITY, VmFixtureValidity
import atomic_file


class SnapshotFenceTests(unittest.TestCase):
    def setUp(self):
        self.guest = FakeGuest()
        self.addCleanup(self.guest.close)
        self.now = 0.0
        self.clock = SimpleNamespace(monotonic=lambda: self.now, sleep=self.advance)
        timing = patch.object(repetition, 'time', self.clock)
        timing.start()
        self.addCleanup(timing.stop)

    def advance(self, seconds):
        self.now += seconds

    def test_restored_memory_nonce_is_challenged_before_ready_publication(self):
        snapshot = repetition.GuestSnapshot(self.guest)
        snapshot.capture()
        saved = self.guest.saved_marker.copy()
        live = self.guest.marker.copy()
        self.assertEqual(saved['challenge'], snapshot.nonce)
        self.assertNotEqual(saved, live)
        old = self.guest.observations
        snapshot.restore()
        self.assertNotEqual(self.guest.marker, saved)
        self.assertNotEqual(self.guest.marker, live)
        with self.assertRaises(StaleObservation):
            old.lookup(EvidenceSlot.OUTPUT_SPACE, 1)
        self.guest.observations.remember(EvidenceSlot.OUTPUT_SPACE, 1, (1280, 800))

    def test_noop_load_cannot_pass_matching_pid_and_uptime(self):
        snapshot = repetition.GuestSnapshot(self.guest)
        snapshot.capture()
        original = self.guest.qmp
        def no_load(execute, arguments=None):
            if (arguments or {}).get('command-line', '').startswith('loadvm'):
                return {'return': ''}
            return original(execute, arguments)
        self.guest.qmp = no_load
        with self.assertRaisesRegex(repetition.RestoreFailure, 'memory challenge'):
            snapshot.restore()
        with self.assertRaises(StaleObservation):
            self.guest.observations.lookup(EvidenceSlot.OUTPUT_SPACE, 1)

    def test_post_save_process_transition_refuses_capture_without_a_trial(self):
        def transition(command):
            if command.startswith('savevm'):
                self.guest.main_pid = '900'
            return ''
        self.guest._monitor = transition
        snapshot = repetition.GuestSnapshot(self.guest)
        with self.assertRaisesRegex(repetition.RestoreFailure, 'capture bracket'):
            snapshot.capture()
        self.assertFalse(snapshot._captured)
        self.assertIsNotNone(self.guest.process.poll())

    def test_profile_is_installed_while_paused_before_any_resume(self):
        snapshot = repetition.GuestSnapshot(self.guest)
        snapshot.capture()
        events = []
        original = self.guest.resume_snapshot
        def resume(token):
            events.append('resume')
            original(token)
        self.guest.resume_snapshot = resume
        def apply(*args):
            self.assertEqual(self.guest.runstate, 'paused')
            events.append('profile')
            return frozenset({1})
        with patch.object(repetition, 'apply_machine_profile', apply):
            snapshot.restore(profile=repetition.MACHINE_PROFILES['narrow'], seed='00')
        self.assertEqual(events, ['profile', 'resume'])
        self.assertEqual(snapshot.applied_cpus, frozenset({1}))

    def test_attachment_elapsed_is_in_the_directional_clock_envelope(self):
        snapshot = repetition.GuestSnapshot(self.guest)
        snapshot.capture()
        original = self.guest.attach_host_transports
        def attach(**kwargs):
            self.advance(40)
            self.guest.uptime += 40
            original(**kwargs)
        self.guest.attach_host_transports = attach
        snapshot.restore()
        self.assertLess(snapshot.restore_bounds['started'], snapshot.restore_bounds['validated'] - 39)

    def test_clock_lower_bound_cannot_be_bought_with_attachment_delay(self):
        snapshot = repetition.GuestSnapshot(self.guest)
        snapshot.capture()
        self.advance(1000)
        self.guest.uptime = 80
        with self.assertRaisesRegex(repetition.RestoreFailure, 'precedes'):
            snapshot.restore()

    def test_reused_pid_with_other_start_ticks_is_not_the_saved_process(self):
        snapshot = repetition.GuestSnapshot(self.guest)
        snapshot.capture()
        self.guest.start_ticks = '100'
        with self.assertRaisesRegex(repetition.RestoreFailure, 'incarnation'):
            snapshot.restore()


class SnapshotPauseTests(unittest.TestCase):
    def setUp(self):
        self.guest = FakeGuest()
        self.addCleanup(self.guest.close)

    def test_fresh_load_preserves_prelaunch_until_the_owned_resume(self):
        guest = self.guest
        guest.runstate = 'prelaunch'
        with self.assertRaises(RuntimeError):
            guest.pause_for_snapshot()
        token = guest.pause_for_snapshot(allow_prelaunch=True)
        self.assertEqual(token.state, 'prelaunch')
        guest.saved_marker = {'challenge': 'saved-memory'}
        guest.marker = {'challenge': 'live-memory'}
        repetition._monitor(guest, 'loadvm saved', seconds=10)
        guest.require_snapshot_paused(token)
        self.assertEqual(guest.runstate, 'prelaunch')
        self.assertEqual(guest.marker, guest.saved_marker)
        self.assertNotIn('cont', guest.qmp_calls)
        guest.resume_snapshot(token)
        self.assertEqual(guest.runstate, 'running')
        self.assertEqual(guest.qmp_calls.count('cont'), 1)

    def test_changed_stopped_state_and_running_machine_revoke_the_fence(self):
        guest = self.guest
        for status in ('prelaunch', 'running', 'shutdown', 'internal-error'):
            with self.subTest(status=status):
                guest.runstate = 'running'
                token = guest.pause_for_snapshot()
                guest.runstate = status
                with self.assertRaises(RuntimeError) as refused:
                    guest.require_snapshot_paused(token)
                self.assertIn(status, str(refused.exception))
                guest.runstate = 'paused'
                before = len(guest.qmp_calls)
                with self.assertRaises(RuntimeError):
                    guest.resume_snapshot(token)
                self.assertEqual(len(guest.qmp_calls), before)
        self.assertNotIn('cont', guest.qmp_calls)

    def test_malformed_or_contradictory_status_never_authorizes_resume(self):
        guest = self.guest
        original = guest.qmp
        for answer in ({'return': {'status': 'paused', 'running': True}},
                       {'return': {'status': 'paused'}}, {'return': None},
                       {'error': {'class': 'GenericError', 'desc': 'probe failed'}}):
            with self.subTest(answer=answer):
                guest.qmp = original
                token = guest.pause_for_snapshot()
                guest.qmp = lambda execute: answer if execute == 'query-status' else original(execute)
                with self.assertRaises(RuntimeError):
                    guest.resume_snapshot(token)
        guest.qmp = original
        self.assertNotIn('cont', guest.qmp_calls)

    def test_new_pause_and_an_equal_token_copy_cannot_reuse_old_authority(self):
        from dataclasses import replace
        guest = self.guest
        old = guest.pause_for_snapshot()
        current = guest.pause_for_snapshot()
        for stale in (old, replace(current)):
            before = len(guest.qmp_calls)
            with self.assertRaises(RuntimeError):
                guest.resume_snapshot(stale)
            self.assertEqual(len(guest.qmp_calls), before)
        guest.resume_snapshot(current)
        self.assertEqual(guest.qmp_calls.count('cont'), 1)

    def test_foreign_guest_and_replaced_process_cannot_receive_the_resume(self):
        guest = self.guest
        other = FakeGuest()
        self.addCleanup(other.close)
        token = guest.pause_for_snapshot()
        other.pause_for_snapshot()
        before = len(other.qmp_calls)
        with self.assertRaises(RuntimeError):
            other.resume_snapshot(token)
        self.assertEqual(len(other.qmp_calls), before)
        process = guest.process
        # Numeric PID equality does not identify the process object we own.
        guest.process = SimpleNamespace(pid=process.pid, poll=lambda: None)
        before = len(guest.qmp_calls)
        try:
            with self.assertRaises(RuntimeError):
                guest.resume_snapshot(token)
            self.assertEqual(len(guest.qmp_calls), before)
        finally:
            guest.process = process

    def test_changed_incarnation_or_retired_process_refuses_before_monitor_io(self):
        guest = self.guest
        token = guest.pause_for_snapshot()
        guest._qemu_incarnation += 1
        before = len(guest.qmp_calls)
        with self.assertRaises(RuntimeError):
            guest.resume_snapshot(token)
        self.assertEqual(len(guest.qmp_calls), before)
        token = guest.pause_for_snapshot()
        guest.process.exited = 0
        before = len(guest.qmp_calls)
        with self.assertRaises(RuntimeError):
            guest.resume_snapshot(token)
        self.assertEqual(len(guest.qmp_calls), before)

    def test_uncertain_cont_consumes_authority_before_issuing_the_action(self):
        guest = self.guest
        token = guest.pause_for_snapshot()
        original = guest.qmp
        submitted = []
        def uncertain(execute):
            if execute == 'cont':
                self.assertIsNone(guest._snapshot_pause)
                submitted.append(execute)
                raise TimeoutError('reply lost after submission')
            return original(execute)
        guest.qmp = uncertain
        with self.assertRaisesRegex(TimeoutError, 'reply lost'):
            guest.resume_snapshot(token)
        with self.assertRaises(RuntimeError):
            guest.resume_snapshot(token)
        self.assertEqual(submitted, ['cont'])


class FrozenFixtureTests(unittest.TestCase):
    def test_trial_mutation_cannot_change_the_next_outputs_or_frame(self):
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            frame = root / 'original.ppm'
            atomic_file.write_bytes(frame, b'P6\n1 1\n255\nabc')
            outputs = {0: {'guest_rectangle': (0, 0, 1280, 800), 'snapshot': (0, 0, 1280, 800)}}
            frozen = FrozenFixtures.capture({VmFixture.FULL_OUTPUTS: outputs, VmFixture.FULL_FRAME: frame}, VM_FIXTURE_SPECS)
            first = frozen.realize(root / 'one')
            first[VmFixture.FULL_OUTPUTS][0]['guest_rectangle'] = (0, 0, 1, 1)
            atomic_file.write_bytes(first[VmFixture.FULL_FRAME], b'changed')
            atomic_file.write_bytes(frame, b'also changed')
            second = frozen.realize(root / 'two')
            self.assertEqual(second[VmFixture.FULL_OUTPUTS], outputs)
            self.assertEqual(second[VmFixture.FULL_FRAME].read_bytes(), b'P6\n1 1\n255\nabc')
            self.assertNotEqual(first[VmFixture.FULL_FRAME], second[VmFixture.FULL_FRAME])

    def test_resource_values_and_host_deadlines_are_not_snapshotable(self):
        import threading
        for value in (threading.Lock(), object(), SimpleNamespace(pids=()), ObservationAuthority().capture()):
            with self.subTest(value=type(value).__name__), self.assertRaises(TypeError):
                FrozenFixtures.capture({VmFixture.DESKTOP_JOURNAL: value}, VM_FIXTURE_SPECS)
        from enum import Enum
        class SyntheticFixture(str, Enum):
            DEADLINE = "synthetic_host_deadline"
        spec = FixtureSpec(FixtureCodec.HOST_DEADLINE)
        self.assertTrue(spec.host_time_bound)
        with self.assertRaisesRegex(TypeError, 'host-time-bound'):
            FrozenFixtures.capture({SyntheticFixture.DEADLINE: 123.0}, {SyntheticFixture.DEADLINE: spec})
        self.assertEqual(set(VM_FIXTURE_SPECS), set(VmFixture))



class ObservationEpochTests(unittest.TestCase):
    def test_cache_is_copied_and_old_epoch_cannot_authorize_an_equal_counter(self):
        authority = ObservationAuthority()
        epoch = ObservationEpoch(authority)
        with self.assertRaises(StaleObservation):
            epoch.lookup(EvidenceSlot.OUTPUT_SPACE, 1)
        epoch.publish()
        source = {0: {'rectangle': (0, 0, 1280, 800)}}
        epoch.remember(EvidenceSlot.OUTPUT_SPACE, 1, source)
        observed = epoch.lookup(EvidenceSlot.OUTPUT_SPACE, 1)
        observed[0]['rectangle'] = (0, 0, 1, 1)
        self.assertEqual(epoch.lookup(EvidenceSlot.OUTPUT_SPACE, 1), source)
        authority.invalidate()
        epoch.retire()
        with self.assertRaises(StaleObservation):
            epoch.lookup(EvidenceSlot.OUTPUT_SPACE, 1)
        fresh = ObservationEpoch(authority)
        fresh.publish()
        self.assertIsNone(fresh.lookup(EvidenceSlot.OUTPUT_SPACE, 1))

    def test_equal_event_count_from_another_history_invalidates_cache(self):
        epoch = ObservationEpoch(ObservationAuthority())
        epoch.publish()
        one = epoch.history_generation('session-one\nlayout\n')
        epoch.remember(EvidenceSlot.OUTPUT_SPACE, one, (1280, 800))
        self.assertEqual(epoch.history_generation('session-one\nlayout\ninput\n'), one)
        two = epoch.history_generation('session-two\nlayout\n')
        self.assertNotEqual(two, one)
        self.assertIsNone(epoch.lookup(EvidenceSlot.OUTPUT_SPACE, two))


class GuestProbeTests(unittest.TestCase):
    def execute_guest_source(self, command, *, memory=True, transition=False):
        import contextlib
        import io
        import shlex
        import subprocess
        import sys
        from vm_acceptance import snapshot_state
        arguments = shlex.split(command)
        self.assertEqual(arguments[:3], ['sudo', 'python3', '-c'])
        self.assertEqual(arguments[3], snapshot_state.PROBE_SOURCE)
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            (root / 'proc/sys/kernel/random').mkdir(parents=True)
            atomic_file.write_text(root / 'proc/sys/kernel/random/boot_id', 'boot-identity')
            for pid in (700, 900):
                (root / f'proc/{pid}').mkdir()
                atomic_file.write_text(root / f'proc/{pid}/stat', f'{pid} (nested name (worker)) ' + ' '.join(['S'] + ['0'] * 18 + [str(pid + 9)]))
            (root / 'run').mkdir()
            path_type = Path
            mkstemp = tempfile.mkstemp
            reads = []
            def guest_path(value):
                return path_type(root / value.lstrip('/'))
            def command_output(args, **kwargs):
                if args[0] == 'findmnt':
                    return 'tmpfs\n' if memory else 'ext4\n'
                self.assertEqual(args[:2], ['/opt/seeddesk/account-session', 'show'])
                reads.append('identity')
                pid = 900 if transition and len(reads) > 1 else 700
                return f'MainPID={pid}\nActiveEnterTimestampMonotonic=88\nActiveState=active\n'
            output = io.StringIO()
            with patch('pathlib.Path', guest_path), patch.object(subprocess, 'check_output', command_output), patch.object(tempfile, 'mkstemp', lambda **kwargs: mkstemp(prefix=kwargs['prefix'], dir=root / 'run')), patch.object(sys, 'argv', ['-c', *arguments[4:]]), patch('time.clock_gettime_ns', side_effect=[100, 101]), patch('time.time_ns', return_value=102), contextlib.redirect_stdout(output):
                exec(compile(arguments[3], '<guest-snapshot-probe>', 'exec'), {})
            self.assertEqual(reads, ['identity', 'identity'])
            self.assertEqual(len(list((root / 'run').iterdir())), 1)
            return SimpleNamespace(stdout=output.getvalue())

    def test_exact_guest_program_atomically_writes_memory_marker_and_brackets_identity(self):
        from idle_guest import idle_guest
        guest = idle_guest(self.addCleanup)
        guest.ssh_in_isolated_login = self.execute_guest_source
        result = guest.snapshot_state('a' * 32, 'b' * 64, 'c' * 32, write=True)
        self.assertEqual(result['identity'], ['boot-identity', 'active', '700', '709', '88'])
        self.assertEqual((result['uptime_before_ns'], result['uptime_after_ns'], result['realtime_ns']), (100, 101, 102))
        self.assertEqual(result['marker']['challenge'], 'c' * 32)

    def test_exact_guest_program_refuses_disk_markers_and_identity_transitions(self):
        from vm_acceptance import snapshot_state
        for arguments, reason in (({'memory': False}, 'tmpfs'), ({'transition': True}, 'identity changed')):
            with self.subTest(arguments=arguments):
                guest = SimpleNamespace(ssh_in_isolated_login=lambda command: self.execute_guest_source(command, **arguments))
                with self.assertRaisesRegex(RuntimeError, reason):
                    snapshot_state.probe(guest, 'a' * 32, 'b' * 64, 'c' * 32, write=True)
        guest = SimpleNamespace(ssh_in_isolated_login=lambda command: SimpleNamespace(stdout='{}'))
        with self.assertRaisesRegex(RuntimeError, 'did not match'):
            snapshot_state.probe(guest, 'a' * 32, 'b' * 64, 'c' * 32)

    def test_pause_requires_actual_qmp_state_before_any_resume(self):
        guest = FakeGuest()
        self.addCleanup(guest.close)
        token = guest.pause_for_snapshot()
        self.assertEqual(token.state, 'paused')
        guest.resume_snapshot(token)
        self.assertEqual(guest.qmp_calls, ['stop', 'query-status', 'query-status', 'cont'])
        with self.assertRaises(RuntimeError):
            guest.resume_snapshot(token)
        self.assertEqual(guest.qmp_calls.count('cont'), 1)

    def test_same_journal_counts_in_a_new_epoch_query_new_output_geometry(self):
        from vm_acceptance import pointer
        authority = ObservationAuthority()
        epoch = ObservationEpoch(authority)
        epoch.publish()
        widths = iter((1280, 1920))
        queries = []
        def ssh(command):
            width = next(widths)
            queries.append(width)
            return SimpleNamespace(stdout=json.dumps({'outputs': [{'name': 'card0-HDMI-A-1', 'guest_rectangle': {'x': 0, 'y': 0, 'width': width, 'height': 800}, 'snapshot': {'width': width, 'height': 800}}]}))
        guest = SimpleNamespace(observations=epoch, ssh=ssh)
        journal = '{"event":"wayland_socket_exposed"}'
        with patch.object(pointer, 'latest_wayland_socket', return_value=Path('/run/user/1000/wayland-0')):
            first = pointer.guest_pointer_space(guest, journal)
            first[0][0]['guest_rectangle'] = (99, 99, 99, 99)
            self.assertEqual(pointer.guest_pointer_space(guest, journal)[1][2], 1280)
            authority.invalidate()
            epoch.retire()
            guest.observations = ObservationEpoch(authority)
            guest.observations.publish()
            second = pointer.guest_pointer_space(guest, journal)
        self.assertEqual(second[1][2], 1920)
        self.assertEqual(queries, [1280, 1920])


class GuestEpochPublicationTests(unittest.TestCase):
    def test_real_transport_attachment_does_not_publish_before_transaction_validation(self):
        from unittest.mock import Mock
        from idle_guest import idle_guest
        from vm_acceptance import guest as guest_module
        real = idle_guest(self.addCleanup)
        real._observation_epoch.publish()
        old = real.observations
        real.process = SimpleNamespace(poll=lambda: None)
        real.wait_ssh = Mock()
        real.ssh_transport = Mock()
        real.ssh_transport_active = False
        real.transport_metrics = Mock()
        real.observation_directory = None
        real.write_journal_observations = Mock()
        with tempfile.TemporaryDirectory() as directory:
            real.work = Path(directory)
            real.detach_host_transports()
            with patch.object(guest_module, 'InputStateFollower') as inputs, patch.object(guest_module, 'JournalFollower') as journal:
                real.attach_host_transports(publish=False)
                with self.assertRaises(StaleObservation):
                    real.observations.lookup(EvidenceSlot.OUTPUT_SPACE, 0)
                real.publish_observations()
                real.observations.remember(EvidenceSlot.OUTPUT_SPACE, 0, (1920, 1080))
                inputs.return_value.start.assert_called_once()
                journal.return_value.start.assert_called_once()
                real.wait_ssh.assert_called_once()
                self.assertTrue(real.ssh_transport_active)
                real.detach_host_transports()
                inputs.return_value.close.assert_called_once()
                journal.return_value.close.assert_called_once()
        self.assertFalse(real.ssh_transport_active)
        with self.assertRaises(StaleObservation):
            old.lookup(EvidenceSlot.OUTPUT_SPACE, 0)


class FixtureResourceBoundaryTests(unittest.TestCase):
    def test_a_fifo_or_symlink_cannot_masquerade_as_a_captured_frame(self):
        import os
        with tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            fifo = root / 'frame.pipe'
            os.mkfifo(fifo)
            link = root / 'frame.link'
            link.symlink_to(fifo)
            for path in (fifo, link):
                with self.subTest(path=path.name):
                    with self.assertRaises(TypeError):
                        FrozenFixtures.capture({VmFixture.FULL_FRAME: path}, VM_FIXTURE_SPECS)
