from contextlib import ExitStack, contextmanager
from copy import deepcopy
from io import StringIO
import ast
import errno
import json
import os
from pathlib import Path
import select
import shutil
import stat
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest.mock import patch

from vm_acceptance import installed_login_scope as scope
from vm_acceptance import account_broker_owner, account_install_owner
from vm_acceptance.configuration import Clock
from vm_acceptance.operation import Deadline, ObservationAuthority, StaleObservation
import atomic_file
from real_time_refusal import refuse_real_time


def _no_sleep(_seconds):
    raise AssertionError('the login fixture tests move no time')


# The tests' only clock: it stands still, so no budget runs out by the host's load.
MANUAL = Clock(lambda: 0.0, _no_sleep)


def manual_deadline():
    return Deadline.after(10, clock=MANUAL)


def invocation(pid=41, birth=73):
    return SimpleNamespace(boot='a' * 32, invocation='b' * 32,
        run='12345678-1234-1234-1234-123456789abc', pid=pid, started=1000, birth=birth)


class ScriptedProbe:
    def __init__(self, guest, session, source, argv, *, lifetime):
        self.guest, self.session, self.source, self.argv = guest, session, source, argv
        self.identity = json.loads(argv[0])
        self.events = []
        self.ready = dict(stage='ready', installed=self.identity, group=[17, 101], events=[17, 102],
                          service_group=[17, 103], service_events=[17, 104])
        self.ended = dict(self.ready, stage='retired', creator_reaped=True, scope_state='empty',
                         service_state='removed')
        self.replies = [self.ready, self.ended, None]
        self.finish_error = None

    def start(self, *, deadline):
        self.events.append('start')

    def read(self, *, deadline):
        self.events.append('read')
        value = self.replies.pop(0)
        if isinstance(value, BaseException):
            raise value
        return deepcopy(value)

    def acknowledge(self, *, deadline):
        self.events.append('ack')

    def finish(self, *, deadline):
        self.events.append('finish')
        if self.finish_error:
            raise self.finish_error

    def retire(self, *, deadline):
        deadline.check('independent scripted observer retirement')
        self.events.append('retire')


@contextmanager
def actual_creator():
    child = subprocess.Popen([sys.executable, '-c', 'import sys; sys.stdin.buffer.read()'],
                             stdin=subprocess.PIPE, stdout=subprocess.DEVNULL, stderr=subprocess.DEVNULL)
    try:
        yield child
    finally:
        if child.poll() is None:
            child.kill()
        # Its exit is the event; the job's own hang bound ends a child that never exits.
        child.wait()
        child.stdin.close()


def exited_unreaped(child, descriptor):
    child.stdin.close()
    watcher = select.poll()
    watcher.register(descriptor, select.POLLIN)
    # The pidfd turns readable when the child exits, before anyone reaps it.
    watcher.poll()


