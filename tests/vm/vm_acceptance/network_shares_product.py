"""
Finite adapter over actual network policy and session GVfs owner: never mounts a share, owns a bus,
or copies a projected pathname.
Drives the owned Explorer and takes evidence only from authenticated service snapshots, complete UI
providers, and launched clients with retained births.
"""
from __future__ import annotations

import base64
from copy import deepcopy
from dataclasses import replace
import json
from pathlib import PurePosixPath
import shlex
import uuid

import atomic_file
from .guest_probe_process import GuestProbeProcess
from .interactive import semantic_ui_inventory, type_into_control, press_control
from .keyboard import switch_display_vt
from .launch import launch_command
from .network_shares_fixtures import ShareChallenge, ShareConnection, ShareMount, ShareProbeApp, ShareResult
from .network_shares_probe import HOLD_DOWNLOAD, NETWORK_NAMESPACE_PROBE, READ_LOCAL
from .network_shares_oracles import same_value
from .network_shares_servers import dataset
from .operation import StaleObservation, operation_scope
from .resource_identity import decode_resource
from .scheduling import DelayLane, sleep_for
from .transfer_observations import handle
from .transfer_probe import validate_namespace_probe
from .transfer_source import TransferSource
from .network_shares_native_import import IMPORT_FILE
from .ui_outcomes import ReceiverObservation, ReceiverRef, WindowRef
from .visual import ppm_color_count, settle_frame
from .visual_constants import MENU_BAR_COLOR, TRUSTED_CONTROLLER_PATH


# Fixture uses only read-only List and exact owned Forget over the product's little-endian bounded
# framing, request envelope, and SO_PEERCRED birth evidence.
# No credential request traverses this channel.
NETWORK_CLIENT = r'''
import errno, json, os, signal, socket, struct, sys
from pathlib import Path
request = json.loads(sys.argv[1])
seconds = request['seconds']
signal.signal(signal.SIGALRM, signal.SIG_DFL)
signal.setitimer(signal.ITIMER_REAL, seconds)
command = request['command']
if command != {'operation': 'list'} and not (set(command) == {'operation', 'id'} and command['operation'] == 'forget'):
    raise RuntimeError('unsupported finite network observation')
def birth(root):
    fields = (root / 'stat').read_text().rsplit(')', 1)[1].split()
    if fields[0] in ('Z', 'X', 'x'):
        raise RuntimeError('the network policy peer ended')
    return int(fields[19])
def receive(stream, count):
    answer = bytearray()
    while len(answer) < count:
        part = stream.recv(count - len(answer))
        if not part:
            raise RuntimeError('the network policy reply ended early')
        answer.extend(part)
    return answer
with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as stream:
    stream.settimeout(seconds)
    try:
        stream.connect('/run/user/%d/seeddesk-network-locations' % os.getuid())
    except OSError as error:
        if error.errno not in (errno.ENOENT, errno.ECONNREFUSED):
            raise
        print(json.dumps({'unavailable': error.errno}))
        sys.exit(0)
    pid, uid, gid = struct.unpack('3i', stream.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))
    if pid <= 0 or uid != os.getuid():
        raise RuntimeError('the network observer reached another account')
    root = Path('/proc') / str(pid)
    before = birth(root)
    body = json.dumps({'operation': 'current', 'request': command}, separators=(',', ':')).encode()
    stream.sendall(struct.pack('<I', len(body)) + body)
    count = struct.unpack('<I', receive(stream, 4))[0]
    if not 0 < count <= 8 * 1024 * 1024:
        raise RuntimeError('the network policy reply exceeded its bound')
    reply = json.loads(receive(stream, count))
    if birth(root) != before:
        raise RuntimeError('the network policy peer was replaced')
    peer = {'pid': pid, 'start_ticks': before, 'pid_namespace': (root / 'ns/pid').stat().st_ino}
print(json.dumps({'reply': reply, 'peer': peer}, separators=(',', ':')))
'''


def network_handle_key(value):
    """A complete handle is retained as a value, never shortened to an ID."""
    handle(value)
    return json.dumps(value, sort_keys=True, separators=(',', ':'))


def selected_import(snapshot, source, destination, known):
    entries = [x for x in snapshot['imports'] if same_value(x['source'], source)
               and x['destination'] == destination and network_handle_key(x['handle']) not in known]
    if len(entries) > 1:
        raise RuntimeError('the selected file has multiple new native Import operations')
    if not entries:
        return None
    imported = entries[0]
    if imported['state']['state'] in ('running', 'cancelling', 'finishing'):
        return None
    if imported['state'] != {'state': 'complete'} or imported['published'] is not True:
        raise RuntimeError('the exact selected native Import did not publish successfully')
    if type(imported['bytes']) is not int or imported['bytes'] < 0:
        raise RuntimeError('the native Import omitted its complete byte count')
    return imported


def failed_mount_facts(mount):
    # The policy intentionally replaces backend error prose. Preserve every
    # other field, including native domain/code and the complete logical lease.
    value = deepcopy(mount)
    if value['readiness'].get('state') == 'failed':
        value['readiness']['failure'].pop('message', None)
    return value


