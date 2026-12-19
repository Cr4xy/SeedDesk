"""Actual finite holder program over controlled process trees and clocks."""
from contextlib import ExitStack
import json
import os
from pathlib import Path
import shlex
import signal
import subprocess
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest import mock

from vm_acceptance.configuration import Clock
from vm_acceptance.operation import Deadline, ObservationAuthority, OperationExpired, current_deadline
from vm_acceptance import removable_diagnostics, removable_fixture_backend
import atomic_file

def setUpModule():
    # The fixtures below are written for udisks2's /media mount root; the
    # host's own guest recipe must not move them.
    patcher = mock.patch("vm_acceptance.removable_mounts.mount_root", return_value="/media/seedtest")
    patcher.start()
    unittest.addModuleCleanup(patcher.stop)


PROC_ENDPOINT = r'''
import os, sys, time, signal
root, fault = sys.argv.pop(), sys.argv.pop()
actual_open, actual_readlink = os.open, os.readlink
elapsed = [0.0]
time.monotonic = lambda: elapsed[0]
def timer(which, seconds):
    assert which == signal.ITIMER_REAL and seconds == 5
    return (0.0, 0.0)
signal.setitimer = timer
birth_reads, link_reads = {}, {}
mapped_self = False
def parent_path(descriptor):
    return actual_readlink('/proc/self/fd/' + str(descriptor))
def opened(path, flags, *arguments, dir_fd=None, **keywords):
    global mapped_self
    if path == '/proc':
        path = root
    if dir_fd is not None:
        parent = parent_path(dir_fd)
        if parent == root and path == str(os.getpid()) and not mapped_self:
            path = 'self'
            mapped_self = True
        if fault == 'permission' and parent == root + '/101' and path == 'fd':
            raise PermissionError('controlled unreadable descriptor directory')
        if fault == 'birth' and parent == root + '/101' and path == 'stat':
            birth_reads[parent] = birth_reads.get(parent, 0) + 1
            if birth_reads[parent] == 2:
                path = 'stat.changed'
    return actual_open(path, flags, *arguments, dir_fd=dir_fd, **keywords)
def linked(path, *, dir_fd=None):
    if dir_fd is not None:
        parent = parent_path(dir_fd)
        key = (parent, path)
        link_reads[key] = link_reads.get(key, 0) + 1
        if fault == 'descriptor' and parent == root + '/101/fd' and path == '5' and link_reads[key] == 2:
            os.unlink(path, dir_fd=dir_fd)
            os.symlink('/media/seedtest/SEEDISO/replaced', path, dir_fd=dir_fd)
        if fault == 'deadline' and parent == root + '/101' and path == 'cwd':
            elapsed[0] = 6
    return actual_readlink(path, dir_fd=dir_fd)
os.open, os.readlink = opened, linked
'''


TIMER_ENDPOINT = r'''
import builtins, json, math, os, signal, sys, time

start, observed = int(sys.argv.pop()), int(sys.argv.pop())
actual_import = builtins.__import__
def imported(name, *arguments, **keywords):
    if name == 'os':
        os.write(observed, b'os')
        while True:
            signal.pause()
    return actual_import(name, *arguments, **keywords)
builtins.__import__ = imported
if os.read(start, 1) != b'R':
    raise RuntimeError('holder timer fixture was not released')
os.close(start)
'''


ALLOCATION = '7' * 32


def stat_record(pid, birth):
    return str(pid) + ' (fixture) ' + ' '.join(['S'] + ['0'] * 18 + [str(birth)])