class BackgroundHolderObservationContracts(unittest.TestCase):
    def setUp(self):
        self.enterContext(refuse_real_time())

    def run_probe(self, source, *, missing=None, fds=(), fd_error=None,
                  signal_error=None, changed=False, zombie=False, birth='73', invocation_id=None):
        status = dict.fromkeys(('CapInh', 'CapPrm', 'CapEff', 'CapBnd', 'CapAmb'), '0000000000000000')
        status.update(NoNewPrivs='1', Seccomp='2', Threads='1', Uid='0 0 0 0')
        if missing:
            del status[missing]
        files = {'/proc/41/status': '\n'.join(f'{key}:\t{value}' for key, value in status.items()),
                 '/proc/41/stat': '41 (holder) ' + ' '.join(['Z' if zombie else 'S', '1'] + ['0'] * 17 + [birth])}
        class ProbePath:
            def __init__(self, value):
                self.value = value
            def __truediv__(self, value):
                return ProbePath(self.value + '/' + str(value))
            def read_text(self):
                return files[self.value]
        unit = 'MainPID=41\nInvocationID=' + (invocation_id if invocation_id is not None else 'b' * 32) + '\nActiveState=active\n'
        replacement = unit.replace('b' * 32, 'c' * 32) if changed else unit
        output = StringIO()
        with ExitStack() as stack:
            stack.enter_context(patch('sys.argv', ['probe', '10', json.dumps([41, 73, 'b' * 32]), '1000']))
            stack.enter_context(patch('time.monotonic', MANUAL.monotonic))
            stack.enter_context(patch('pathlib.Path', ProbePath))
            stack.enter_context(patch('subprocess.run', side_effect=[
                SimpleNamespace(stdout=unit), SimpleNamespace(stdout=replacement)]))
            stack.enter_context(patch('os.listdir', return_value=list(fds), side_effect=fd_error))
            stack.enter_context(patch('os.getresuid', return_value=(1000, 1000, 1000)))
            kill = stack.enter_context(patch('os.kill', side_effect=signal_error))
            stack.enter_context(patch('sys.stdout', output))
            exec(compile(source, '<holder-observation>', 'exec'), {})
        return output.getvalue(), kill

    def test_kernel_observation_requires_successful_fd_enumeration_and_every_capability_field(self):
        output, _ = self.run_probe(account_broker_owner._HOLDER_STATE)
        self.assertEqual(json.loads(output), {'identity': [41, 73, 'b' * 32], 'fds': []})
        for name in ('CapInh', 'CapPrm', 'CapEff', 'CapBnd', 'CapAmb'):
            with self.subTest(name=name), self.assertRaises(KeyError):
                self.run_probe(account_broker_owner._HOLDER_STATE, missing=name)
        with self.assertRaises(PermissionError):
            self.run_probe(account_broker_owner._HOLDER_STATE, fd_error=PermissionError(errno.EACCES, 'denied'))

    def test_dead_or_replaced_holder_cannot_supply_a_successful_observation(self):
        for source in (account_broker_owner._HOLDER_STATE, account_broker_owner._HOLDER_SIGNAL):
            for options in ({'changed': True}, {'zombie': True}, {'birth': '0'}, {'birth': '-1'},
                            {'invocation_id': ' '}, {'invocation_id': 'z' * 32}):
                with self.subTest(source=source, options=options), self.assertRaises(RuntimeError):
                    self.run_probe(source, signal_error=PermissionError(errno.EPERM, 'denied'), **options)

    def test_signal_zero_requires_eperm_and_never_sends_a_destructive_signal(self):
        _, kill = self.run_probe(account_broker_owner._HOLDER_SIGNAL,
            signal_error=PermissionError(errno.EPERM, 'denied'))
        kill.assert_called_once_with(41, 0)
        with self.assertRaises(RuntimeError):
            self.run_probe(account_broker_owner._HOLDER_SIGNAL)
        with self.assertRaises(ProcessLookupError):
            self.run_probe(account_broker_owner._HOLDER_SIGNAL,
                signal_error=ProcessLookupError(errno.ESRCH, 'gone'))


class AccountLogoutContracts(unittest.TestCase):
    def setUp(self):
        self.enterContext(refuse_real_time())

    def owner(self, login='inactive', background='inactive', populated=False):
        commands = []
        def ssh(command, **kwargs):
            commands.append(command)
            if 'systemctl show seeddesk-login@seedtest.service' in command:
                output = login + '\n'
            elif 'systemctl show seeddesk-background-work.service' in command:
                output = background + '\n'
            elif 'cgroup.events' in command:
                output = 'populated ' + str(int(populated)) + '\n'
            elif command == 'cat /sys/class/tty/tty0/active':
                output = 'tty1\n'
            else:
                raise AssertionError(command)
            return SimpleNamespace(stdout=output, returncode=0, stderr='')
        guest = SimpleNamespace(observation_authority=ObservationAuthority(), ssh=ssh)
        owner = account_broker_owner.AccountBrokerOwner(guest, None, None)
        owner.current = {'pid': 41, 'scope': '/sys/fs/cgroup/session-fixture.scope'}
        return owner, commands

    def observe_once(self, observe, accepts, **kwargs):
        evidence = observe()
        if not accepts(evidence):
            raise LookupError('cleanup remains pending')
        return evidence

    def test_failed_units_and_populated_scope_cannot_prove_account_logout(self):
        for login, background, populated in (
                ('failed', 'inactive', False), ('inactive', 'failed', False),
                ('inactive', 'inactive', True), ('active', 'inactive', False)):
            with self.subTest(login=login, background=background, populated=populated):
                owner, commands = self.owner(login, background, populated)
                with patch.object(account_install_owner, 'await_condition', side_effect=self.observe_once):
                    with self.assertRaises((RuntimeError, LookupError)):
                        owner.logout(deadline=manual_deadline())
                self.assertFalse(owner.ended)
                self.assertEqual(commands[0],
                    'systemctl show seeddesk-login@seedtest.service -p ActiveState --value')
                self.assertFalse(any(command.startswith('kill ') for command in commands))
                self.assertNotIn('cat /sys/class/tty/tty0/active', commands)

    def test_only_successfully_ended_units_and_empty_scope_complete_account_logout(self):
        owner, commands = self.owner()
        with patch.object(account_install_owner, 'await_condition', side_effect=self.observe_once):
            owner.logout(deadline=manual_deadline())
        self.assertTrue(owner.ended)
        self.assertFalse(any(command.startswith('kill ') for command in commands))
        self.assertEqual(commands[-1], 'cat /sys/class/tty/tty0/active')