def native_resource(value, connection, native):
    key = decode_resource(value)
    if key is None or key.namespace != 'network.native':
        return None
    data = json.loads(key.identity)
    attempt = native['attempt']
    lease = native['mount']
    challenge = None if lease is None else lease['challenge']
    failure = native['failure']
    readiness = None if lease is None else deepcopy(lease['readiness'])
    if readiness is not None and readiness.get('state') == 'failed':
        reason = readiness['failure']
        readiness['failure'] = {'kind': reason['kind'], 'native': reason['native']}
    wanted = {'bookmark': connection.location_id, 'attempt': attempt,
              'mount': None if lease is None else lease['handle'],
              'readiness': readiness,
              'bridge_identity': None if native['bridge'] is None else native['bridge']['identity'],
              'failure': None if failure is None else {'kind': failure['kind'], 'native': failure['native']}}
    if (type(data) is not dict or set(data) != set(wanted) | {'state', 'challenge'}
            or any(not same_value(data.get(k), v) for k, v in wanted.items())
            or key.incarnation != attempt['service'] + ':' + str(attempt['epoch'])):
        return None
    public = data['challenge']
    if challenge is None:
        if public is not None:
            return None
    elif (type(public) is not dict or set(public) !=
          {'serial', 'need_username', 'need_domain', 'need_password', 'anonymous_supported', 'asking'}
          or any(not same_value(public.get(k), challenge[k]) for k in public if k != 'asking')
          or type(public['asking']) is not bool):
        return None
    return data


