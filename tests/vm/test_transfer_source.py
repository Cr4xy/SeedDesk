from contextlib import redirect_stdout
from copy import deepcopy
import io
import json
from pathlib import Path
import sys
import tempfile
from types import SimpleNamespace
import unittest
from unittest import mock

import atomic_file
from vm_acceptance.operation import ObservationAuthority, OperationExpired, StaleObservation
from vm_acceptance.transfer_files import FILES
from vm_acceptance.transfer_fixture_backend import GuestTransferFixtures
from vm_acceptance.transfer_fixtures import TransferEffect, TransferSession
from vm_acceptance.transfer_source import TransferSource


class NativeSourceContracts(unittest.TestCase):
    def source(self, result):
        source = TransferSource(SimpleNamespace(observation_authority=ObservationAuthority()))
        source.program = mock.Mock(return_value=result)
        return source

    def reply(self):
        return {'peer': {'pid': 42, 'start_ticks': 12, 'pid_namespace': 8},
                'reply': {'snapshot': {'service': 'a' * 32, 'revision': 1, 'readiness': {'state': 'ready'},
                                      'bridge': None, 'devices': [], 'mounts': [], 'imports': [],
                                      'discovery': {'state': 'complete'}},
                          'failure': None, 'mount': None, 'enumeration': None, 'import': None}}

    def test_only_pre_registration_endpoint_absence_is_pending(self):
        source = self.source({'unavailable': 111})
        self.assertIsNone(source.snapshot(None))
        source.program.return_value = self.reply()
        source.snapshot(None)
        source.program.return_value = {'unavailable': 111}
        with self.assertRaises(StaleObservation):
            source.snapshot(None)

    def test_native_terminal_discovery_and_reply_errors_stay_errors(self):
        for state in ('failed', 'partial'):
            value = self.reply()
            value['reply']['snapshot']['discovery'] = {'state': state, 'failure': {'kind': 'io'}}
            with self.subTest(state=state), self.assertRaises(RuntimeError):
                self.source(value).snapshot(None)
        value = self.reply()
        value['reply']['failure'] = {'kind': 'permission'}
        with self.assertRaises(RuntimeError):
            self.source(value).snapshot(None)