class ProcTree:
    def __init__(self, root):
        self.root = root
        atomic_file.write_text(root / 'namespace', 'retained namespace endpoint')
        (root / 'self').mkdir()
        atomic_file.write_text(root / 'self/mountinfo',
            '31 1 8:1 / /media/seedtest/SEEDUSB rw - vfat /dev/fixture rw\n'
            '32 1 8:2 / /media/seedtest/SEEDUSB-other rw - vfat /dev/unrelated rw\n')

    def process(self, pid=101, *, descriptors=()):
        path = self.root / str(pid)
        path.mkdir()
        atomic_file.write_text(path / 'stat', stat_record(pid, 42))
        atomic_file.write_text(path / 'stat.changed', stat_record(pid, 43))
        atomic_file.write_text(path / 'comm', 'fixture\n')
        (path / 'ns').mkdir()
        (path / 'ns/mnt').symlink_to(self.root / 'namespace')
        (path / 'fd').mkdir()
        for name in ('cwd', 'root', 'exe'):
            (path / name).symlink_to('/unrelated')
        for number, target in descriptors:
            (path / 'fd' / str(number)).symlink_to(target)
        return path

    def run(self, fault='none'):
        request = dict(allocation=ALLOCATION, mounts=list(removable_diagnostics.mounts()), seconds=5)
        result = subprocess.run([sys.executable, '-c', PROC_ENDPOINT + '\n' + removable_diagnostics.READ_HOLDERS,
            json.dumps(request), fault, str(self.root)], capture_output=True, text=True, timeout=10)
        if result.returncode != 0:
            raise AssertionError('actual holder program failed: ' + result.stderr)
        return json.loads(result.stdout), result.stdout


class CaptureGuest:
    def __init__(self, root, *, fail_frame=False, exhaust=False):
        self.work = root
        self.observation_authority = ObservationAuthority()
        self.now = 0
        self.clock = Clock(lambda: self.now, self.advance)
        self.calls = []
        self.fail_frame, self.exhaust = fail_frame, exhaust

    def advance(self, seconds):
        self.now += seconds

    def endpoint(self, name):
        active = current_deadline()
        self.calls.append((name, active.expires, active.remaining))
        self.now += 5 if self.exhaust and name == 'frame' else 1

    def hmp(self, command):
        if command != 'screendump ' + str(self.work / 'removable-failure.ppm'):
            raise AssertionError('unexpected physical diagnostic command')
        self.endpoint('frame')
        if self.fail_frame:
            raise OSError('controlled unavailable frame')
        atomic_file.write_bytes(self.work / 'removable-failure.ppm', b'controlled frame')

    def ssh(self, command, *, check=True):
        parts = shlex.split(command)
        if len(parts) != 4 or parts[:2] != ['python3', '-c'] or parts[2] != removable_diagnostics.READ_HOLDERS:
            raise AssertionError('capture attempted another guest operation')
        request = json.loads(parts[3])
        if request != dict(allocation=ALLOCATION, mounts=list(removable_diagnostics.mounts()), seconds=2):
            raise AssertionError('holder scan did not inherit the remaining capture allowance')
        self.endpoint('holders')
        value = dict(allocation=ALLOCATION, mounts=list(removable_diagnostics.mounts()), status='partial',
            processes=1, links=0, matches=[], mountinfo=[], reasons={'descriptors_unavailable': 1})
        return SimpleNamespace(returncode=0, stdout=json.dumps(value))


