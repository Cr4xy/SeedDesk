from __future__ import annotations

import importlib.util
from pathlib import Path
import socket
import sys
from types import ModuleType, SimpleNamespace
import unittest
from unittest.mock import patch


class ManualClock:
    """Nanosecond time that moves only when the gesture producer sleeps."""

    def __init__(self):
        self.now = 0

    def read(self):
        return self.now

    def sleep(self, seconds):
        self.now += round(seconds * 1_000_000_000)

    def clock(self):
        from closed_gesture import GestureClock
        return GestureClock(self.read, self.sleep)


class InputServiceLifetimeTests(unittest.TestCase):
    def source(self):
        module = ModuleType('evdev')
        class Codes:
            def __getattr__(self, name):
                value = len(vars(self)) + 1
                setattr(self, name, value)
                return value
        module.AbsInfo = lambda *args: args
        module.UInput = object
        module.ecodes = Codes()
        specification = importlib.util.spec_from_file_location('isolated_input_service', Path(__file__).with_name('interactive_input.py'))
        implementation = importlib.util.module_from_spec(specification)
        with patch.dict(sys.modules, {'evdev': module}):
            specification.loader.exec_module(implementation)
        return implementation

    def test_uncertain_mouse_release_closes_owner_before_a_second_request(self):
        service = self.source()
        peer, client = socket.socketpair()
        self.addCleanup(peer.close)
        self.addCleanup(client.close)
        peer.sendall(b'{"operation":"double_click","nonce":"aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa"}\n')
        owners = []
        class Device:
            def __init__(self, *_args, **kwargs):
                self.mouse = kwargs['name'].endswith('Gesture Mouse')
                self.closed = False
                self.writes = []
                owners.append(self)
            def __enter__(self):
                return self
            def __exit__(self, *_args):
                self.closed = True
            def write(self, *args):
                self.writes.append(args)
                if self.mouse:
                    raise OSError('primary uncertain down' if len(self.writes) == 1 else 'secondary uncertain release')
            def syn(self):
                pass
        arrival, waiting = socket.socketpair()
        self.addCleanup(arrival.close)
        self.addCleanup(waiting.close)
        waiting.sendall(b'x')
        class Server:
            def __init__(self):
                self.accepted = 0
            def __enter__(self):
                return self
            def __exit__(self, *_args):
                pass
            def bind(self, *_args):
                pass
            def listen(self, *_args):
                pass
            def fileno(self):
                return arrival.fileno()
            def settimeout(self, *_args):
                raise AssertionError('the listening socket was given a limit; pace the accept loop by poll')
            def accept(self):
                self.accepted += 1
                if self.accepted > 1:
                    raise AssertionError('poisoned device accepted another request')
                return client, None
        server = Server()
        endpoint = SimpleNamespace(unlink=lambda **kwargs: None, __fspath__=lambda: '/unused')
        with patch.object(service, 'UInput', Device), patch.object(service, 'SOCKET', endpoint), patch.object(service.os, 'fspath', return_value='/unused'), patch.object(service.os, 'chmod'), patch.object(service.signal, 'signal'), patch.object(service.socket, 'socket', return_value=server):
            with self.assertRaises(service.MouseOwnerPoisoned) as failed:
                service.serve()
        self.assertEqual(server.accepted, 1)
        self.assertEqual(len(owners), 2)
        self.assertTrue(all(owner.closed for owner in owners))
        self.assertEqual([write[2] for write in owners[1].writes], [1, 0])
        self.assertIn('primary uncertain down', str(failed.exception.__cause__))
        self.assertTrue(any('secondary uncertain release' in note for note in failed.exception.__cause__.__notes__))

    class Trickle:
        """A peer whose line arrives a byte at a time, as a client starved on a loaded guest sends it, and then
        ends. Its socket is never given a limit: a limit there is a verdict a busy machine reaches."""

        def __init__(self, data):
            self.data = data

        def settimeout(self, _seconds):
            raise AssertionError('a request or answer line was given a written limit')

        def recv(self, _maximum):
            value, self.data = self.data[:1], self.data[1:]
            return value

    def test_a_request_line_arrives_when_it_does_with_no_limit_of_its_own(self):
        # The server read a whole request within a written 2 s: a client starved on a loaded guest was refused.
        service = self.source()
        self.assertEqual(service.read_request(self.Trickle(b'{"operation":"status"}\n')), {'operation': 'status'})
        self.assertEqual(service.read_bounded_line(self.Trickle(b'{"ok":true}\n'), 'answer'), b'{"ok":true}')

    def test_a_peer_that_ends_before_its_line_is_refused_and_an_oversized_line_too(self):
        service = self.source()
        with self.assertRaisesRegex(ConnectionError, 'request ended before a line arrived'):
            service.read_request(self.Trickle(b'{"operation":'))
        with self.assertRaisesRegex(ValueError, 'request is too large'):
            service.read_request(self.Trickle(b'x' * (service.MAX_REQUEST_BYTES + 1)))


    def test_normal_request_emits_one_complete_receipt_and_disconnect_never_presses(self):
        from closed_gesture import double_click, validate_receipt
        service = self.source()
        client, peer = socket.socketpair()
        self.addCleanup(client.close)
        self.addCleanup(peer.close)
        writes = []
        mouse = SimpleNamespace(write=lambda *args: writes.append(args), syn=lambda: None)
        clock = ManualClock()
        def produce(emit, connected, nonce):
            return double_click(emit, connected, nonce, clock=clock.clock())
        with patch.object(service, 'double_click', produce):
            receipt = service.perform_mouse(mouse, client, 'a' * 32, lambda: False)
            self.assertLessEqual(validate_receipt(receipt, 'a' * 32), .300)
            self.assertEqual([entry[2] for entry in writes], [1, 0, 1, 0])
            peer.close()
            with self.assertRaises(ConnectionError):
                service.perform_mouse(mouse, client, 'b' * 32, lambda: False)
            self.assertEqual([entry[2] for entry in writes], [1, 0, 1, 0])


