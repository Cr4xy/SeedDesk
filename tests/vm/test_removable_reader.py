"""Controlled packet schedules use a manual clock with the kernel alarm disabled; blocked-endpoint
cases keep the real 5s alarm, with replies and lost-output pre-staged before release.
"""
from contextlib import contextmanager
import json
import os
import signal
import socket
import struct
import subprocess
import sys
import unittest

from vm_acceptance.removable_source import READ_MEDIA


ENDPOINTS = r'''
import atexit, builtins, json, os, signal, socket, sys, time, types
descriptor, progress, start = int(sys.argv.pop()), int(sys.argv.pop()), int(sys.argv.pop())
mode = sys.argv.pop()
actual_socket = socket.socket
schedule = dict(elapsed=0.0, receives=0, timeouts=[], alarm=None)
if mode in {'chunks', 'refused'}:
    time.monotonic = lambda: schedule['elapsed']
    def timer(which, seconds):
        assert which == signal.ITIMER_REAL and seconds == 5
        schedule['alarm'] = seconds
        return (0.0, 0.0)
    signal.setitimer = timer
    def report_schedule():
        os.write(progress, json.dumps(schedule).encode())
    if mode == 'chunks':
        atexit.register(report_schedule)
class Stream:
    def __init__(self, *arguments):
        assert arguments == (socket.AF_UNIX, socket.SOCK_STREAM)
        self.stream = actual_socket(fileno=descriptor)
    def __enter__(self):
        return self
    def __exit__(self, *errors):
        self.stream.close()
    def connect(self, address):
        assert address == '/run/user/%d/seeddesk-removable-devices-v2' % os.getuid()
    def settimeout(self, seconds):
        assert 0 < seconds <= 3
        if mode == 'chunks':
            schedule['timeouts'].append(seconds)
        self.stream.settimeout(seconds)
    def getsockopt(self, *arguments):
        return self.stream.getsockopt(*arguments)
    def sendall(self, value):
        return self.stream.sendall(value)
    def recv(self, count):
        if mode == 'chunks':
            # Bytes are already in this real stream. One-byte reads advance
            # the controlled observation clock; no host pacing is required.
            result = self.stream.recv(min(count, 1))
            schedule['receives'] += 1
            schedule['elapsed'] += .8
            return result
        return self.stream.recv(count)
socket.socket = Stream
def held(stage):
    os.write(progress, stage)
    while True:
        signal.pause()
class Bus:
    def call_sync(self, *arguments):
        assert 0 < arguments[-2] <= 3000
        return types.SimpleNamespace(unpack=lambda: ({},))
def get_bus(*arguments):
    if mode in {'bus', 'refused'}:
        held(b'bus')
    if mode == 'chunks':
        raise AssertionError('an expired partial frame reached Gio')
    return Bus()
def shared(*arguments):
    raise AssertionError('the shared connection registers by the library Hello, under its default')
repository = types.ModuleType('gi.repository')
# The reader opens a connection of its own, registered by a Hello it bounds as each step.
repository.Gio = types.SimpleNamespace(bus_get_sync=shared,
    DBusConnection=types.SimpleNamespace(new_for_address_sync=get_bus),
    DBusConnectionFlags=types.SimpleNamespace(AUTHENTICATION_CLIENT=1),
    dbus_address_get_for_bus_sync=lambda *arguments: 'unix:path=/run/dbus/system_bus_socket',
    BusType=types.SimpleNamespace(SYSTEM=1), DBusCallFlags=types.SimpleNamespace(NONE=0))
repository.GLib = types.SimpleNamespace(Variant=type('Variant', (), {}),
    VariantType=types.SimpleNamespace(new=lambda value: value))
sys.modules['gi'] = types.ModuleType('gi')
sys.modules['gi.repository'] = repository
actual_import = builtins.__import__
def importing(name, *arguments, **keywords):
    if mode == 'import' and name == 'gi.repository':
        held(b'import')
    return actual_import(name, *arguments, **keywords)
builtins.__import__ = importing
# This fixture gate precedes the actual reader and its timer. It carries no
# observation result and creates no production readiness premise.
if os.read(start, 1) != b'R':
    raise RuntimeError('the reader fixture was never released')
os.close(start)
'''


def list_fields():
    return dict(snapshot={}, error=None, message=None, opened=None, opened_image=None,
                plan=None, busy_volumes=[], next_holder_query=1, holders=None)


def list_reply(fields=None):
    body = json.dumps(list_fields() if fields is None else fields).encode()
    return struct.pack('<I', len(body)) + body