class NetworkSharesProduct:
    def __init__(self, guest, bridge, observations, receivers):
        self.guest, self.bridge, self.observations, self.receivers = guest, bridge, observations, receivers
        self.source = TransferSource(guest)
        self.session = self.root_identity = self.peer = None
        self.windows, self.apps, self.connections, self.mounts = [], {}, {}, {}
        self.pending_saves, self.connection_baselines = {}, {}
        self.questions, self.controls, self.results, self.downloads = {}, {}, {}, {}
        self.enumerations, self.projections, self.witnesses = {}, {}, {}
        self.processes, self.references = [], []
        self.started = self.displayed = False

    def _wait(self, sample, deadline, label):
        while True:
            deadline.check(label)
            value = sample()
            if value is not None:
                return value
            sleep_for(.25, lane=DelayLane.OBSERVATION, deadline=deadline)

    def _network(self, deadline, command=None):
        packet = self.source.program(NETWORK_CLIENT, {'command': command or {'operation': 'list'}}, deadline)
        if set(packet) == {'unavailable'} and packet['unavailable'] in (2, 111) and self.peer is None:
            return None
        if set(packet) != {'reply', 'peer'}:
            raise StaleObservation('the retained network policy endpoint disappeared')
        peer, reply = packet['peer'], packet['reply']
        if (type(peer) is not dict or set(peer) != {'pid', 'start_ticks', 'pid_namespace'}
                or any(type(x) is not int or x <= 0 for x in peer.values())):
            raise RuntimeError('the network observer omitted its authenticated peer birth')
        if self.peer is not None and self.peer != peer:
            raise StaleObservation('the network policy owner was replaced')
        self.peer = dict(peer)
        if (type(reply) is not dict or reply.get('error') is not None or reply.get('answer') is not None
                or type(reply.get('connections')) is not list or len(reply['connections']) > 64):
            raise RuntimeError('the network policy refused its finite observation')
        locations = reply['connections']
        ids = [entry['location']['id'] for entry in locations]
        if len(set(ids)) != len(ids):
            raise RuntimeError('the network policy repeated a bookmark')
        for entry in locations:
            if set(entry['location']) != {'id', 'name', 'server', 'folder', 'read_only', 'on_session_start'}:
                raise RuntimeError('network metadata contains unexpected persisted fields')
        return locations

    def _ready(self, deadline):
        snapshot = self.source.snapshot(deadline)
        return snapshot if snapshot is not None and snapshot['readiness'] == {'state': 'ready'} else None

    def _launch_session(self, deadline):
        self.started = True
        with operation_scope(deadline, guest=self.guest):
            self.guest.ssh(launch_command('/opt/seeddesk/seeddeskctl', '/opt/seeddesk/seeddesk',
                                          '/opt/seeddesk/seeddesk-desktop', self.guest.application_ids))
            self.bridge.session_restarted()
        self.source, self.peer = TransferSource(self.guest), None
        self._wait(lambda: self._ready(deadline), deadline, 'the common GVfs session owner becoming ready')

    def prepare(self, session, *, deadline):
        if self.session is not None:
            raise RuntimeError('network product fixture cannot be prepared twice')
        self.session = session
        self.root_identity = self.source.program(
            "import json,os,sys;r=json.loads(sys.argv[1]);s=os.lstat(r['root']);print(json.dumps({'identity':[s.st_dev,s.st_ino]}))",
            {'root': session.root}, deadline)['identity']
        self._launch_session(deadline)

    def session_identity(self):
        self.source.token.check()
        return self.source.service

    def display(self, session, *, deadline):
        if session != self.session:
            raise StaleObservation('display belongs to another network allocation')
        with operation_scope(deadline, guest=self.guest):
            switch_display_vt(self.guest, 'ctrl-alt-f9')
            settle_frame(self.guest, 'network-shares-session',
                         lambda frame: ppm_color_count(frame, MENU_BAR_COLOR, tolerance=2) > 5000,
                         deadline_seconds=deadline.remaining)
        self.displayed = True

    def launch_explorer(self, *, deadline):
        if not self.displayed:
            raise RuntimeError('the network desktop has not been observed')
        with operation_scope(deadline, guest=self.guest):
            window = WindowRef(self.bridge.menu_entry('file explorer', 'file-explorer', True, deadline=deadline))
        self.windows.append(window)
        self.owned_window(window, deadline=deadline)
        return window

    def launch_probe_app(self, allocation, *, deadline):
        if allocation != self.session.allocation or len(self.apps) >= 2:
            raise StaleObservation('namespace probes require this run and its two ordinary clients')
        with operation_scope(deadline, guest=self.guest):
            window = self.bridge.new_terminal(deadline)
        self.windows.append(window)
        self.owned_window(window, deadline=deadline)
        app = ShareProbeApp(allocation, uuid.uuid4().hex)
        self.apps[app] = window
        return app

    def probe_instance(self, app, *, deadline):
        if app not in self.apps:
            raise StaleObservation('this namespace client belongs to another retained launch')
        return self.owned_window(self.apps[app], deadline=deadline)

    def owned_window(self, window, *, deadline):
        if type(window) is not WindowRef or window not in self.windows:
            raise StaleObservation('this network operation names another application launch')
        window.instance.check(self.guest)
        self.bridge.require_native(window.instance, deadline)
        return window.instance

    def _nodes(self, window, deadline):
        instance = self.owned_window(window, deadline=deadline)
        with operation_scope(deadline, guest=self.guest):
            inventory = semantic_ui_inventory(self.guest, within_seconds=deadline.remaining)
        sources = [x for x in inventory.get('sources', ()) if x.get('application_id') == instance.application
                   and x.get('window') == instance.window]
        if len(sources) > 1:
            raise RuntimeError('the owned network window has multiple UI providers')
        return sources[0]['nodes'] if sources and sources[0].get('status') == 'complete' else None

    def _resolve_node(self, window, node, deadline):
        # Raw provider nodes do not carry Navigator's enriched provider/window
        # fields. Resolve the observed ID/label in the retained canonical window,
        # then let the ordinary observer pin the provider and modal ancestry.
        selector = replace(window.instance.selector(node['role'], node['label']), control_id=node['control_id'])
        return self.observations.resolve_control(selector, deadline=deadline)

    def require_unsaved(self, name, uri, *, deadline):
        entries = self._wait(lambda: self._network(deadline), deadline, 'the network policy List reply')
        if (uri not in (self.session.smb_uri, self.session.dav_uri) or (name, uri) in self.pending_saves
                or any(x['location']['name'] == name for x in entries)):
            raise StaleObservation('the fixture bookmark name already exists')
        snapshot = self._ready(deadline)
        if snapshot is None:
            raise RuntimeError('the Connect input baseline lacks a ready common owner')
        self.pending_saves[name, uri] = {
            'bookmarks': {x['location']['id'] for x in entries},
            'attempts': {network_handle_key(x['native']['attempt']) for x in entries if x.get('native') is not None},
            'mounts': {network_handle_key(x['handle']) for x in snapshot['mounts']},
            'revision': snapshot['revision'], 'owner': snapshot['service'], 'peer': deepcopy(self.peer)}

    def await_saved(self, allocation, name, uri, *, deadline):
        baseline = self.pending_saves.pop((name, uri))
        preparing = None
        def sample():
            nonlocal preparing
            entries = self._network(deadline)
            if entries is None:
                return None
            found = [x for x in entries if x['location']['name'] == name]
            if len(found) > 1:
                raise RuntimeError('the fixture bookmark name is ambiguous')
            if not found or found[0].get('native') is None:
                return None
            view = found[0]
            if (view['location']['server'] != uri or view['location']['folder'] != ''
                    or view['location']['read_only'] is not False):
                raise StaleObservation('the saved bookmark differs from the entered fixture endpoint')
            native = view['native']
            attempt = network_handle_key(native['attempt'])
            if (self.source.service != baseline['owner']
                    or self.peer != baseline['peer'] or view['location']['id'] in baseline['bookmarks']
                    or attempt in baseline['attempts'] or native['mount'] is not None
                    and network_handle_key(native['mount']['handle']) in baseline['mounts']):
                raise StaleObservation('the connection did not create a fresh bookmark/attempt after its input baseline')
            client = (view['location']['id'], native['attempt']['id'], native['attempt']['epoch'])
            if preparing is not None and client != preparing:
                raise StaleObservation('connection preparation replaced its client attempt')
            if native['attempt']['service'] != self.source.service:
                # Connect can reply before its worker discovers the common
                # owner. This placeholder grants no mount/result authority.
                if (view['state'] == 'connecting' and native['mount'] is None
                        and native['bridge'] is None and native['failure'] is None):
                    preparing = client
                    return None
                raise StaleObservation('the prepared connection names another common owner')
            connection = ShareConnection(allocation, view['location']['id'], name, uri, attempt, self.source.service)
            self.connections[connection] = deepcopy(view)
            self.connection_baselines[connection] = baseline
            self._validate(connection, view)
            return connection
        return self._wait(sample, deadline, 'the exact saved native bookmark and attempt')

    def _validate(self, connection, view):
        native = view.get('native')
        if (type(native) is not dict or set(native) != {'attempt', 'mount', 'bridge', 'failure'}
                or network_handle_key(native['attempt']) != connection.attempt or connection.owner != self.source.service
                or view['location'] != self.connections[connection]['location'] or view.get('mount_identity') is not None):
            raise StaleObservation('the network connection changed bookmark, attempt or owner')
        lease = native['mount']
        if lease is not None:
            handle(lease['handle'], service=connection.owner)
            if network_handle_key(lease['handle']) in self.connection_baselines[connection]['mounts']:
                raise StaleObservation('the new attempt adopted a logical mount from before Connect')
            previous = self.connections[connection]['native']['mount']
            if previous is not None and previous['handle'] != lease['handle']:
                raise StaleObservation('the native attempt replaced its logical lease')
            self.connections[connection] = deepcopy(view)
        return native

    def _view(self, connection, deadline):
        if connection not in self.connections:
            raise StaleObservation('the fixture never retained this bookmark attempt')
        found = [x for x in self._network(deadline) if x['location']['id'] == connection.location_id]
        if len(found) != 1:
            raise StaleObservation('the retained network bookmark disappeared')
        view = found[0]
        self._validate(connection, view)
        return view

    def _challenge_nodes(self, connection, window, deadline):
        view = self._view(connection, deadline)
        native = view['native']
        lease = native['mount']
        if lease is None or lease.get('challenge') is None:
            return None
        challenge = lease['challenge']
        if challenge.get('default_username') != '' or challenge.get('default_domain') != '':
            raise RuntimeError('the native authentication observation echoed credential defaults')
        nodes = self._nodes(window, deadline)
        if nodes is None:
            return None
        # Secret inputs expose no values, so join them to the exact resource via sibling
        # Continue/Cancel buttons sharing the same modal parent and process-local callback receipt.
        # An unrelated button cannot bind an input from another callback or dialog.
        prefix = 'network-native-' + connection.location_id + '-'
        anchors = []
        for node in nodes:
            control_id = node.get('control_id') or ''
            if node.get('role') != 'button' or not control_id.startswith(prefix):
                continue
            group, _, number = control_id.rpartition('-')
            if number not in ('32', '33'):
                continue
            binding = native_resource(node.get('value'), connection, native)
            if binding is not None and binding['state'] == view['state'] and binding['challenge']['asking']:
                anchors.append((group, node.get('parent'), number))
        if not anchors:
            return None
        group, parent, _ = anchors[0]
        if (parent is None or len(anchors) != 2 or {a[2] for a in anchors} != {'32', '33'}
                or any(a[:2] != (group, parent) for a in anchors)):
            return None
        candidates = [node for node in nodes if node.get('parent') == parent
                      and (node.get('control_id') or '').rsplit('-', 1)[0] == group]
        for number, flag in ((28, 'need_username'), (29, 'need_domain'), (30, 'need_password')):
            if challenge[flag]:
                fields = [n for n in candidates if n.get('control_id') == group + '-' + str(number)]
                if (len(fields) != 1 or fields[0].get('role') != 'password-field'
                        or fields[0].get('value') is not None):
                    return None
        return view, candidates

    def challenge(self, connection, window, *, certificate_refusal=False, deadline):
        def sample():
            if certificate_refusal:
                view = self._view(connection, deadline)
                failure = view['native']['failure']
                if failure is not None:
                    if failure.get('native') != {'domain': 'g-tls-error-quark', 'code': 2}:
                        raise RuntimeError('the certificate attempt ended with another native failure')
                    return False
            return self._challenge_nodes(connection, window, deadline)
        observed = self._wait(sample, deadline,
                                 'the exact native asking callback or terminal certificate refusal')
        if observed is False:
            return None
        view, nodes = observed
        def control(number, role):
            found = [n for n in nodes if n['control_id'].endswith('-' + str(number)) and n['role'] == role]
            if len(found) != 1:
                raise RuntimeError('the native challenge has no unique required input control')
            node = found[0]
            return self._resolve_node(window, node, deadline)
        lease = view['native']['mount']
        challenge_id = network_handle_key(lease['handle']) + ':' + str(lease['challenge']['serial'])
        nonce = uuid.uuid4().hex
        reference = ReceiverRef('network-challenge', nonce, nonce, 'network-challenge-v1', self.source.token, owner=window)
        question = ShareChallenge(connection, challenge_id, connection.owner, connection.attempt,
                                  control(33, 'button'), reference)
        self.questions[connection] = question
        self.controls[question] = {number: control(number, 'password-field') for number, flag in
                                  ((28, 'need_username'), (29, 'need_domain'), (30, 'need_password'))
                                  if lease['challenge'][flag]}
        self.controls[question][32] = control(32, 'button')
        def read(bound):
            # Only the native callback signals the question ended; File Explorer can be momentarily
            # unbindable during provider lag, redraws, or one-revision service skew.
            # Wait for its controls rather than treating that instant as an ended question.
            def sample():
                lease = self._view(connection, bound)['native']['mount']
                if (lease is None or lease.get('challenge') is None or network_handle_key(lease['handle'])
                        + ':' + str(lease['challenge']['serial']) != challenge_id):
                    return 'ended'
                found = self._challenge_nodes(connection, window, bound)
                if found is None:
                    return None
                current = found[0]['native']['mount']
                return 'asking' if network_handle_key(current['handle']) + ':' + str(
                    current['challenge']['serial']) == challenge_id else 'ended'
            phase = self._wait(sample, bound, 'the asking native callback in its window, or its end')
            return ReceiverObservation(reference, 0, {'phase': phase,
                'challenge': challenge_id, 'attempt': connection.attempt})
        self.receivers.register(reference, read)
        self.references.append(reference)
        return question

    def answer_authentication(self, window, question, *, username, domain, password, anonymous, deadline):
        if self.questions.get(question.connection) != question or anonymous:
            raise StaleObservation('the fixture has no matching observed credential challenge')
        def require_current():
            def sample():
                # The native callback can still be asking while an inventory
                # provider has not answered or its controls are being redrawn.
                # Wait for UI evidence, but never wait out a retired callback.
                lease = self._view(question.connection, deadline)['native']['mount']
                if lease is None or lease.get('challenge') is None:
                    raise StaleObservation('the observed authentication callback no longer asks')
                if network_handle_key(lease['handle']) + ':' + str(lease['challenge']['serial']) != question.identity:
                    raise StaleObservation('authentication input names an old native callback')
                current = self._challenge_nodes(question.connection, window, deadline)
                if current is None:
                    return None
                lease = current[0]['native']['mount']
                if network_handle_key(lease['handle']) + ':' + str(lease['challenge']['serial']) != question.identity:
                    raise StaleObservation('authentication input names an old native callback')
                return current[1]
            return self._wait(sample, deadline, 'the same native authentication callback and its complete UI controls')
        controls = self.controls.pop(question)  # One attempt, including uncertain input.
        with operation_scope(deadline, guest=self.guest):
            for number, secret in ((28, username), (29, domain), (30, password)):
                if number in controls:
                    nodes = require_current()
                    control = controls[number]
                    if not any(n.get('control_id') == control.selector.control_id for n in nodes):
                        raise StaleObservation('the exact authentication field was replaced')
                    # Fixture-only lease: no ordinary parameter, receipt, value,
                    # diagnostic, error message or persisted metadata gets it.
                    type_into_control(self.guest, control.selector, secret)
            require_current()
            press_control(self.guest, controls[32].selector, complete=lambda before, after: True)

    def arm_result(self, connection, result, scope, *, deadline):
        view = self._view(connection, deadline)
        snapshot = self._ready(deadline)
        if snapshot is None:
            raise RuntimeError('the result baseline lacks the ready common owner')
        lease = view['native']['mount']
        if result is ShareResult.CANCELLED:
            question = self.questions.get(connection)
            if (question is None or lease is None or lease['challenge'] is None
                    or network_handle_key(lease['handle']) + ':' + str(lease['challenge']['serial']) != question.identity):
                raise StaleObservation('cancellation has no current exact observed challenge')
        if result is ShareResult.DISCONNECTED and (
                self._live_mount(connection, view, snapshot) is None):
            raise StaleObservation('disconnect cannot use historical mount absence')
        if result is ShareResult.CERTIFICATE_REFUSED and (lease is None or
                view['native']['failure'] is None or view['native']['failure']['native'] !=
                {'domain': 'g-tls-error-quark', 'code': 2}):
            raise StaleObservation('certificate release requires its captured failed-live lease')
        self.results[scope['request']] = (connection, result, deepcopy(view), snapshot['revision'])

    @staticmethod
    def _receipt(scope, **fields):
        return {'scope': deepcopy(scope), 'phase': 'completed', 'complete': True, **fields}

    def observe_result(self, connection, result, scope, *, deadline):
        expected, wanted, baseline, revision = self.results[scope['request']]
        if (connection, result) != (expected, wanted):
            raise StaleObservation('the result names another armed operation')
        view, snapshot = self._view(connection, deadline), self._ready(deadline)
        if snapshot is None:
            return None
        native = view['native']
        pending = self._receipt(scope, phase='pending', complete=False)
        if result is ShareResult.CONNECTED:
            if view['state'] != 'connected':
                if native['failure'] is not None:
                    raise RuntimeError('the native connection failed instead of connecting')
                return pending
            if self._live_mount(connection, view, snapshot) is None:
                return None
            return self._receipt(scope, result=result.value, terminal=True)
        failure = native['failure']
        if result in (ShareResult.CERTIFICATE_FAILED, ShareResult.CERTIFICATE_REFUSED):
            if view['state'] == 'connected':
                raise RuntimeError('the untrusted certificate was accepted instead of refused')
            if failure is None:
                return pending
            if failure.get('native') != {'domain': 'g-tls-error-quark', 'code': 2}:
                raise RuntimeError('the native failure did not retain the actual TLS certificate code')
            if result is ShareResult.CERTIFICATE_FAILED:
                lease = native['mount']
                if lease is None or lease['readiness'].get('state') != 'failed':
                    return None
                if not any(same_value(failed_mount_facts(x), failed_mount_facts(lease)) for x in snapshot['mounts']):
                    return None
                return self._receipt(scope, phase='failed', result=result.value, terminal=True,
                                     mount_present=True, native_error=deepcopy(failure['native']))
        elif result is ShareResult.CANCELLED:
            if failure is None:
                return pending
            if failure.get('kind') == 'busy' and native['mount'] is not None:
                # The exact observed lease can remain Starting briefly after
                # Cancel. The policy retains custody while native completion
                # arrives and logical Unmount becomes possible.
                return pending
            if failure.get('kind') != 'cancelled':
                raise RuntimeError('authentication cancellation raced another native failure (' + str(failure.get('kind')) + ')')
        if native['mount'] is not None or view['state'] in ('connecting', 'disconnecting', 'connected'):
            return pending
        prior = baseline['native']['mount'] or self.connections[connection]['native']['mount']
        if prior is None:
            raise StaleObservation('terminal absence has no captured exact logical mount')
        if any(x['handle'] == prior['handle'] for x in snapshot['mounts']):
            return pending
        if snapshot['revision'] <= revision:
            raise StaleObservation('native mount absence did not advance past the exact live-lease baseline')
        return self._receipt(scope, phase='failed' if result is ShareResult.CERTIFICATE_REFUSED else
                             'cancelled' if result is ShareResult.CANCELLED else 'completed',
                             result=result.value, terminal=True, mount_absent=True, challenge_absent=True,
                             native_error=None if failure is None else deepcopy(failure['native']))

    def _live_mount(self, connection, view, snapshot):
        native = view['native']
        lease, bridge = native['mount'], native['bridge']
        if (view['state'] != 'connected' or lease is None or lease['readiness'] != {'state': 'ready'}
                or bridge is None or bridge != snapshot['bridge'] or bridge['read_only'] is not False
                or not all(lease['capabilities'].get(k) is True for k in
                           ('native_list', 'native_pull', 'read_only_projection'))):
            return None
        found = [x for x in snapshot['mounts'] if x['handle'] == lease['handle']]
        if len(found) != 1 or found[0] != lease or lease['actual_root'] != view['local_path']:
            return None
        PurePosixPath(lease['actual_root']).relative_to(bridge['actual_root'])
        return lease, bridge

    def mount(self, connection, *, deadline):
        def sample():
            snapshot, view = self._ready(deadline), self._view(connection, deadline)
            live = None if snapshot is None else self._live_mount(connection, view, snapshot)
            return live
        native, bridge = self._wait(sample, deadline, 'the current common Ready mount and exact broker mapping')
        self.source.inherited_fuse(bridge, deadline)
        mount = ShareMount(connection, connection.owner, network_handle_key(native['handle']),
                           json.dumps(bridge, sort_keys=True, separators=(',', ':')), native['actual_root'])
        self.mounts[mount] = (deepcopy(native), deepcopy(bridge))
        return mount

    def _retained(self, mount, deadline):
        if mount not in self.mounts:
            raise StaleObservation('the network fixture has no retained logical mount')
        snapshot, view = self._ready(deadline), self._view(mount.connection, deadline)
        current = None if snapshot is None else self._live_mount(mount.connection, view, snapshot)
        if current != self.mounts[mount]:
            raise StaleObservation('the original owner, lease epoch, bridge or selected root changed')
        return current

    def arm_enumeration(self, mount, scope, *, deadline):
        self._retained(mount, deadline)
        self.enumerations[scope['request']] = mount

    def observe_enumeration(self, mount, scope, *, deadline):
        if self.enumerations[scope['request']] != mount:
            raise StaleObservation('enumeration names another retained epoch')
        native, bridge = self._retained(mount, deadline)
        directories = {}
        # Each invocation starts a fresh retained scan; a previous Connected
        # row or old directory list never proves another share survived.
        for relative in ('', 'folder', 'empty'):
            entries = self.source.listing({'mount': native['handle'], 'relative_path': relative}, deadline)
            directories[relative] = sorted([[x['name'], x['kind']] for x in entries])
        self._retained(mount, deadline)
        return self._receipt(scope, directories=directories)

    def _read_local(self, name, deadline):
        value = self.source.program(READ_LOCAL, {'root': self.session.root,
            'root_identity': self.root_identity, 'name': name}, deadline)
        return base64.b64decode(value['bytes'], validate=True)

    def arm_projection(self, app, mount, scope, *, deadline):
        if app not in self.apps:
            raise StaleObservation('projection requires an owned ordinary client birth')
        # The fixture executor owns this input operation. Observation callbacks
        # only read its retained result and never start a nested UI operation.
        # Mark submission consumed before any input, including uncertain input.
        self.projections[scope['request']] = {'app': app, 'mount': mount, 'result': None}
        native, bridge = self._retained(mount, deadline)
        window = self.apps[app]
        self.owned_window(window, deadline=deadline)
        nonce = uuid.uuid4().hex
        name = 'namespace-' + nonce + '.json'
        path = self.session.root + '/' + name
        kind = 'smb' if mount.connection.uri == self.session.smb_uri else 'dav'
        payloads = {p: b for p, b in dataset(self.session.allocation, kind).items() if b is not None}
        request = {'allocation': nonce, 'bridge_root': bridge['actual_root'], 'mapped_root': mount.path,
                   'paths': list(payloads), 'absent': False, 'seconds': deadline.remaining}
        command = ('python3 -c ' + shlex.quote(NETWORK_NAMESPACE_PROBE) + ' ' + shlex.quote(json.dumps(request))
                   + ' > ' + shlex.quote(path + '.partial') + ' && mv -- ' + shlex.quote(path + '.partial')
                   + ' ' + shlex.quote(path))
        with operation_scope(deadline, guest=self.guest):
            self.bridge.submit_terminal(window, command, path, deadline=deadline)
        lines = self._read_local(name, deadline).decode('utf-8').splitlines()
        if len(lines) != 1:
            raise RuntimeError('the completed namespace command omitted its witness')
        reading = json.loads(lines[0])
        superblock = validate_namespace_probe(reading, allocation=nonce, bridge_root=bridge['actual_root'],
                                             mapped_root=mount.path, payloads=payloads)
        if self.witnesses and any(x != superblock for x in self.witnesses.values()):
            raise StaleObservation('old and new ordinary clients see different common FUSE superblocks')
        self.witnesses[app] = superblock
        self.owned_window(window, deadline=deadline)
        self._retained(mount, deadline)
        self.source.inherited_fuse(bridge, deadline)
        tree = {p: {'kind': 'file', 'hex': base64.b64decode(b, validate=True).hex()}
                for p, b in reading['payloads'].items()}
        tree.update({p: {'kind': 'directory'} for p in ('', 'folder', 'empty')})
        result = self._receipt(scope, tree=tree, bridge_complete=True, bridge_writable=True)
        self.projections[scope['request']]['result'] = result

    def observe_projection(self, app, mount, scope, *, deadline):
        state = self.projections[scope['request']]
        if (state['app'], state['mount']) != (app, mount):
            raise StaleObservation('the namespace command names another retained launch')
        return state['result']

    def arm_download(self, mount, window, selected, destination, directory_identity, scope, *, deadline):
        native, bridge = self._retained(mount, deadline)
        self.owned_window(window, deadline=deadline)
        baseline = self.source.snapshot(deadline)
        request = {'root': self.session.root, 'root_identity': self.root_identity,
                   'directory': destination, 'identity': directory_identity, 'allocation': scope['request']}
        owner = GuestProbeProcess(self.guest, None, HOLD_DOWNLOAD, (json.dumps(request),))
        self.processes.append(owner)
        owner.start(deadline=deadline)
        if owner.read(deadline=deadline) != {'held': directory_identity, 'allocation': scope['request']}:
            raise StaleObservation('the import destination fd has no exact held empty-directory identity')
        self.downloads[scope['request']] = {'owner': owner, 'window': window, 'identity': directory_identity,
            'destination': destination, 'source': {'mount': native['handle'], 'relative_path': selected},
            'known': {network_handle_key(x['handle']) for x in baseline['imports']}, 'result': None}

    def native_import(self, request, *, deadline):
        download = self.downloads[request]
        if download.get('native_import_dispatched'):
            raise RuntimeError('the native specimen Import cannot be replayed')
        download['native_import_dispatched'] = True
        destination = download['destination'] + '/' + PurePosixPath(download['source']['relative_path']).name
        value = self.source.program(IMPORT_FILE, {
            'object': download['source'], 'destination': destination,
            'identity': download['identity'], 'peer': self.source.peer}, deadline)
        reply = value.get('reply', {})
        imported = reply.get('import')
        if (value.get('peer') != self.source.peer or reply.get('failure') is not None
                or reply.get('snapshot', {}).get('service') != self.source.service
                or type(imported) is not dict
                or not same_value(imported.get('source'), download['source'])
                or imported.get('destination') != destination
                or network_handle_key(imported['handle']) in download['known']):
            raise RuntimeError('native specimen Import omitted its exact admitted operation')
        download['native_import'] = imported['handle']

    def observe_download(self, destination, directory_identity, scope, *, deadline):
        download = self.downloads[scope['request']]
        if (download['destination'], download['identity']) != (destination, directory_identity):
            raise StaleObservation('import evidence names another held directory')
        if download['result'] is not None:
            return download['result']
        snapshot = self._ready(deadline)
        if snapshot is None:
            return None
        output = destination + '/' + PurePosixPath(download['source']['relative_path']).name
        imported = selected_import(snapshot, download['source'], output, download['known'])
        if imported is None:
            return None
        if download.get('native_import') is not None:
            if not same_value(imported['handle'], download['native_import']):
                raise StaleObservation('the native specimen completed another Import')
        else:
            nodes = self._nodes(download['window'], deadline)
            if nodes is None:
                return None
            receipts = [decode_resource(n.get('value')) for n in nodes
                        if n.get('control_id') == 'transfer-import-receipt']
            if len(receipts) > 1:
                raise RuntimeError('the application published ambiguous last-import receipts')
            if not receipts or receipts[0] is None:
                return None
            receipt = receipts[0]
            if (receipt.namespace != 'transfer.import' or json.loads(receipt.identity) != imported
                    or receipt.incarnation != imported['handle']['service'] + ':' + str(imported['handle']['epoch'])):
                return None
        owner = download['owner']
        owner.acknowledge(deadline=deadline)
        value = owner.read(deadline=deadline)
        if (value.get('held') != directory_identity or value.get('allocation') != scope['request']
                or type(value.get('tree')) is not dict):
            raise StaleObservation('the native Import did not finish in its original held directory')
        tree = value['tree']
        node = tree.get(PurePosixPath(output).name)
        if (type(node) is not dict or node.get('kind') != 'file'
                or imported['bytes'] != len(bytes.fromhex(node['hex']))):
            raise RuntimeError('the complete destination bytes disagree with the native Import')
        owner.acknowledge(deadline=deadline)
        if owner.read(deadline=deadline) is not None:
            raise RuntimeError('the held destination reader omitted its terminal result')
        owner.acknowledge(deadline=deadline)
        owner.finish(deadline=deadline)
        owner.retire(deadline=deadline)
        result = self._receipt(scope, tree=tree, native_pull_complete=True)
        download['result'] = result
        return result

    def import_field(self, request, *, deadline):
        download = self.downloads[request]
        window = download['window']
        def sample():
            nodes = self._nodes(window, deadline)
            if nodes is None:
                return None
            fields = [n for n in nodes if n.get('control_id') == 'transfer-import-destination-field']
            confirms = [n for n in nodes if n.get('control_id') == 'transfer-import-confirm']
            if len(fields) > 1 or len(confirms) > 1:
                raise RuntimeError('the selected-object Import dialog is ambiguous')
            if not fields or not confirms:
                return None
            key = decode_resource(confirms[0].get('value'))
            source = download['source']
            if (key is None or key.namespace != 'transfer.object' or json.loads(key.identity) != source
                    or key.incarnation != source['mount']['service'] + ':' + str(source['mount']['epoch'])):
                raise StaleObservation('the Import dialog changed its exact selected ObjectRef')
            if fields[0]['role'] != 'text-field':
                raise RuntimeError('the Import destination is not an editable field')
            return self._resolve_node(window, fields[0], deadline)
        return self._wait(sample, deadline, 'the complete selected-object Import dialog and dynamic field label')

    def leave_panel(self, window, *, deadline):
        self.owned_window(window, deadline=deadline)
        # This is pointer placement, not modal dismissal. Network polling waits
        # while the pointer is inside its panel; never press or replay Connect.
        # The shared withdrawal goes where no window and no shell control is.
        from .interactive import _withdraw_pointer
        with operation_scope(deadline, guest=self.guest):
            _withdraw_pointer(self.guest)

    def forget(self, connection, *, deadline):
        view = self._view(connection, deadline)
        if view['native']['mount'] is not None:
            raise RuntimeError('an owned native lease must release before forgetting its bookmark')
        self._network(deadline, {'operation': 'forget', 'id': connection.location_id})
        if any(x['location']['id'] == connection.location_id for x in self._network(deadline)):
            raise RuntimeError('the policy did not forget the owned bookmark')
        del self.connections[connection]

    def closed_window(self, window, *, deadline):
        self.bridge.await_native_exit(window.instance, deadline)
        self.windows.remove(window)

    def restart_session(self, session, *, deadline):
        if self.connections or self.windows or self.apps:
            raise RuntimeError('a session restart cannot abandon live bookmarks or application births')
        with operation_scope(deadline, guest=self.guest):
            self.guest.ssh('sudo ' + TRUSTED_CONTROLLER_PATH + ' stop')
        self.started = self.displayed = False
        self._launch_session(deadline)

    def retire_dependents(self, *, deadline):
        # GuestScenarioBridge and the native lease tracker independently retire
        # ordinary application launches. Held local readers have separate units.
        pass

    def restore_resources(self, *, deadline):
        failures = []
        for index, owner in enumerate(self.processes):
            try:
                owner.retire(deadline=deadline.cap(deadline.remaining / (len(self.processes) - index + 1),
                                                   dilate=False), force=True)
            except Exception as error:
                failures.append(error)
        try:
            self.bridge.require_native_retired()
        except Exception as error:
            failures.append(error)
        try:
            if self.started:
                with operation_scope(deadline, guest=self.guest):
                    self.guest.ssh('sudo ' + TRUSTED_CONTROLLER_PATH + ' stop')
                self.started = False
        except Exception as error:
            failures.append(error)
        for reference in self.references:
            try:
                self.receivers.retire(reference)
            except Exception as error:
                failures.append(error)
        self.references.clear()
        if failures:
            for error in failures[1:]:
                failures[0].add_note('independent network product cleanup failed: ' + type(error).__name__)
            raise failures[0]

    def capture_failure(self, error, *, deadline):
        # Snapshots already contain fixed public prompts and no defaults or
        # answers; never retain a UI inventory or error text after secret input.
        value = self.source.diagnostic(deadline)
        try:
            bookmarks = {c.location_id for c in self.connections}
            value['network_policy'] = [v for v in self._network(deadline) if v['location']['id'] in bookmarks]
        except Exception as failure:
            value['network_policy_unavailable'] = type(failure).__name__
        atomic_file.write_text(self.guest.work / 'network-shares-native.json', json.dumps(value) + '\n')