class InterruptedGestureEvidenceTests(unittest.TestCase):
    def test_disconnect_requires_started_receipt_and_released_kernel_slots(self):
        from vm_acceptance.touch_input import interrupted_gesture_released
        import copy
        report = {'ok': True, 'kernel_contacts': [-1] * 4,
            'last_gesture': {'nonce': 'a' * 32, 'started': True,
                             'completed': False, 'disconnected': True}}
        self.assertTrue(interrupted_gesture_released(report, 'a' * 32))
        for field, value in [('started', False), ('disconnected', False), ('nonce', 'b' * 32)]:
            wrong = copy.deepcopy(report)
            wrong['last_gesture'][field] = value
            with self.assertRaises(RuntimeError):
                interrupted_gesture_released(wrong, 'a' * 32)
        wrong = copy.deepcopy(report)
        wrong['kernel_contacts'][2] = 7
        with self.assertRaisesRegex(RuntimeError, 'held kernel contacts'):
            interrupted_gesture_released(wrong, 'a' * 32)
        finished = copy.deepcopy(report)
        finished['last_gesture'].update(completed=True, disconnected=False)
        self.assertFalse(interrupted_gesture_released(finished, 'a' * 32))

    def test_service_receipt_follows_the_start_frame_and_precedes_updates(self):
        service = InputServiceLifetimeTests().source()
        events = []
        request = {'operation': 'gesture', 'gesture': 'pinch', 'direction': 'out',
            'amount': 3, 'duration_ms': 1000, 'steps': 2, 'fingers': 2, 'nonce': 'a' * 32}
        class Peer:
            def fileno(self): return 1
            def sendall(self, payload):
                self_payload = __import__('json').loads(payload)
                assert self_payload['gesture_started'] is True
                assert self_payload['kernel_contacts'] == [1, 2, -1, -1]
                events.append('receipt')
        with patch.object(service, 'emit_contacts', side_effect=lambda *_a, begin: events.append('begin' if begin else 'update')), \
                patch.object(service, 'kernel_contacts', return_value=[1, 2, -1, -1]), \
                patch.object(service, 'wait_until'), patch.object(service.select, 'poll'):
            service.perform(object(), request, Peer(), on_started=lambda: events.append('started'))
        self.assertEqual(events, ['begin', 'started', 'receipt', 'update', 'update'])