@contextmanager
def reader(mode, fields=None):
    peer, child = socket.socketpair()
    observed, report = os.pipe()
    start, release = os.pipe()
    process = None
    try:
        # The entire fixed reply fits in the socketpair buffer. Its production
        # consumer still sends an actual List request, checked after exit.
        if mode in {'bus', 'chunks', 'refused'}:
            peer.sendall(list_reply(fields))
        request = dict(allocation='3' * 32, root='/home/seedtest/media-' + '3' * 32,
                       serials=[], image_identity=None, seconds=5)
        process = subprocess.Popen([sys.executable, '-c', ENDPOINTS + '\n' + READ_MEDIA,
            json.dumps(request), mode, str(start), str(report), str(child.fileno())],
            pass_fds=(start, report, child.fileno()),
            stdout=subprocess.PIPE, stderr=subprocess.PIPE)
        child.close()
        os.close(start)
        start = None
        os.close(report)
        report = None
        yield process, peer, observed, release
    finally:
        # The exact Popen owns this one child, including before gate release.
        # Closing a transport endpoint is never used as proof of its exit.
        if process is not None:
            if process.poll() is None:
                process.kill()
            process.wait(timeout=5)
            for stream in (process.stdout, process.stderr):
                if stream is not None:
                    stream.close()
        peer.close()
        child.close()
        os.close(observed)
        os.close(release)
        if start is not None:
            os.close(start)
        if report is not None:
            os.close(report)


def assert_list_request(peer):
    peer.settimeout(10)
    def receive(count):
        value = b''
        while len(value) < count:
            chunk = peer.recv(count - len(value))
            if not chunk:
                raise AssertionError('the actual media reader ended before its request')
            value += chunk
        return value
    count = struct.unpack('<I', receive(4))[0]
    if not 0 < count <= 128 or json.loads(receive(count)) != {'operation': 'list'}:
        raise AssertionError('the observation did not dispatch its finite List request')


class MediaReaderLifetimeContracts(unittest.TestCase):
    def test_continuous_partial_socket_frames_cannot_renew_the_total_reader_allowance(self):
        with reader('chunks') as (process, peer, observed, release):
            os.write(release, b'R')
            code = process.wait(timeout=10)
            output, error = process.communicate()
            schedule = json.loads(os.read(observed, 4096))
            assert_list_request(peer)
            self.assertEqual(code, 1)
            self.assertEqual(output, b'')
            self.assertIn(b'TimeoutError: the complete media observation expired', error)
            self.assertEqual(schedule['alarm'], 5)
            self.assertEqual(schedule['receives'], 7)
            self.assertLess(schedule['receives'], len(list_reply()))
            self.assertAlmostEqual(schedule['elapsed'], 5.6)
            self.assertEqual(len(schedule['timeouts']), 9)
            for actual, expected in zip(schedule['timeouts'], [3, 3, 3, 3, 3, 2.6, 1.8, 1, .2]):
                self.assertAlmostEqual(actual, expected)

    def test_a_blocked_gio_bus_acquisition_is_terminated_by_the_actual_kernel_timer(self):
        with reader('bus') as (process, peer, observed, release):
            os.write(release, b'R')
            self.assertEqual(process.wait(timeout=10), -signal.SIGALRM)
            # The stage is retained in the pipe after the child exits. No
            # assumption is made about when this parent was next scheduled.
            self.assertEqual(os.read(observed, 16), b'bus')
            assert_list_request(peer)
            output, _ = process.communicate()
            self.assertEqual(output, b'')

    def test_list_decoder_refuses_old_fields_and_unrelated_operation_results(self):
        legacy = {key: value for key, value in list_fields().items()
                  if key in {'snapshot', 'error', 'message', 'opened', 'plan'}}
        malformed = [legacy, *(dict(list_fields(), **change) for change in (
            {'opened_image': {}}, {'holders': {}}, {'busy_volumes': None},
            {'next_holder_query': 0}, {'next_holder_query': True}))]
        for fields in malformed:
            with self.subTest(fields=fields), reader('refused', fields) as (process, peer, observed, release):
                os.write(release, b'R')
                self.assertEqual(process.wait(timeout=10), 1)
                output, error = process.communicate()
                assert_list_request(peer)
                self.assertEqual(output, b'')
                self.assertIn(b'device service refused its observation', error)
                self.assertEqual(os.read(observed, 16), b'', 'a refused packet never reaches Gio')

    def test_optional_import_has_a_timer_before_output_transport_disappears(self):
        with reader('import') as (process, peer, observed, release):
            # Establish lost output before allowing the actual reader to
            # start. The held import performs no output/socket operations,
            # so BrokenPipe cannot masquerade as the independent alarm.
            process.stdout.close()
            process.stderr.close()
            peer.close()
            os.write(release, b'R')
            self.assertEqual(process.wait(timeout=10), -signal.SIGALRM)
            self.assertEqual(os.read(observed, 16), b'import')