class AccountInstallationFixtureContracts(unittest.TestCase):
    def setUp(self):
        self.enterContext(refuse_real_time())

    def test_setup_waits_for_the_previous_login_cleanup_before_copying(self):
        events = []
        previous = {'scope': '/sys/fs/cgroup/session-fixture.scope', 'pid': 41}
        def ssh(command, **kwargs):
            if '--account-supervision-fixture supervision' in command:
                events.append('observe')
                return SimpleNamespace(returncode=0, stdout=json.dumps(previous))
            if command.startswith('sudo systemctl stop '):
                events.append('stop')
                return SimpleNamespace(returncode=0, stdout='')
            if 'PY_ACCOUNT_INSTALL' in command:
                events.append('install')
                raise LookupError('stop after reaching installation')
            raise AssertionError(command)
        guest = SimpleNamespace(observation_authority=ObservationAuthority(), ssh=ssh)
        owner = account_broker_owner.AccountBrokerOwner(guest, None, None)
        def cleanup(*, deadline, orderly):
            self.assertEqual(owner.current, previous)
            self.assertFalse(orderly)
            events.append('cleanup')
        with patch.object(owner, 'logout', side_effect=cleanup):
            with self.assertRaisesRegex(LookupError, 'reaching installation'):
                owner.launch(deadline=manual_deadline())
        self.assertEqual(events, ['observe', 'stop', 'cleanup', 'install'])


