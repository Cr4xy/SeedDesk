"""Fixture/oracle regressions; no product state or scheduling policy tests."""
import base64
from copy import deepcopy
import atomic_file
from contextlib import contextmanager
import hashlib
import http.client
import io
import struct
import json
import os
from pathlib import Path
import shutil
import socket
import ssl
import subprocess
import sys
import tempfile
import threading
from types import SimpleNamespace
import unittest
from unittest import mock
from xml.etree import ElementTree as ET

from vm_acceptance import network_shares
from vm_acceptance.network_shares_experiments import bind_network_shares_experiments
from vm_acceptance.network_shares_fixture_backend import GuestNetworkSharesFixtures, NetworkSharesGuestFacts
from vm_acceptance.network_shares_product import NetworkSharesProduct, network_handle_key as handle_identity, native_resource, selected_import
from vm_acceptance.network_shares_probe import HOLD_DOWNLOAD
from vm_acceptance.network_shares_native_import import IMPORT_FILE
from vm_acceptance.network_shares_fixtures import (
    AnswerShare, ConnectShare, DisplayShares, FocusShare, LeaveSharePanel, NetworkSharesExperiment, NetworkSharesSession,
    ShareChallenge, ShareConnection,
    ShareResult,
)
from vm_acceptance.network_shares_servers import (
    ACCOUNT, PASSWORD, DavServer, change_trust, dataset, dav_handler, dav_path,
    expected_tree, generate_tls, identity, make_dav_server, multistatus, samba_config, snapshot_tree, tls_baseline,
)
from vm_acceptance.operation import Deadline, ObservationAuthority, StaleObservation
from vm_acceptance.scenario_boundary import require_ordinary_scenario
from vm_acceptance.semantic_operations import Selector


ALLOCATION = "a" * 32


def write_dataset(root, kind):
    root.mkdir()
    for path, data in dataset(ALLOCATION, kind).items():
        if not path:
            continue
        target = root / path
        if data is None:
            target.mkdir()
        else:
            atomic_file.write_bytes(target, data)


@contextmanager
def running_server(server, deadline):
    thread = threading.Thread(target=server.serve_forever, name="network-dav-fixture")
    thread.start()
    try:
        yield server
    finally:
        server.shutdown()
        server.server_close()
        thread.join(timeout=deadline.remaining)
        if thread.is_alive():
            raise RuntimeError("the owned DAV fixture thread did not retire")


def shares_product():
    """The network shares product built by its own constructor over a stand-in guest whose
    observations stay open, with no bridge, observations or receivers. A product assembled
    with `__new__` lacks whatever the step reads next (scripts/bypassed_constructor_check.py)."""
    return NetworkSharesProduct(SimpleNamespace(observation_authority=ObservationAuthority()), None, None, None)