class MediaHolderContracts(unittest.TestCase):
    def test_actual_reader_matches_only_exact_mount_boundaries_and_retains_birth_namespace(self):
        with tempfile.TemporaryDirectory() as directory:
            tree = ProcTree(Path(directory))
            path = tree.process(descriptors=[(5, '/media/seedtest/SEEDISO/payload'),
                (6, '/media/seedtest/SEEDUSB-other/secret'), (7, '/unrelated/private')])
            (path / 'cwd').unlink()
            (path / 'cwd').symlink_to('/media/seedtest/SEEDUSB')
            value, encoded = tree.run()
            self.assertEqual(value['status'], 'complete')
            self.assertEqual({row['target'] for row in value['matches']},
                {'/media/seedtest/SEEDUSB', '/media/seedtest/SEEDISO/payload'})
            self.assertTrue(all(row['pid'] == 101 and row['start_ticks'] == 42
                and row['mount_namespace'] == (tree.root / 'namespace').stat().st_ino
                and row['comm'] == 'fixture' for row in value['matches']))
            self.assertEqual([row['mount_id'] for row in value['mountinfo']], [31])
            self.assertNotIn('secret', encoded)
            self.assertNotIn('private', encoded)
            self.assertNotIn('unrelated', encoded)

    def test_changed_birth_or_descriptor_is_omitted_and_unreadable_facts_are_explicitly_partial(self):
        for fault, reason in (('birth', 'process_changed'), ('descriptor', 'link_changed'),
                              ('permission', 'descriptors_unavailable'), ('deadline', 'deadline')):
            with self.subTest(fault=fault), tempfile.TemporaryDirectory() as directory:
                tree = ProcTree(Path(directory))
                tree.process(descriptors=[(5, '/media/seedtest/SEEDUSB/held')])
                value, _ = tree.run(fault)
                self.assertEqual(value['status'], 'partial')
                self.assertIn(reason, value['reasons'])
                self.assertEqual(value['matches'], [])

    def test_actual_process_descriptor_link_match_and_output_censuses_are_bounded(self):
        for limit in ('process', 'descriptor', 'link', 'match', 'output'):
            with self.subTest(limit=limit), tempfile.TemporaryDirectory() as directory:
                tree = ProcTree(Path(directory))
                if limit == 'process':
                    for pid in range(1, 1026):
                        tree.process(pid)
                elif limit == 'descriptor':
                    tree.process(descriptors=[(number, '/unrelated') for number in range(257)])
                elif limit == 'link':
                    for pid in range(1, 35):
                        tree.process(pid, descriptors=[(number, '/unrelated') for number in range(253)])
                else:
                    target = '/media/seedtest/SEEDUSB/' + ('x' * 1900 if limit == 'output' else 'held')
                    tree.process(descriptors=[(number, target) for number in range(129)])
                value, encoded = tree.run()
                self.assertEqual(value['status'], 'partial')
                self.assertIn(limit + '_limit', value['reasons'])
                self.assertLessEqual(value['processes'], 1024)
                self.assertLessEqual(value['links'], 8192)
                self.assertLessEqual(len(value['matches']), 128)
                self.assertLessEqual(len(encoded.encode()), 65536)

    def test_failed_frame_does_not_skip_other_artifacts_or_give_holders_another_deadline(self):
        with tempfile.TemporaryDirectory() as directory:
            guest = CaptureGuest(Path(directory), fail_frame=True)
            backend = removable_fixture_backend.GuestRemovableFixtures.__new__(
                removable_fixture_backend.GuestRemovableFixtures)
            backend._guest, backend._token = guest, guest.observation_authority.capture()
            backend._session = SimpleNamespace(allocation=ALLOCATION)
            def inventory(_guest, **kwargs):
                guest.endpoint('inventory')
                return {'actual': 'controlled inventory endpoint'}
            def devices(deadline):
                guest.endpoint('devices')
                return {'actual': 'controlled device endpoint', 'peer': [42, 1000, 1000],
                        'snapshot': {'service': '1' * 32}}
            backend._source = SimpleNamespace(read=devices)
            primary = RuntimeError('original removal failure')
            deadline = Deadline.after(5, dilate=False, clock=guest.clock)
            with mock.patch.object(removable_fixture_backend, 'semantic_ui_inventory', inventory), \
                    mock.patch.object(removable_fixture_backend, 'read_automount_state',
                                      return_value={'blocks': []}) as state:
                backend.capture_failure(primary, deadline=deadline)
            self.assertEqual(guest.calls, [('frame', 5, 5), ('inventory', 5, 4),
                                          ('devices', 5, 3), ('holders', 5, 2)])
            self.assertEqual(str(primary), 'original removal failure')
            self.assertEqual(len(primary.__notes__), 1)
            self.assertEqual(json.loads((guest.work / 'removable-failure-holders.json').read_text())['status'], 'partial')
            self.assertTrue((guest.work / 'removable-failure-inventory.json').is_file())
            self.assertTrue((guest.work / 'removable-failure-devices.json').is_file())
            self.assertEqual(state.call_args.args, (guest, 42))
            self.assertEqual(json.loads((guest.work / 'removable-failure-automount.json').read_text()),
                             {'blocks': [], 'snapshot_service': '1' * 32})

    def test_actual_automount_diagnostic_reads_native_policy_without_a_seeddesk_endpoint(self):
        endpoint = r'''
import builtins, io, json, os, sys, types
udev_available = json.loads(sys.argv.pop())
actual_open = builtins.open
def diagnostic_open(path, mode):
    assert path == '/run/udev/data/b8:0' and mode == 'rb'
    if not udev_available:
        raise PermissionError('controlled udev properties unavailable')
    return io.BytesIO(b'E:UDISKS_AUTO=0\nE:ID_BUS=usb\nE:UNRELATED=excluded\n')
builtins.open = diagnostic_open
class Variant:
    def __init__(self, signature, value): self.value = value
    def unpack(self): return self.value
class Error(Exception): pass
class Bus:
    def call_sync(self, destination, path, interface, member, arguments, result, flags, timeout, cancel):
        assert 0 < timeout <= 5000
        if member == 'Hello':
            assert destination == 'org.freedesktop.DBus'
            return Variant(None, (':1.4',))
        if member == 'GetManagedObjects':
            assert destination == 'org.freedesktop.UDisks2'
            return Variant(None, ({'/block': {
                'org.freedesktop.UDisks2.Block': {'HintAuto': Variant(None, False), 'IdLabel': 'SEEDUSB',
                    'IdType': 'ext4', 'IdUsage': 'filesystem', 'Drive': '/drive',
                    'DeviceNumber': os.makedev(8, 0),
                    'Configuration': [('fstab', {'opts': Variant(None, list(b'noauto\0'))})]},
                'org.freedesktop.UDisks2.Filesystem': {}},
                '/drive': {'org.freedesktop.UDisks2.Drive': {
                    'ConnectionBus': Variant(None, 'usb'), 'MediaRemovable': False}}},))
        raise AssertionError('diagnostic attempted another bus operation: ' + member)
def shared(*_):
    raise AssertionError('the shared connection registers by the library Hello, under its default')
repository = types.ModuleType('gi.repository')
# The diagnostic opens a connection of its own, registered by a Hello within its allowance.
repository.Gio = types.SimpleNamespace(BusType=types.SimpleNamespace(SYSTEM=1),
    DBusCallFlags=types.SimpleNamespace(NONE=0), bus_get_sync=shared,
    DBusConnection=types.SimpleNamespace(new_for_address_sync=lambda *_: Bus()),
    DBusConnectionFlags=types.SimpleNamespace(AUTHENTICATION_CLIENT=1),
    dbus_address_get_for_bus_sync=lambda *_: 'unix:path=/run/dbus/system_bus_socket')
repository.GLib = types.SimpleNamespace(Variant=Variant, VariantType=types.SimpleNamespace(new=lambda value: value), Error=Error)
sys.modules['gi'] = types.ModuleType('gi')
sys.modules['gi.repository'] = repository
'''
        for available in (True, False):
            with self.subTest(udev_available=available):
                result = subprocess.run([sys.executable, '-c', endpoint + removable_diagnostics.READ_AUTOMOUNT_STATE,
                                         json.dumps({'pid': 42, 'seconds': 5}), json.dumps(available)],
                                        capture_output=True, text=True, timeout=10)
                self.assertEqual(result.returncode, 0, result.stderr)
                state = json.loads(result.stdout)
                self.assertEqual(set(state), {'blocks'})
                block, = state['blocks']
                if available:
                    self.assertEqual(block.pop('udev'), {'UDISKS_AUTO': '0', 'ID_BUS': 'usb'})
                else:
                    self.assertIn('controlled udev properties unavailable', block.pop('udev_unavailable'))
                self.assertEqual(block, {'path': '/block', 'hint_auto': False, 'label': 'SEEDUSB',
                    'filesystem': 'ext4', 'usage': 'filesystem', 'filesystem_interface': True,
                    'drive': {'connection_bus': 'usb', 'media_removable': False},
                    'configuration_kinds': ['fstab'], 'fstab_noauto': True})

    def test_expired_capture_records_unavailable_without_dispatching_a_holder_scan(self):
        with tempfile.TemporaryDirectory() as directory:
            guest = CaptureGuest(Path(directory), exhaust=True)
            backend = removable_fixture_backend.GuestRemovableFixtures.__new__(
                removable_fixture_backend.GuestRemovableFixtures)
            backend._guest, backend._token = guest, guest.observation_authority.capture()
            backend._session = SimpleNamespace(allocation=ALLOCATION)
            backend._source = SimpleNamespace(read=lambda deadline: self.fail('expired device observation dispatched'))
            primary = RuntimeError('original removal failure')
            with mock.patch.object(removable_fixture_backend, 'semantic_ui_inventory',
                                   side_effect=AssertionError('expired inventory dispatched')):
                backend.capture_failure(primary, deadline=Deadline.after(5, dilate=False, clock=guest.clock))
            self.assertEqual(guest.calls, [('frame', 5, 5)])
            self.assertEqual(json.loads((guest.work / 'removable-failure-holders.json').read_text()),
                             {'status': 'unavailable', 'reason': 'OperationExpired'})
            self.assertEqual(str(primary), 'original removal failure')

    def test_failed_foreign_or_late_holder_replies_cannot_become_an_empty_success(self):
        for fault, expected in (('error', RuntimeError), ('identity', ValueError),
                                ('target', ValueError), ('late', OperationExpired)):
            with self.subTest(fault=fault):
                now, calls = [0], []
                clock = Clock(lambda: now[0], lambda seconds: now.__setitem__(0, now[0] + seconds))
                value = dict(allocation=ALLOCATION, status='complete', mounts=list(removable_diagnostics.mounts()),
                    processes=1, links=1, matches=[], mountinfo=[], reasons={})
                if fault == 'identity':
                    value['allocation'] = '8' * 32
                if fault == 'target':
                    value['matches'] = [dict(kind='fd', descriptor=5, target='/media/seedtest/SEEDUSB-other/secret',
                        pid=101, start_ticks=42, comm='fixture', mount_namespace=123)]
                def reply(command, *, check):
                    calls.append(command)
                    if fault == 'late':
                        now[0] = 6
                    return SimpleNamespace(returncode=1 if fault == 'error' else 0, stdout=json.dumps(value))
                guest = SimpleNamespace(observation_authority=ObservationAuthority(), ssh=reply)
                with self.assertRaises(expected):
                    removable_diagnostics.read_holders(guest, ALLOCATION, deadline=Deadline.after(5, dilate=False, clock=clock))
                self.assertEqual(len(calls), 1)

    def test_actual_default_action_timer_ends_a_blocked_diagnostic_after_output_is_lost(self):
        with ExitStack() as owned:
            start, release = os.pipe()
            start_file = owned.enter_context(os.fdopen(start, 'rb', buffering=0))
            owned.callback(os.close, release)
            observed, report = os.pipe()
            owned.callback(os.close, observed)
            report_file = owned.enter_context(os.fdopen(report, 'wb', buffering=0))
            request = dict(allocation=ALLOCATION, mounts=list(removable_diagnostics.mounts()), seconds=5)
            process = subprocess.Popen([sys.executable, '-c', TIMER_ENDPOINT + '\n' + removable_diagnostics.READ_HOLDERS,
                json.dumps(request), str(report), str(start)], pass_fds=(start, report),
                stdout=subprocess.PIPE, stderr=subprocess.PIPE)
            def retire():
                try:
                    if process.poll() is None:
                        process.kill()
                    process.wait(timeout=5)
                finally:
                    process.stdout.close()
                    process.stderr.close()
            owned.callback(retire)
            start_file.close()
            report_file.close()
            process.stdout.close()
            process.stderr.close()
            os.write(release, b'R')
            self.assertEqual(process.wait(timeout=10), -signal.SIGALRM)
            self.assertEqual(os.read(observed, 16), b'os')