class NativePublicationContracts(unittest.TestCase):
    def capture_fixture(self, directory):
        backend = GuestTransferFixtures.__new__(GuestTransferFixtures)
        backend._guest = SimpleNamespace(work=Path(directory))
        backend._operation_diagnostic = backend._operation_kind = None
        backend._source = SimpleNamespace(diagnostic=lambda bound: {}, usb=lambda serial, bound: {},
                                          token=ObservationAuthority().capture())
        backend._dataset = SimpleNamespace(serial='owned')
        backend._session = TransferSession('a' * 32, '/owned', '/owned/imports/sample.bin')
        backend.require_session = mock.Mock()
        backend._device = backend._mount_record = mock.Mock(return_value=object())
        backend._windows = [object()]
        backend._roots = {backend._windows[0]: object()}
        backend._connect_controls = {backend._windows[0]: object()}
        backend._disconnect_controls = {backend._windows[0]: object()}
        backend._references = []
        backend._receivers = SimpleNamespace(register=mock.Mock())
        backend._observations = SimpleNamespace(_capture_operation=mock.Mock(side_effect=[
            SimpleNamespace(snapshot=lambda: {'receipt': 'old-connect'}),
            SimpleNamespace(snapshot=lambda: {'receipt': 'current-stage'}),
        ]))
        return backend

    def test_latest_connect_or_disconnect_capture_uses_the_exact_target_and_fixed_artifact_path(self):
        for kind, operation in ((TransferEffect.MOUNTED, 'connect'), (TransferEffect.DISCONNECTED, 'disconnect')):
            with self.subTest(operation=operation), tempfile.TemporaryDirectory(prefix='transfer-capture-') as directory:
                backend = self.capture_fixture(directory)
                backend.effect(object(), TransferEffect.MOUNTED, deadline=None)
                backend.effect(object(), kind, deadline=None)
                window = backend._windows[0]
                controls = backend._connect_controls if kind is TransferEffect.MOUNTED else backend._disconnect_controls
                backend._observations._capture_operation.assert_called_with(
                    window, backend._roots[window], controls[window], control_ids=('browser-status-message',),
                    resource_namespaces=('transfer.observer', 'transfer.device'))
                error = RuntimeError('business failure')
                backend.capture_failure(error, deadline=None)
                paths = sorted(Path(directory).glob('transfer-failure-*-ui.json'))
                self.assertEqual([p.name for p in paths], ['transfer-failure-' + operation + '-ui.json'])
                self.assertEqual(json.loads(paths[0].read_text()), {'operation': operation, 'receipt': 'current-stage'})
                self.assertEqual(backend._operation_kind, kind)
                self.assertEqual(len(backend._references), 2)

    def test_diagnostic_artifact_failure_preserves_the_business_exception(self):
        for kind in (TransferEffect.MOUNTED, TransferEffect.DISCONNECTED):
            with self.subTest(kind=kind):
                backend = self.capture_fixture('unused-diagnostic-path')
                backend.effect(object(), kind, deadline=None)
                original = OperationExpired('original business stall')
                with mock.patch('vm_acceptance.transfer_fixture_backend.atomic_file.write_text', side_effect=OSError('disk')):
                    with self.assertRaises(OperationExpired) as raised:
                        try:
                            raise original
                        except OperationExpired as error:
                            backend.capture_failure(error, deadline=None)
                            raise
                self.assertIs(raised.exception, original)
                self.assertEqual(str(original), 'original business stall')
                self.assertEqual(len(original.__notes__), 3)

    def test_old_complete_and_new_finishing_import_cannot_certify_publication(self):
        fixture = GuestTransferFixtures.__new__(GuestTransferFixtures)
        fixture._session = TransferSession('a' * 32, '/owned', '/owned/imports/sample.bin')
        subject = {'mount': {'service': 'a' * 32, 'id': 'b' * 32, 'epoch': 1}, 'relative_path': 'sample.bin'}
        old_handle = {'service': 'a' * 32, 'id': 'c' * 32, 'epoch': 1}
        from vm_acceptance.transfer_observations import handle
        fixture._import = {'known': {handle(old_handle)}, 'record': None}
        fixture._read_file = mock.Mock()
        mount = mock.Mock(sample=subject)
        old = {'handle': old_handle, 'source': subject, 'destination': fixture._session.destination,
               'state': {'state': 'complete'}, 'published': True, 'bytes': 4096}
        self.assertFalse(fixture._imported(mount, {'imports': [old]}, None))
        fresh = deepcopy(old)
        fresh['handle']['id'] = 'd' * 32
        fresh['state'] = {'state': 'finishing'}
        self.assertFalse(fixture._imported(mount, {'imports': [fresh]}, None))
        fresh['state'] = {'state': 'complete'}
        fresh['published'] = False
        with self.assertRaises(RuntimeError):
            fixture._imported(mount, {'imports': [fresh]}, None)
        fixture._read_file.assert_not_called()


class GuestFileCustodyContracts(unittest.TestCase):
    def execute(self, request):
        output = io.StringIO()
        with mock.patch.object(sys, 'argv', ['files', json.dumps(request)]), \
                mock.patch('signal.signal'), mock.patch('signal.setitimer'), \
                mock.patch('os.getuid', return_value=1000), redirect_stdout(output):
            exec(compile(FILES, 'finite-transfer-files', 'exec'), {'__name__': '__main__'})
        return json.loads(output.getvalue())

    def test_unknown_or_replaced_import_is_preserved_and_prevents_cleanup_success(self):
        with tempfile.TemporaryDirectory(prefix='transfer-custody-') as home:
            request = {'allocation': 'a' * 32, 'home': home, 'seconds': 5, 'operation': 'allocate'}
            directories = self.execute(request)
            root = Path(home) / ('transfer-' + 'a' * 32)
            payload = root / 'imports' / 'sample.bin'
            atomic_file.write_bytes(payload, b'original')
            base = dict(request, directories=directories)
            with self.assertRaises(RuntimeError):
                self.execute(dict(base, operation='retire', files={}))
            held = self.execute(dict(base, operation='read', path='imports/sample.bin'))
            atomic_file.write_bytes(payload, b'replaced')
            with self.assertRaises(RuntimeError):
                self.execute(dict(base, operation='retire', files={'imports/sample.bin': held['identity']}))
            self.assertEqual(payload.read_bytes(), b'replaced')
            observed = self.execute(dict(base, operation='stat', path='imports/sample.bin'))
            self.assertEqual(self.execute(dict(base, operation='retire', files={'imports/sample.bin': observed['identity']})),
                             {'retired': 'a' * 32})


if __name__ == '__main__':
    unittest.main()