class NetworkFixtureContracts(unittest.TestCase):
    def _temp_dir(self):
        return Path(self.enterContext(tempfile.TemporaryDirectory()))

    def _prepared_product(self, session, service, entries, mounts=()):
        product = shares_product()
        product.session, product.source = session, SimpleNamespace(service=service)
        product.peer = {'pid': 10, 'start_ticks': 20, 'pid_namespace': 30}
        product._network = lambda *_: entries
        product._ready = lambda *_: {'service': service, 'revision': 10, 'mounts': list(mounts)}
        product.require_unsaved('Fixture', session.dav_uri, deadline=Deadline.after(30))
        return product

    def _dav_request(self, port, method, path, *, headers=None, timeout, ssl_context=None):
        client = (http.client.HTTPSConnection("127.0.0.1", port, context=ssl_context, timeout=timeout)
                  if ssl_context is not None else http.client.HTTPConnection("127.0.0.1", port, timeout=timeout))
        try:
            client.request(method, path, headers=headers or {})
            response = client.getresponse()
            return response.status, response.headers, response.read()
        finally:
            client.close()

    def _trust_fixture(self):
        base = self._temp_dir()
        root = base / "owned"
        (root / "private").mkdir(parents=True)
        ca = b"test-owned-ca-data\n"
        atomic_file.write_bytes(root / "private/ca.crt", ca)
        anchors = base / "anchors"
        anchors.mkdir()
        request = {"root": str(root), "root_identity": identity(root), "allocation": ALLOCATION,
            "ca_sha256": hashlib.sha256(ca).hexdigest(), "trust_directory": str(anchors),
            "trust_refresh": ["fixture-refresh"], "seconds": Deadline.after(30).remaining}
        return root, anchors, ca, request

    def test_native_specimen_import_sends_the_exact_held_directory_fd_once_to_its_pinned_service(self):
        # Exercise the guest adapter, including its real open/fstat/close of
        # an owned directory. The peer and framed service reply are controlled;
        # native backend bytes remain the VM oracle's independent observation.
        directory = self._temp_dir()
        info = directory.stat()
        root = Path('/proc') / str(os.getpid())
        birth = int((root/'stat').read_text().rsplit(')', 1)[1].split()[19])
        peer = {'pid': os.getpid(), 'start_ticks': birth,
                'pid_namespace': (root/'ns/pid').stat().st_ino}
        source = {'mount': {'service': 'a'*32, 'id': 'b'*32, 'epoch': 1},
                  'relative_path': 'folder/café.txt'}
        request = {'seconds': 30, 'object': source,
                   'destination': str(directory/'café.txt'),
                   'identity': [info.st_dev, info.st_ino], 'peer': peer}
        seen = []
        reply = json.dumps({'import': {'handle': {'service': 'a'*32, 'id': 'c'*32, 'epoch': 1}}}).encode()
        class Client:
            def __enter__(self): return self
            def __exit__(self, *_): return False
            def settimeout(self, _): pass
            def connect(self, endpoint): seen.append(('connect', endpoint))
            def getsockopt(self, *_): return struct.pack('3i', os.getpid(), os.getuid(), os.getgid())
            def sendmsg(self, payload, ancillary):
                packet = b''.join(payload)
                self.buffer = struct.pack('<I', len(reply)) + reply
                fd = ancillary[0][2][0]
                held = os.fstat(fd)
                seen.append(('request', json.loads(packet[4:]), [held.st_dev, held.st_ino]))
                return len(packet)
            def recv(self, count):
                answer, self.buffer = self.buffer[:count], self.buffer[count:]
                return answer
        def run(value):
            output = io.StringIO()
            with mock.patch.object(sys, 'argv', ['native-specimen', json.dumps(value)]), \
                    mock.patch.object(sys, 'stdout', output), \
                    mock.patch('socket.socket', return_value=Client()), \
                    mock.patch('signal.signal'), mock.patch('signal.setitimer'):
                exec(IMPORT_FILE, {})
            return json.loads(output.getvalue())
        self.assertEqual(run(request)['peer'], peer)
        self.assertEqual(seen[1], ('request', {'operation': 'import', 'object': source,
                         'destination': request['destination']}, request['identity']))
        self.assertEqual(len(seen), 2)
        seen.clear()
        with self.assertRaisesRegex(RuntimeError, 'directory was replaced'):
            run(dict(request, identity=[info.st_dev, info.st_ino+1]))
        self.assertEqual(seen, [])
        with self.assertRaisesRegex(RuntimeError, 'replacement service'):
            run(dict(request, peer=dict(peer, start_ticks=birth+1)))
        self.assertEqual([item[0] for item in seen], ['connect'])

    def test_connect_preparation_waits_for_the_same_client_attempt_on_the_common_owner(self):
        service = 'a' * 32
        session = NetworkSharesSession(ALLOCATION, '/owned', 'smb://127.0.0.1/protected',
                                       'https://127.0.0.1:1234/dav/')
        for change in ('prepared', 'changed-id', 'changed-epoch', 'wrong-owner'):
            with self.subTest(change=change):
                entries = []
                product = self._prepared_product(session, service, entries)
                current = {'location': {'id': 'b' * 32, 'name': 'Fixture', 'server': session.dav_uri,
                                       'folder': '', 'read_only': False, 'on_session_start': False},
                    'state': 'connecting', 'mount_identity': None, 'native': {
                        'attempt': {'service': 'c' * 32, 'id': 'd' * 32, 'epoch': 1},
                        'mount': None, 'bridge': None, 'failure': None}}
                entries.append(current)
                def wait(sample, *_):
                    self.assertIsNone(sample(), 'preparation must not certify a connection')
                    current['native']['attempt']['service'] = service
                    if change == 'changed-id':
                        current['native']['attempt']['id'] = 'e' * 32
                    elif change == 'changed-epoch':
                        current['native']['attempt']['epoch'] = 2
                    elif change == 'wrong-owner':
                        current['native']['attempt']['service'] = 'f' * 32
                        current['state'] = 'connected'
                    return sample()
                product._wait = wait
                if change == 'prepared':
                    connection = product.await_saved(ALLOCATION, 'Fixture', session.dav_uri, deadline=Deadline.after(30))
                    self.assertEqual(connection.owner, service)
                    self.assertEqual(json.loads(connection.attempt)['id'], 'd' * 32)
                else:
                    with self.assertRaises(StaleObservation):
                        product.await_saved(ALLOCATION, 'Fixture', session.dav_uri, deadline=Deadline.after(30))

    def test_fast_tls_failure_must_belong_to_a_new_bookmark_attempt_and_lease_after_connect_baseline(self):
        service = 'a' * 32
        prior_attempt = {'service': service, 'id': 'b' * 32, 'epoch': 1}
        prior_mount = dict(prior_attempt, id='c' * 32, epoch=2)
        session = NetworkSharesSession(ALLOCATION, '/owned', 'smb://127.0.0.1/protected',
                                       'https://127.0.0.1:1234/dav/')
        old_location = {'id': 'd' * 32, 'name': 'Previous', 'server': session.dav_uri, 'folder': '',
                        'read_only': False, 'on_session_start': False}
        previous = {'location': old_location, 'native': {'attempt': prior_attempt}}
        failure = {'kind': 'tls_certificate', 'message': 'The certificate was refused.',
                   'native': {'domain': 'g-tls-error-quark', 'code': 2}}
        for change in ('fresh-fast-failure', 'old-bookmark', 'old-attempt', 'adopted-lease'):
            with self.subTest(change=change):
                entries = [deepcopy(previous)]
                product = self._prepared_product(session, service, entries, mounts=[{'handle': prior_mount}])
                current = {'location': dict(old_location, id='e' * 32, name='Fixture'),
                    'state': 'unavailable', 'mount_identity': None, 'native': {
                        'attempt': dict(prior_attempt, id='f' * 32, epoch=3),
                        'mount': {'handle': dict(prior_mount, id='9' * 32, epoch=4),
                                  'readiness': {'state': 'failed', 'failure': failure}},
                        'bridge': None, 'failure': failure}}
                if change == 'old-bookmark':
                    current['location']['id'] = old_location['id']
                elif change == 'old-attempt':
                    current['native']['attempt'] = deepcopy(prior_attempt)
                elif change == 'adopted-lease':
                    current['native']['mount']['handle'] = deepcopy(prior_mount)
                entries.append(current)
                if change == 'fresh-fast-failure':
                    connection = product.await_saved(ALLOCATION, 'Fixture', session.dav_uri, deadline=Deadline.after(30))
                    self.assertEqual(product.connections[connection]['native']['failure'], failure)
                    self.assertEqual(product.connection_baselines[connection]['revision'], 10)
                else:
                    with self.assertRaises(StaleObservation):
                        product.await_saved(ALLOCATION, 'Fixture', session.dav_uri, deadline=Deadline.after(30))

    def test_terminal_absence_joins_the_captured_logical_handle_and_a_new_revision(self):
        handle = {'service': 'a' * 32, 'id': 'b' * 32, 'epoch': 1}
        connection = ShareConnection(ALLOCATION, 'd' * 32, 'Fixture', 'smb://host/share',
                                     handle_identity(dict(handle, id='c' * 32)), handle['service'])
        baseline = {'native': {'mount': {'handle': handle}}}
        ended = {'state': 'needs_authentication', 'native': {'mount': None,
                 'failure': {'kind': 'cancelled', 'native': None}}}
        snapshot = {'revision': 5, 'mounts': [{'handle': handle}]}
        product = shares_product()
        product.results = {'request': (connection, ShareResult.CANCELLED, baseline, 5)}
        product._view = lambda *_: ended
        product._ready = lambda *_: snapshot
        scope = {'request': 'request'}
        pending = product.observe_result(connection, ShareResult.CANCELLED, scope, deadline=Deadline.after(30))
        self.assertEqual(pending['phase'], 'pending')
        self.assertFalse(pending['complete'])
        # A complete still-live lease is a known negative completion outcome,
        # so a single Cancel/Disconnect can be admitted; unknown snapshots cannot.
        product._ready = lambda *_: None
        self.assertIsNone(product.observe_result(connection, ShareResult.CANCELLED, scope, deadline=Deadline.after(30)))
        product._ready = lambda *_: snapshot
        snapshot['mounts'] = [{'handle': dict(handle, id='e' * 32)}]
        with self.assertRaisesRegex(StaleObservation, 'baseline'):
            product.observe_result(connection, ShareResult.CANCELLED, scope, deadline=Deadline.after(30))
        ended['native']['mount'] = {'handle': handle, 'readiness': {'state': 'starting'}}
        ended['native']['failure'] = {'kind': 'busy', 'native': None}
        self.assertEqual(product.observe_result(connection, ShareResult.CANCELLED, scope,
            deadline=Deadline.after(30))['phase'], 'pending')
        ended['native']['mount'] = None
        with self.assertRaisesRegex(RuntimeError, 'another native failure'):
            product.observe_result(connection, ShareResult.CANCELLED, scope, deadline=Deadline.after(30))
        ended['native']['failure'] = {'kind': 'cancelled', 'native': None}
        snapshot['revision'] = 6
        value = product.observe_result(connection, ShareResult.CANCELLED, scope, deadline=Deadline.after(30))
        self.assertEqual(value['phase'], 'cancelled')
        self.assertTrue(value['mount_absent'] and value['challenge_absent'])

    def test_certificate_failure_joins_sanitized_policy_prose_without_ignoring_native_or_lease_facts(self):
        failure = {'kind': 'tls_certificate', 'message': 'Public policy message',
                   'native': {'domain': 'g-tls-error-quark', 'code': 2}}
        lease = {'handle': {'service': 'a' * 32, 'id': 'b' * 32, 'epoch': 1},
                 'readiness': {'state': 'failed', 'failure': failure}, 'actual_root': None}
        view = {'state': 'unavailable', 'native': {'mount': lease, 'failure': failure}}
        actual = deepcopy(lease)
        actual['readiness']['failure']['message'] = 'Different fixed common-service message'
        snapshot = {'mounts': [actual]}
        product = shares_product()
        product._view, product._ready = lambda *_: view, lambda *_: snapshot
        result, connection = ShareResult.CERTIFICATE_FAILED, object()
        product.results = {'request': (connection, result, view, 1)}
        scope = {'request': 'request'}
        observe = lambda: product.observe_result(connection, result, scope, deadline=Deadline.after(30))
        self.assertEqual(observe()['native_error'], failure['native'])
        for change in ('handle', 'epoch', 'native-code', 'native-domain', 'native-type', 'kind', 'root'):
            wrong = deepcopy(actual)
            if change == 'handle':
                wrong['handle']['id'] = 'c' * 32
            elif change == 'epoch':
                wrong['handle']['epoch'] = 2
            elif change == 'native-code':
                wrong['readiness']['failure']['native']['code'] = 1
            elif change == 'native-domain':
                wrong['readiness']['failure']['native']['domain'] = 'g-io-error-quark'
            elif change == 'native-type':
                wrong['readiness']['failure']['native']['code'] = True
            elif change == 'kind':
                wrong['readiness']['failure']['kind'] = 'io'
            else:
                wrong['actual_root'] = '/unexpected'
            snapshot['mounts'] = [wrong]
            with self.subTest(change=change):
                self.assertIsNone(observe())

    def test_dynamic_import_field_is_resolved_by_id_with_the_actual_label_in_its_owned_window(self):
        handle = {'service': 'a' * 32, 'id': 'b' * 32, 'epoch': 1}
        source = {'mount': handle, 'relative_path': 'folder/bytes.bin'}
        instance = SimpleNamespace(selector=lambda role, label: Selector('file-explorer', role, label, window=8))
        window = SimpleNamespace(instance=instance)
        product = shares_product()
        product.downloads = {'request': {'window': window, 'source': source}}
        field = {'control_id': 'transfer-import-destination-field', 'role': 'text-field',
                 'label': 'Choose a folder for bytes.bin'}
        confirm = {'control_id': 'transfer-import-confirm', 'role': 'button', 'label': 'Import',
                   'value': {'kind': 'resource', 'namespace': 'transfer.object', 'identity': json.dumps(source),
                             'incarnation': handle['service'] + ':1', 'complete': True}}
        product._nodes = lambda *_: [field, confirm]
        product.observations = SimpleNamespace(resolve_control=lambda selector, **_: selector)
        selector = product.import_field('request', deadline=Deadline.after(30))
        self.assertEqual((selector.control_id, selector.label, selector.window),
                         ('transfer-import-destination-field', field['label'], 8))
        confirm['value']['identity'] = json.dumps(dict(source, relative_path='other.bin'))
        with self.assertRaises(StaleObservation):
            product.import_field('request', deadline=Deadline.after(30))

    def test_import_requires_new_exact_object_output_and_native_publication(self):
        handle = {'service': 'a' * 32, 'id': 'b' * 32, 'epoch': 1}
        source = {'mount': handle, 'relative_path': 'folder/bytes.bin'}
        operation = {'handle': dict(handle, id='c' * 32), 'source': source,
                     'destination': '/local/bytes.bin', 'bytes': 0,
                     'state': {'state': 'complete'}, 'published': True}
        def read(value, known=()):
            return selected_import({'imports': [value]}, source, '/local/bytes.bin', set(known))
        self.assertEqual(read(operation), operation)
        self.assertIsNone(read(operation, (handle_identity(operation['handle']),)))
        for key, value in (('destination', '/other/bytes.bin'),
                           ('source', dict(source, relative_path='other.bin')),
                           ('source', dict(source, mount=dict(handle, epoch=2)))):
            with self.subTest(key=key, value=value):
                candidate = deepcopy(operation)
                candidate[key] = value
                self.assertIsNone(read(candidate))
        for change in ({'state': {'state': 'failed'}}, {'published': False}, {'bytes': True}):
            with self.subTest(change=change), self.assertRaises(RuntimeError):
                read(dict(operation, **change))
        with self.assertRaisesRegex(RuntimeError, 'multiple'):
            selected_import({'imports': [operation, dict(operation, handle=dict(handle, id='d' * 32))]},
                            source, '/local/bytes.bin', set())

    def test_challenge_binding_joins_the_full_attempt_lease_serial_flags_and_incarnation(self):
        attempt = {'service': 'a' * 32, 'id': 'b' * 32, 'epoch': 1}
        mount = dict(attempt, id='c' * 32, epoch=2)
        connection = ShareConnection(ALLOCATION, 'd' * 32, 'Fixture', 'smb://host/share',
                                     handle_identity(attempt), attempt['service'])
        challenge = {'serial': 7, 'default_username': '', 'default_domain': '', 'message': 'Authentication required',
                     'need_username': True, 'need_domain': False, 'need_password': True,
                     'anonymous_supported': False}
        native = {'attempt': attempt, 'mount': {'handle': mount, 'readiness': {'state': 'starting'},
                  'challenge': challenge}, 'bridge': {'identity': 4}, 'failure': None}
        data = {'bookmark': connection.location_id, 'state': 'connecting', 'attempt': attempt, 'mount': mount,
                'readiness': {'state': 'starting'}, 'bridge_identity': 4, 'failure': None,
                'challenge': {k: challenge[k] for k in ('serial', 'need_username', 'need_domain',
                                                       'need_password', 'anonymous_supported')}}
        data['challenge']['asking'] = True
        def resource(value):
            return {'kind': 'resource', 'namespace': 'network.native', 'identity': json.dumps(value),
                    'incarnation': attempt['service'] + ':1', 'complete': True}
        self.assertEqual(native_resource(resource(data), connection, native), data)
        for key, value in (('bookmark', 'e' * 32), ('attempt', dict(attempt, epoch=2)),
                           ('mount', dict(mount, id='f' * 32)), ('bridge_identity', True),
                           ('challenge', dict(data['challenge'], serial=True)),
                           ('challenge', dict(data['challenge'], need_password=False))):
            with self.subTest(key=key):
                self.assertIsNone(native_resource(resource(dict(data, **{key: value})), connection, native))
        self.assertIsNone(native_resource(dict(resource(data), incarnation='f' * 32 + ':1'), connection, native))
        self.assertIsNone(native_resource(resource(dict(data, password='must never be present')), connection, native))

        product = shares_product()
        product._view = lambda *_: {'state': 'connecting', 'native': native}
        prefix = 'network-native-' + connection.location_id + '-9-'
        nodes = [{'role': 'dialog', 'parent': None},
                 {'role': 'password-field', 'parent': 0, 'control_id': prefix + '28', 'value': None},
                 {'role': 'password-field', 'parent': 0, 'control_id': prefix + '30', 'value': None},
                 {'role': 'button', 'parent': 0, 'control_id': prefix + '32', 'value': resource(data)},
                 {'role': 'button', 'parent': 0, 'control_id': prefix + '33', 'value': resource(data)}]
        product._nodes = lambda *_: nodes
        self.assertEqual(product._challenge_nodes(connection, None, None)[1], nodes[1:])
        for index, change in ((1, {'parent': 1}), (2, {'control_id': prefix + 'old-30'}),
                              (3, {'parent': 1}), (4, {'control_id': prefix + 'old-33'}),
                              (4, {'value': resource(dict(data, mount=dict(mount, epoch=99)))})):
            original = nodes[index]
            nodes[index] = dict(original, **change)
            with self.subTest(index=index, change=change):
                self.assertIsNone(product._challenge_nodes(connection, None, None))
            nodes[index] = original

    def test_authentication_waits_for_matching_ui_without_replaying_input_or_accepting_a_changed_callback(self):
        for transition in ('visible', 'ended', 'serial', 'lease', 'changed-ui'):
            with self.subTest(transition=transition):
                attempt = {'service': 'a' * 32, 'id': 'b' * 32, 'epoch': 1}
                lease = {'handle': dict(attempt, id='c' * 32, epoch=2),
                         'challenge': {'serial': 7}}
                view = {'native': {'mount': lease}}
                connection = ShareConnection(ALLOCATION, 'd' * 32, 'Fixture', 'smb://host/share',
                                             handle_identity(attempt), attempt['service'])
                question = ShareChallenge(connection, handle_identity(lease['handle']) + ':7',
                                          connection.owner, connection.attempt, None, None)
                controls = {number: SimpleNamespace(selector=SimpleNamespace(control_id=f'field-{number}'))
                            for number in (28, 30, 32)}
                nodes = [{'control_id': controls[number].selector.control_id} for number in (28, 30)]
                product = shares_product()
                product.questions, product.controls = {connection: question}, {question: controls}
                product._view = lambda *_: view
                product._challenge_nodes = mock.Mock(return_value=None)
                waited = False
                def wait(sample, *_):
                    nonlocal waited
                    if not waited:
                        waited = True
                        self.assertIsNone(sample(), 'missing UI does not prove that the callback ended')
                        if transition == 'ended':
                            lease['challenge'] = None
                        elif transition == 'serial':
                            lease['challenge']['serial'] += 1
                        elif transition == 'lease':
                            lease['handle'] = dict(lease['handle'], epoch=3)
                        ui_view = deepcopy(view)
                        if transition == 'changed-ui':
                            ui_view['native']['mount']['challenge']['serial'] += 1
                        product._challenge_nodes.return_value = (ui_view, nodes)
                    return sample()
                product._wait = wait
                module = 'vm_acceptance.network_shares_product.'
                with mock.patch(module + 'type_into_control') as typed, mock.patch(module + 'press_control') as pressed:
                    def answer():
                        product.answer_authentication(None, question, username='fixture-user', domain='',
                                                      password='fixture-password', anonymous=False,
                                                      deadline=Deadline.after(30))
                    if transition == 'visible':
                        answer()
                        self.assertEqual(typed.call_args_list, [
                            mock.call(product.guest, controls[28].selector, 'fixture-user'),
                            mock.call(product.guest, controls[30].selector, 'fixture-password')])
                        pressed.assert_called_once()
                    else:
                        with self.assertRaises(StaleObservation):
                            answer()
                        typed.assert_not_called()
                        pressed.assert_not_called()
                    self.assertNotIn(question, product.controls, 'uncertain input stays single-use')

    def test_held_import_parent_refuses_replacement_and_reads_full_selected_bytes(self):
        source = Path(__file__).parent / 'vm_acceptance/network_shares_servers.py'
        root = self._temp_dir()
        shutil.copyfile(source, root / 'network-shares-servers.py')
        shutil.copyfile(Path(__file__).resolve().parents[2] / 'scripts/atomic_file.py', root / 'atomic_file.py')
        target = root / 'download'
        target.mkdir()
        request = {'root': str(root), 'root_identity': identity(root), 'directory': str(target),
                   'identity': identity(target), 'allocation': ALLOCATION}
        publications = []
        def publish(value):
            publications.append(value)
            if len(publications) == 1:
                atomic_file.write_bytes(target / 'bytes.bin', b'\x00\xffcomplete\x00')
        with mock.patch.object(sys, 'argv', ['held-download', json.dumps(request)]), \
                mock.patch.object(sys, 'path', list(sys.path)):
            exec(HOLD_DOWNLOAD, {'publish': publish})
        self.assertEqual(publications[1]['held'], request['identity'])
        self.assertEqual(publications[1]['tree'], {'': {'kind': 'directory'},
            'bytes.bin': {'kind': 'file', 'hex': b'\x00\xffcomplete\x00'.hex()}})
        (target / 'bytes.bin').unlink()
        def replace_after_hold(value):
            target.rename(root / 'retained-original')
            target.mkdir()
        with mock.patch.object(sys, 'argv', ['held-download', json.dumps(request)]), \
                mock.patch.object(sys, 'path', list(sys.path)), \
                self.assertRaisesRegex(RuntimeError, 'replaced'):
            exec(HOLD_DOWNLOAD, {'publish': replace_after_hold})

    def test_guest_recipes_mask_samba_before_their_single_package_install(self):
        from vm_acceptance.guest_recipes import RECIPES
        for recipe in RECIPES:
            with self.subTest(recipe=recipe.name):
                command = recipe.package_command()
                first, _, transaction = command.partition("\n")
                self.assertEqual(first, "systemctl mask --quiet " + " ".join(recipe.network_shares.masked_services))
                self.assertTrue(transaction)
                self.assertTrue(set(recipe.network_shares.package_artifacts).issubset(recipe.guest_packages))
                self.assertEqual(set(recipe.network_shares.executable_candidates), {"smbd", "smbpasswd", "openssl"})
                self.assertTrue(recipe.network_shares.trust_directory.startswith("/"))

    def test_snapshot_reads_every_exact_binary_zero_length_utf8_and_empty_directory(self):
        root = self._temp_dir() / "data"
        write_dataset(root, "smb")
        self.assertEqual(snapshot_tree(root), expected_tree(ALLOCATION, "smb"))
        self.assertEqual(snapshot_tree(root)["empty"], {"kind": "directory"})
        self.assertEqual(snapshot_tree(root)["zero.bin"], {"kind": "file", "hex": ""})

    def test_snapshot_refuses_a_symlink_instead_of_reading_a_foreign_file(self):
        parent = self._temp_dir()
        root = parent / "data"
        write_dataset(root, "dav")
        atomic_file.write_bytes(parent / "foreign", b"must never be copied")
        (root / "linked").symlink_to(parent / "foreign")
        with self.assertRaisesRegex(RuntimeError, "non-regular"):
            snapshot_tree(root)

    def test_snapshot_fails_a_node_replacement_during_read(self):
        root = self._temp_dir() / "data"
        write_dataset(root, "dav")
        actual_read = os.read
        changed = False

        def replace_after_read(fd, count):
            nonlocal changed
            data = actual_read(fd, count)
            if data and not changed:
                changed = True
                atomic_file.write_bytes(root / "folder/replacement", b"changed")
                (root / "folder/replacement").replace(root / "folder/bytes.bin")
            return data

        with mock.patch("vm_acceptance.network_shares_servers.os.read", replace_after_read):
            with self.assertRaisesRegex(RuntimeError, "changed"):
                snapshot_tree(root)

    def test_dav_depth_one_has_every_child_once_and_empty_depth_one_has_the_collection(self):
        tree = expected_tree(ALLOCATION, "dav")
        body = ET.fromstring(multistatus(tree, "folder", "1"))
        hrefs = [node.text for node in body.findall("{DAV:}response/{DAV:}href")]
        self.assertEqual(hrefs, ["/dav/folder/", "/dav/folder/bytes.bin", "/dav/folder/caf%C3%A9.txt",
                                 "/dav/folder/space%20%26%20name.txt"])
        empty = ET.fromstring(multistatus(tree, "empty", "1"))
        self.assertEqual([n.text for n in empty.findall("{DAV:}response/{DAV:}href")], ["/dav/empty/"])
        for depth in ("infinity", "2", "-1"):
            with self.subTest(depth=depth), self.assertRaises(ValueError):
                multistatus(tree, "", depth)

    def test_dav_path_refuses_foreign_origins_and_traversal(self):
        self.assertEqual(dav_path("/dav/folder/caf%C3%A9.txt"), "folder/caf\u00e9.txt")
        for path in ("https://foreign/dav/file", "/foreign/file", "/dav/../file", "/dav/%2e%2e/file",
                     "/dav/a\\file", "/dav/%00", "/dav/file?credential=leak", "/dav/folder//file"):
            with self.subTest(path=path), self.assertRaises((ValueError, UnicodeError)):
                dav_path(path)

    def test_dav_requires_authentication_and_delivers_exact_zero_and_binary_bytes(self):
        deadline = Deadline.after(30)
        tree = expected_tree(ALLOCATION, "dav")
        server = DavServer(("127.0.0.1", 0), dav_handler(tree, deadline.remaining))
        headers = {"Authorization": "Basic " + base64.b64encode((ACCOUNT + ":" + PASSWORD).encode()).decode()}
        with running_server(server, deadline):
            for path, expected_status, expected in (
                    ("/dav/zero.bin", 200, b""),
                    ("/dav/folder/bytes.bin", 200, dataset(ALLOCATION, "dav")["folder/bytes.bin"]),
                    ("/dav/folder/caf%C3%A9.txt", 200, dataset(ALLOCATION, "dav")["folder/caf\u00e9.txt"]),
                    ("/dav/foreign", 404, b"")):
                status, _, body = self._dav_request(
                    server.server_port, "GET", path, headers=headers, timeout=deadline.remaining)
                self.assertEqual(status, expected_status)
                self.assertEqual(body, expected)
            status, response_headers, body = self._dav_request(
                server.server_port, "PROPFIND", "/dav/", headers={"Depth": "1"}, timeout=deadline.remaining)
            self.assertEqual(status, 401)
            self.assertEqual(body, b"")
            self.assertIn("Basic", response_headers.get("WWW-Authenticate"))

    def test_an_incomplete_tls_peer_cannot_stall_a_second_clients_completed_request(self):
        # Exercise the actual production server factory. With eager accept-loop
        # handshakes, the first peer below blocks the independent real client.
        # The stall budget is generous; elapsed time never counts as success.
        deadline = Deadline.after(60)
        openssl = shutil.which("openssl")
        if openssl is None:
            raise RuntimeError("the declared network TLS fixture tool openssl is missing")
        root = self._temp_dir()
        (root / "private").mkdir()
        def run(args):
            subprocess.run(args, check=True, stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL,
                           stderr=subprocess.DEVNULL, timeout=deadline.remaining)

        generate_tls(root, ALLOCATION, openssl, run)
        server = make_dav_server(root, expected_tree(ALLOCATION, "dav"), deadline.remaining)
        # Close the incomplete peer before running_server tries to stop the
        # accept loop, including when the assertion diagnoses the old bug.
        with running_server(server, deadline):
            with socket.create_connection(("127.0.0.1", server.server_port), timeout=deadline.remaining):
                status, response_headers, body = self._dav_request(
                    server.server_port, "OPTIONS", "/dav/",
                    ssl_context=ssl.create_default_context(cafile=str(root / "private/ca.crt")),
                    timeout=deadline.remaining)
                self.assertEqual(status, 200)
                self.assertEqual(response_headers.get("DAV"), "1")
                self.assertEqual(body, b"")
                baseline = tls_baseline({"root": str(root), "root_identity": identity(root),
                    "allocation": ALLOCATION, "port": server.server_port, "seconds": deadline.remaining})
                self.assertTrue(baseline["default_refused"] and baseline["trusted_verified"])
                self.assertEqual(baseline["port"], server.server_port)

    def test_samba_config_uses_only_private_state_and_cannot_fake_a_ro_bridge(self):
        root = "/home/seedtest/seeddesk-network-" + ALLOCATION
        config = samba_config(root)
        for key in ("private dir", "lock directory", "state directory", "cache directory", "pid directory", "ncalrpc dir"):
            line = next(line for line in config.splitlines() if line.startswith(key + " = "))
            self.assertTrue(line.split(" = ", 1)[1].startswith(root + "/"))
        self.assertIn("passdb backend = smbpasswd:" + root + "/private/passdb", config)
        self.assertIn("read only = no", config)
        self.assertIn("disable netbios = yes", config)
        self.assertIn("bind interfaces only = yes", config)

    def test_trust_cleanup_rejects_even_identical_bytes_at_a_replaced_inode(self):
        _root, anchors, ca, request = self._trust_fixture()
        with mock.patch("vm_acceptance.network_shares_servers.subprocess.run"):
            self.assertTrue(change_trust(request, install=True)["installed"])
            target = anchors / ("seeddesk-network-" + ALLOCATION + ".crt")
            replacement = anchors / "replacement"
            atomic_file.write_bytes(replacement, ca)
            replacement.replace(target)
            with self.assertRaisesRegex(RuntimeError, "replaced"):
                change_trust(request, install=False)
            self.assertEqual(target.read_bytes(), ca)

    def test_failed_trust_refresh_retains_custody_and_cleanup_removes_only_the_owned_anchor(self):
        root, anchors, _ca, request = self._trust_fixture()
        foreign = anchors / "foreign.crt"
        atomic_file.write_bytes(foreign, b"ambient CA bytes")
        with mock.patch("vm_acceptance.network_shares_servers.subprocess.run", side_effect=RuntimeError("refresh")):
            with self.assertRaisesRegex(RuntimeError, "refresh"):
                change_trust(request, install=True)
        self.assertTrue((root / "private/trust-custody.json").is_file())
        with mock.patch("vm_acceptance.network_shares_servers.subprocess.run"):
            self.assertFalse(change_trust(request, install=False)["installed"])
        self.assertFalse((anchors / ("seeddesk-network-" + ALLOCATION + ".crt")).exists())
        self.assertEqual(foreign.read_bytes(), b"ambient CA bytes")

    def test_one_cleanup_failure_does_not_skip_other_owned_processes(self):
        authority = ObservationAuthority()
        calls = []
        facts = NetworkSharesGuestFacts({key: ("/usr/bin/" + key,) for key in ("smbd", "smbpasswd", "openssl")},
                                        "/fixture/trust", ("/fixture/refresh",), ("fixture-smb.service",), {"fixture-samba": ("/fixture/smbd",)})
        backend = GuestNetworkSharesFixtures(SimpleNamespace(observation_authority=authority), None, None, None, None,
                                            product=object(), facts=facts)

        class Owner:
            def __init__(self, name, fail=False):
                self.name, self.fail = name, fail

            def retire(self, *, deadline, force):
                calls.append(self.name)
                self.asserted = deadline.remaining > 0 and force
                if self.fail:
                    raise RuntimeError("first owner failed")

        first, second = Owner("first", True), Owner("second")
        backend._processes = [first, second]
        with self.assertRaisesRegex(RuntimeError, "first owner failed"):
            backend.restore_resources(deadline=Deadline.after(30))
        self.assertEqual(calls, ["first", "second"])
        self.assertTrue(first.asserted and second.asserted)

    def test_ordinary_body_has_no_guest_shell_or_filesystem_capability(self):
        report = require_ordinary_scenario(network_shares.network_shares_phase)
        self.assertEqual(report.entrypoint, "vm_acceptance.network_shares.network_shares_phase")

    def test_the_experiment_grant_is_closed_and_refuses_a_foreign_session_before_guest_input(self):
        class Guest:
            def __getattr__(self, name):
                raise AssertionError("guest was touched: " + name)

        class Backend:
            def require_session(self, session):
                raise StaleObservation("foreign allocation")

            def display(self, session, *, deadline):
                self.require_session(session)

            def leave_panel(self, session, window, *, deadline):
                self.require_session(session)

        bindings = bind_network_shares_experiments(Guest(), Backend())
        self.assertEqual(set(bindings), set(NetworkSharesExperiment))
        self.assertEqual({key: value.parameter_type for key, value in bindings.items()}, {
            NetworkSharesExperiment.DISPLAY: DisplayShares,
            NetworkSharesExperiment.FOCUS: FocusShare,
            NetworkSharesExperiment.CONNECT_FORM: ConnectShare,
            NetworkSharesExperiment.ANSWER_AUTHENTICATION: AnswerShare,
            NetworkSharesExperiment.LEAVE_PANEL: LeaveSharePanel,
        })
        session = NetworkSharesSession(ALLOCATION, "/owned", "smb://127.0.0.1/protected", "https://127.0.0.1/dav/")
        with self.assertRaises(StaleObservation):
            bindings[NetworkSharesExperiment.DISPLAY].handler(DisplayShares(session), deadline=Deadline.after(30))


if __name__ == "__main__":
    unittest.main()