class InstalledLoginScopeContracts(unittest.TestCase):
    def setUp(self):
        self.enterContext(refuse_real_time())

    def observer(self):
        guest = SimpleNamespace(observation_authority=ObservationAuthority())
        deadline = manual_deadline()
        observer = scope.InstalledLoginScope(guest, invocation(), lifetime=deadline,
                                              _probe_factory=ScriptedProbe)
        return observer, deadline

    def test_one_admission_holds_original_descriptors_until_actual_action_then_terminal(self):
        observer, deadline = self.observer()
        probe = observer.probe
        self.assertIsNone(probe.session)
        self.assertEqual(probe.events, [])
        observer.start(deadline=deadline)
        self.assertEqual(probe.events, ['start', 'read'])
        probe.events.append('installed-action-completed')
        result = observer.await_retired(deadline=deadline)
        self.assertEqual(result.creator, (41, 73))
        self.assertEqual(result.group, (17, 101))
        self.assertEqual(result.events, (17, 102))
        self.assertEqual(result.service_group, (17, 103))
        self.assertEqual(result.state, 'empty')
        self.assertEqual(probe.events, ['start', 'read', 'installed-action-completed',
            'ack', 'read', 'ack', 'read', 'ack', 'finish'])
        with self.assertRaises(StaleObservation):
            observer.await_retired(deadline=deadline)
        observer.retire(deadline=deadline)
        observer.retire(deadline=deadline)
        self.assertEqual(probe.events.count('retire'), 1)

    def test_missing_first_admission_cannot_replay_or_claim_scope_retired(self):
        observer, deadline = self.observer()
        observer.probe.replies[0] = ConnectionError('lost ready')
        with self.assertRaises(ConnectionError):
            observer.start(deadline=deadline)
        with self.assertRaises(StaleObservation):
            observer.start(deadline=deadline)
        with self.assertRaises(StaleObservation):
            observer.await_retired(deadline=deadline)
        observer.retire(deadline=manual_deadline())
        self.assertEqual(observer.probe.events, ['start', 'read', 'retire'])
        self.assertIsNone(observer.result)

    def test_wrong_invocation_directory_birth_or_nonterminal_payload_never_completes(self):
        for mutation in ('invocation', 'group', 'creator', 'scope', 'primitive', 'extra', 'service'):
            with self.subTest(mutation=mutation):
                observer, deadline = self.observer()
                observer.start(deadline=deadline)
                value = observer.probe.replies[0]
                if mutation == 'invocation':
                    value['installed'] = dict(value['installed'], invocation='c' * 32)
                elif mutation == 'group':
                    value['group'] = [17, 999]
                elif mutation == 'creator':
                    value['creator_reaped'] = False
                elif mutation == 'scope':
                    value['scope_state'] = 'populated'
                elif mutation == 'primitive':
                    value['group'] = [True, 101]
                elif mutation == 'service':
                    value['service_state'] = 'populated'
                else:
                    value['new-path'] = 'forbidden'
                with self.assertRaises(RuntimeError):
                    observer.await_retired(deadline=deadline)
                observer.retire(deadline=manual_deadline())
                self.assertIsNone(observer.result)
                self.assertEqual(observer.probe.events.count('ack'), 1)

    def test_lost_result_and_nonzero_observer_service_keep_failure_sticky(self):
        for failure in ('read', 'finish'):
            with self.subTest(failure=failure):
                observer, deadline = self.observer()
                observer.start(deadline=deadline)
                if failure == 'read':
                    observer.probe.replies[0] = ConnectionError('lost exact scope result')
                else:
                    observer.probe.finish_error = RuntimeError('observer service failed')
                with self.assertRaises((ConnectionError, RuntimeError)):
                    observer.await_retired(deadline=deadline)
                with self.assertRaises(StaleObservation):
                    observer.await_retired(deadline=deadline)
                observer.retire(deadline=manual_deadline())
                self.assertIsNone(observer.result)
                self.assertEqual(observer.probe.events.count('start'), 1)

    def test_new_guest_epoch_never_reuses_original_observer_authority(self):
        observer, deadline = self.observer()
        observer.start(deadline=deadline)
        observer.guest.observation_authority.invalidate()
        before = list(observer.probe.events)
        with self.assertRaises(StaleObservation):
            observer.await_retired(deadline=deadline)
        with self.assertRaises(StaleObservation):
            observer.retire(deadline=manual_deadline())
        self.assertEqual(observer.probe.events, before)

    def test_empty_before_creator_reap_and_late_members_are_both_pending(self):
        creator = iter((False, False, True, True))
        events = iter(('populated', 'empty'))
        order = []
        def read_creator():
            result = next(creator)
            order.append(('creator', result))
            return result
        def read_scope():
            result = next(events)
            order.append(('scope', result))
            return result
        state = scope._await_scope(read_creator, read_scope, lambda: 5,
                                   lambda delay: order.append(('wait', delay)))
        self.assertEqual(state, 'empty')
        self.assertEqual([entry for entry in order if entry[0] != 'wait'], [
            ('creator', False), ('creator', False), ('creator', True), ('scope', 'populated'),
            ('creator', True), ('scope', 'empty')])

    def test_pinned_events_never_follow_a_recreated_path(self):
        with tempfile.TemporaryDirectory() as directory, ExitStack() as descriptors:
            path = Path(directory) / 'session-a.scope'
            path.mkdir()
            (path / 'cgroup.events').write_text('populated 1\nfrozen 0\n')  # atomic-write: exempt stands in for cgroup.events, which the kernel rewrites in place
            group = os.open(path, os.O_RDONLY | os.O_DIRECTORY)
            descriptors.callback(os.close, group)
            events = os.open('cgroup.events', os.O_RDONLY, dir_fd=group)
            descriptors.callback(os.close, events)
            identity = os.fstat(group).st_ino
            old = path.with_name('retained')
            path.rename(old)
            path.mkdir()
            (path / 'cgroup.events').write_text('populated 0\nfrozen 0\n')  # atomic-write: exempt stands in for cgroup.events, which the kernel rewrites in place
            self.assertNotEqual(path.stat().st_ino, identity)
            self.assertEqual(scope._scope_state(events), 'populated')
            (old / 'cgroup.events').write_text('populated 0\nfrozen 0\n')  # atomic-write: exempt stands in for cgroup.events, which the kernel rewrites in place
            self.assertEqual(scope._scope_state(events), 'empty')
            self.assertEqual(os.fstat(group).st_ino, identity)

    def test_only_enodev_on_admitted_event_descriptor_means_removed(self):
        with tempfile.TemporaryFile() as stream:
            for number in (errno.ENODEV, errno.ENOENT, errno.ESRCH, errno.EIO, errno.EACCES):
                with self.subTest(errno=number), patch.object(scope.os, 'read', side_effect=OSError(number, 'controlled')):
                    if number == errno.ENODEV:
                        self.assertEqual(scope._scope_state(stream.fileno()), 'removed')
                    else:
                        with self.assertRaises(OSError):
                            scope._scope_state(stream.fileno())

    def test_malformed_or_missing_population_cannot_mean_empty(self):
        for data in (b'', b'populated 2\n', b'populated 0\npopulated 1\n', b'frozen 0\n', b'x' * 4097):
            with self.subTest(data=data[:40]), tempfile.TemporaryFile() as stream:
                stream.write(data)
                stream.flush()
                with self.assertRaises(RuntimeError):
                    scope._scope_state(stream.fileno())

    def test_real_creator_zombie_stays_pending_until_actual_parent_reap(self):
        with actual_creator() as child, ExitStack() as descriptors:
            born = scope._birth(child.pid)[0]
            descriptor = os.pidfd_open(child.pid)
            descriptors.callback(os.close, descriptor)
            self.assertFalse(scope._creator_reaped(descriptor, child.pid, born))
            exited_unreaped(child, descriptor)
            self.assertEqual(scope._birth(child.pid)[1], 'Z')
            self.assertFalse(scope._creator_reaped(descriptor, child.pid, born))
            self.assertEqual(child.wait(), 0)
            self.assertTrue(scope._creator_reaped(descriptor, child.pid, born))

    def test_real_proc_open_before_reap_read_after_reap_is_disappearance(self):
        with actual_creator() as child, ExitStack() as descriptors:
            stream = descriptors.enter_context(open(f'/proc/{child.pid}/stat'))
            descriptor = os.pidfd_open(child.pid)
            descriptors.callback(os.close, descriptor)
            exited_unreaped(child, descriptor)
            self.assertEqual(child.wait(), 0)
            with patch('builtins.open', return_value=stream):
                self.assertIsNone(scope._birth(child.pid))
        for number in (errno.EIO, errno.EACCES):
            with self.subTest(errno=number), patch('builtins.open', side_effect=OSError(number, 'controlled')):
                with self.assertRaises(OSError):
                    scope._birth(41)

    def test_the_guest_probe_runs_the_observation_on_its_real_clock(self):
        tree = ast.parse(scope.login_scope_source())
        calls = [node for node in ast.walk(tree) if isinstance(node, ast.Call)
                 and getattr(node.func, 'id', None) == '_observe_scope']
        self.assertEqual([[(keyword.arg, ast.unparse(keyword.value)) for keyword in call.keywords]
                          for call in calls], [[('clock', 'time')]])

    def test_actual_source_retains_original_fds_across_replacement_and_late_population(self):
        with actual_creator() as child, tempfile.TemporaryDirectory() as directory:
            root = Path(directory)
            original = root / 'session-a.scope'
            original.mkdir()
            event_path = original / 'cgroup.events'
            event_path.write_text('populated 1\nfrozen 0\n')  # atomic-write: exempt stands in for cgroup.events, which the kernel rewrites in place
            service = root / 'original.service'
            service.mkdir()
            (service / 'cgroup.events').write_text('populated 1\n')  # atomic-write: exempt stands in for cgroup.events, which the kernel rewrites in place
            identity = scope._installed_identity(invocation(child.pid, scope._birth(child.pid)[0]))
            records, opened = [], []
            actual_open = os.open
            def redirected_open(path, flags, *args, **kwargs):
                if path == '/sys/fs/cgroup':
                    path = root
                descriptor = actual_open(path, flags, *args, **kwargs)
                opened.append(descriptor)
                return descriptor
            def publish(value):
                records.append(deepcopy(value))
                if value['stage'] == 'ready':
                    original.rename(root / 'retained')
                    original.mkdir()
                    (original / 'cgroup.events').write_text('populated 0\n')  # atomic-write: exempt stands in for cgroup.events, which the kernel rewrites in place
                    child.stdin.close()
                    child.wait()
            def pending(_delay):
                (service / 'cgroup.events').write_text('populated 0\n')  # atomic-write: exempt models the kernel cgroup.events file
                (root / 'retained' / 'cgroup.events').write_text('populated 0\nfrozen 0\n')  # atomic-write: exempt stands in for cgroup.events, which the kernel rewrites in place
            with patch.object(scope, '_installed_sample', return_value=(identity, ('original.service',))), \
                    patch.object(scope, '_scope_record', return_value=(('session-a.scope',), (17, 91))), \
                    patch.object(scope.os, 'open', side_effect=redirected_open):
                scope._observe_scope({'installed': identity, 'seconds': 10.0}, publish,
                                     clock=Clock(MANUAL.monotonic, pending))
            self.assertEqual([record['stage'] for record in records], ['ready', 'retired'])
            self.assertEqual(records[0]['group'], records[1]['group'])
            self.assertNotEqual(records[1]['group'][1], original.stat().st_ino)
            self.assertTrue(records[1]['creator_reaped'])
            self.assertEqual(records[1]['scope_state'], 'empty')
            for descriptor in opened:
                with self.assertRaises(OSError):
                    os.fstat(descriptor)
