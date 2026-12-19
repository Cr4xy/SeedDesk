from __future__ import annotations

import base64
from copy import deepcopy
from dataclasses import dataclass, replace
import json
from pathlib import PurePosixPath
import shlex
import uuid

import atomic_file
from .fixture_backend import await_value, raise_cleanup_failures, retire_receivers
from .guest_recipes import selected_guest_recipe
from .configuration import copy_installed_executable
from .interactive import semantic_ui_inventory
from .launch import generation_application_arguments, launch_command
from .operation import StaleObservation, operation_scope
from .resource_identity import decode_resource
from .transfer_emulator import PAYLOADS, TransferDeviceOwner
from .transfer_files import FILES
from .transfer_fixtures import TransferDevice, TransferEffect, TransferMount, TransferSession
from .transfer_observations import device_resource, fresh_replug, handle, usb_address, watch_receipt
from .transfer_probe import NAMESPACE_PROBE, validate_namespace_probe
from .transfer_source import TransferSource
from .ui_outcomes import ReceiverObservation, ReceiverRef, WindowRef
from .visual_constants import TRUSTED_CONTROLLER_PATH


@dataclass
class _Device:
    public: TransferDevice
    physical: object
    native: dict
    kernel: dict
    gone: bool = False


@dataclass
class _Mount:
    public: TransferMount
    device: _Device
    native: dict
    bridge: dict
    payloads: dict
    sample: dict


class GuestTransferFixtures:
    def __init__(self, guest, bridge, observations, receivers, ledger):
        self._guest, self._bridge, self._observations, self._receivers = guest, bridge, observations, receivers
        self._source = TransferSource(guest)
        self._devices = TransferDeviceOwner(guest, ledger)
        self._session = self._dataset = self._directories = None
        self._windows, self._terminals, self._attachments, self._mounts, self._references = [], [], [], [], []
        self._files, self._namespace_witnesses = {}, {}
        self._display = self._session_started = self._closed = self._retired = False
        self._reload = self._import = None
        self._measurements = []
        self._roots, self._connect_controls, self._disconnect_controls = {}, {}, {}
        self._operation_diagnostic = self._operation_kind = None

    def _wait(self, observe, deadline, label):
        started = deadline.clock.monotonic()
        result = await_value(deadline, label, observe, interval=0.25, check_after=False)
        self._measurements.append({'phase': label, 'seconds': deadline.clock.monotonic() - started})
        return result

    def _file_operation(self, operation, deadline, **arguments):
        request = {'operation': operation, 'allocation': self._session.allocation,
                   'home': selected_guest_recipe().home, **arguments}
        if operation != 'allocate':
            request['directories'] = self._directories
        return self._source.program(FILES, request, deadline)

    def _read_file(self, path, deadline):
        value = self._file_operation('read', deadline, path=path)
        if (set(value) != {'identity', 'bytes'} or type(value['identity']) is not list
                or len(value['identity']) != 2 or any(type(x) is not int or x < 0 for x in value['identity'])
                or type(value['bytes']) is not str or len(value['bytes']) > 90000):
            raise RuntimeError('the local transfer witness has no exact retained file identity')
        content = base64.b64decode(value['bytes'], validate=True)
        if path in self._files and self._files[path] != value['identity']:
            raise StaleObservation('an already observed transfer witness was replaced')
        self._files[path] = value['identity']
        return content

    def prepare(self, *, deadline):
        if self._session is not None:
            raise RuntimeError('the transfer session cannot be allocated twice')
        recipe, allocation = selected_guest_recipe(), uuid.uuid4().hex
        root = recipe.home + '/transfer-' + allocation
        self._session = TransferSession(allocation, root, root + '/imports/sample.bin')
        self._dataset = self._devices.allocate(deadline=deadline)
        directories = self._file_operation('allocate', deadline)
        if (set(directories) != {'root', 'imports'}
                or any(type(x) is not list or len(x) != 2 or any(type(n) is not int or n < 0 for n in x)
                       for x in directories.values())):
            raise RuntimeError('transfer setup did not retain its exact guest directories')
        self._directories = directories
        # Consume only the sibling-owned transfer facts, never expand the old
        # File Explorer package assertions or change USB node permissions.
        with operation_scope(deadline, guest=self._guest):
            for package in recipe.transfer_device_packages:
                self._guest.ssh(recipe.package_queries.installed(package))
            paths = tuple(path for values in recipe.transfer_device_artifacts.values() for path in values)
            check = "import os,json,sys; paths=json.loads(sys.argv[1]); assert all(os.path.isfile(p) for p in paths); print(len(paths))"
            self._guest.ssh('python3 -c ' + shlex.quote(check) + ' ' + shlex.quote(json.dumps(paths)))
            self._session_started = True  # Cleanup custody precedes launch.
            self._guest.ssh(launch_command('/opt/seeddesk/seeddeskctl', '/opt/seeddesk/seeddesk',
                                         '/opt/seeddesk/seeddesk-desktop', self._guest.application_ids))
            self._bridge.session_restarted()
        self._wait(lambda: self._ready_snapshot(deadline), deadline, 'the shared GVfs owner completing native discovery')
        return self._session

    def _ready_snapshot(self, deadline):
        value = self._source.snapshot(deadline)
        return value if value is not None and value['readiness'] == {'state': 'ready'} and value['discovery'] == {'state': 'complete'} else None

    def require_session(self, session):
        self._source.token.check()
        if type(session) is not TransferSession or session != self._session or self._retired:
            raise StaleObservation('this transfer session is not the original live allocation')

    def display_observed(self, session):
        self.require_session(session)
        if self._display:
            raise RuntimeError('the transfer display fence already completed')
        self._display = True

    def _window(self, window, deadline):
        self.require_session(self._session)
        if type(window) is not WindowRef or window not in self._windows:
            raise StaleObservation('the transfer operation names another native client')
        window.instance.check(self._guest)
        self._bridge.require_native(window.instance, deadline=deadline)
        return window.instance

    def owned_window(self, session, window, deadline):
        self.require_session(session)
        return self._window(window, deadline)

    def _inventory(self, window, deadline):
        instance = self._window(window, deadline)
        with operation_scope(deadline, guest=self._guest):
            inventory = semantic_ui_inventory(self._guest, within_seconds=deadline.remaining)
        sources = [source for source in inventory.get('sources', ())
                   if source.get('application_id') == instance.application and source.get('window') == instance.window]
        if len(sources) > 1:
            raise RuntimeError('the transfer window has duplicate providers')
        if not sources or sources[0].get('status') != 'complete':
            return None
        return sources[0]['nodes']

    def _control(self, window, identity, deadline):
        def observed():
            nodes = self._inventory(window, deadline)
            if nodes is None:
                return None
            found = [node for node in nodes if node.get('control_id') == identity]
            if len(found) > 1:
                raise RuntimeError('the transfer provider repeats a stable control identity')
            if not found:
                return None
            node = found[0]
            return self._observations.resolve_control(
                replace(window.instance.selector(node['role'], node['label']), control_id=identity), deadline=deadline)
        return self._wait(observed, deadline, 'the exact owned transfer control ' + identity)

    def explorer(self, session, *, deadline):
        self.require_session(session)
        if not self._display or self._attachments or sum(w.instance.application == 'file-explorer' for w in self._windows) >= 2:
            raise RuntimeError('both Explorer clients must be acquired before physical attach')
        with operation_scope(deadline, guest=self._guest):
            window = WindowRef(self._bridge.menu_entry('file explorer', 'file-explorer', True, deadline=deadline))
            self._bridge.require_native(window.instance, deadline=deadline)
        self._windows.append(window)
        self._wait(lambda: self._watch(window, deadline), deadline, 'the Explorer device observer accepting its initial watch')
        return window

    def _watch(self, window, deadline, snapshot=None):
        snapshot = self._ready_snapshot(deadline) if snapshot is None else snapshot
        if snapshot is None:
            return None
        nodes = self._inventory(window, deadline)
        if nodes is None:
            return None
        found = [node for node in nodes if node.get('control_id') == 'transfer-device-observer']
        if len(found) > 1:
            raise RuntimeError('the Explorer device observer is ambiguous')
        if not found:
            return None
        if found[0]['role'] != 'list-item':
            raise RuntimeError('the device observer has no declared provider role')
        revision = watch_receipt(found[0].get('value'), service=snapshot['service'],
                                 minimum_revision=snapshot['revision'])
        return nodes if revision is not None else None

    def terminal(self, session, *, deadline):
        self.require_session(session)
        if not self._display or len(self._terminals) >= 2:
            raise RuntimeError('the transfer fixture admits only its old and new ordinary terminal clients')
        if not self._terminals and self._attachments:
            raise RuntimeError('the original terminal must complete readiness before attach')
        with operation_scope(deadline, guest=self._guest):
            window = self._bridge.new_terminal(deadline)
            self._bridge.require_native(window.instance, deadline=deadline)
        self._windows.append(window)
        self._terminals.append(window)
        return window

    def root_control(self, window, *, deadline):
        control = self._control(window, 'file-explorer-window', deadline)
        self._roots[window] = control
        return control

    def _device(self, device, *, allow_gone=False):
        self.require_session(self._session)
        found = [record for record in self._attachments if record.public == device]
        if type(device) is not TransferDevice or len(found) != 1 or found[0].gone and not allow_gone:
            raise StaleObservation('this operation names another or ended MTP attachment')
        return found[0]

    def attach(self, session, *, deadline):
        self.require_session(session)
        explorers = [window for window in self._windows if window.instance.application == 'file-explorer']
        if len(explorers) != 2 or not self._terminals or not self._display:
            raise RuntimeError('MTP attach requires both registered Explorer clients and the ready old terminal')
        previous = self._attachments[-1] if self._attachments else None
        if previous is not None and (not previous.gone or not previous.physical.released):
            raise RuntimeError('MTP replug requires exact emulator, kernel and native retirement')
        for window in explorers:
            self._wait(lambda window=window: self._watch(window, deadline), deadline, 'both device watches before MTP attach')
        physical = self._devices.attach(self._dataset, deadline=deadline)
        def arrival():
            kernel = self._source.usb(self._dataset.serial, deadline)
            snapshot = self._ready_snapshot(deadline)
            if not kernel['complete'] or kernel['device'] is None or snapshot is None:
                return None
            kernel = kernel['device']
            found = [device for device in snapshot['devices'] if device.get('transport') == 'mtp'
                     and device.get('usb') == kernel['usb']]
            if len(found) > 1:
                raise RuntimeError('the allocated kernel MTP device has multiple native identities')
            if not found:
                return None
            if found[0].get('failure') is not None:
                raise RuntimeError('the allocated MTP device reported a terminal native failure')
            if not kernel['permissions']:
                return None
            if previous is not None:
                fresh_replug(previous.native['handle'], found[0]['handle'])
            return _Device(TransferDevice(session.allocation, physical.frontend), physical,
                           deepcopy(found[0]), deepcopy(kernel))
        record = self._wait(arrival, deadline, 'the exact QEMU serial, kernel path, shipped permission and fresh native arrival')
        self._attachments.append(record)
        return record.public

    def unplug(self, device, *, deadline):
        record = self._device(device)
        self._devices.detach(record.physical, deadline=deadline)
        def retired():
            kernel = self._source.usb(self._dataset.serial, deadline)
            snapshot = self._ready_snapshot(deadline)
            if not kernel['complete'] or kernel['device'] is not None or snapshot is None:
                return None
            if any(entry['handle'] == record.native['handle'] for entry in snapshot['devices']):
                return None
            if any(entry.get('device') == record.native['handle'] for entry in snapshot['mounts']):
                return None
            return True
        self._wait(retired, deadline, 'the exact unplugged USB and native logical mount disappearing')
        record.gone = True

    def row(self, window, device, action, *, deadline):
        record = self._device(device)
        if action not in {'open', 'connect', 'import', 'disconnect'}:
            raise ValueError('this fixture names only the frozen device actions')
        def observed():
            nodes = self._watch(window, deadline)
            if nodes is None:
                return None
            found = []
            for index, node in enumerate(nodes):
                if node.get('role') != 'list-item':
                    continue
                value = node.get('value')
                if type(value) is not dict or value.get('namespace') != 'transfer.device':
                    continue
                key = decode_resource(value)
                if key is None:
                    continue
                identity = json.loads(key.identity)
                if identity.get('handle') != record.native['handle']:
                    continue
                device_resource(value, expected_handle=record.native['handle'], expected_usb=record.kernel['usb'])
                found.append((index, node, key))
            if len(found) > 1:
                raise RuntimeError('the exact native MTP handle has duplicate Explorer rows')
            if not found:
                return None
            index, row, key = found[0]
            row_id = row.get('control_id')
            if type(row_id) is not str or not row_id.startswith('transfer-row-'):
                raise RuntimeError('the transfer row has no actual stable tree identity')
            children = [node for node in nodes if node.get('control_id') == row_id + '-' + action]
            if len(children) > 1:
                raise RuntimeError('the exact transfer action is ambiguous')
            if not children:
                return None
            child = children[0]
            return self._observations.resolve_resource_control(window, key, child['role'], child['label'], deadline=deadline)
        result = self._wait(observed, deadline, 'the actual resource row and its operation-specific ' + action + ' control')
        if action == 'disconnect':
            self._disconnect_controls[window] = result.control
        elif action == 'connect':
            self._connect_controls[window] = result.control
        return result

    def _mount_record(self, mount):
        found = [record for record in self._mounts if record.public == mount]
        if type(mount) is not TransferMount or len(found) != 1:
            raise StaleObservation('the transfer operation names another logical mount')
        return found[0]

    def _mounted(self, record, snapshot):
        matches = [entry for entry in snapshot['mounts'] if entry.get('device') == record.native['handle']]
        if len(matches) > 1:
            raise RuntimeError('the allocated device has ambiguous logical mount identities')
        if not matches:
            return None
        mount = matches[0]
        if mount.get('readiness') == {'state': 'starting'}:
            return None
        if mount.get('readiness') != {'state': 'ready'}:
            raise RuntimeError('the exact native MTP mount failed')
        bridge = snapshot['bridge']
        if (type(bridge) is not dict or bridge.get('read_only') is not False
                or type(bridge.get('identity')) is not int or bridge['identity'] <= 0
                or type(mount.get('actual_root')) is not str or not mount['actual_root'].startswith('/')
                or type(bridge.get('actual_root')) is not str):
            raise RuntimeError('the ready MTP mount has no confirmed writable mapped root')
        PurePosixPath(mount['actual_root']).relative_to(bridge['actual_root'])
        return mount, bridge

    def mounted(self, device, *, deadline):
        record = self._device(device)
        def current():
            snapshot = self._ready_snapshot(deadline)
            return None if snapshot is None else self._mounted(record, snapshot)
        native, bridge = self._wait(current, deadline, 'the exact logical mount completing its projection')
        self._source.inherited_fuse(bridge, deadline)
        root = {'mount': native['handle'], 'relative_path': ''}
        entries = self._source.listing(root, deadline)
        prefix = ''
        if {entry['name'] for entry in entries} != {'sample.bin', 'DCIM'}:
            if len(entries) != 1 or entries[0]['kind'] != 'directory':
                raise AssertionError('the native MTP root did not contain the complete synthetic storage')
            prefix = entries[0]['name'] + '/'
            entries = self._source.listing(dict(root, relative_path=prefix[:-1]), deadline)
        if ({entry['name']: entry['kind'] for entry in entries} != {'sample.bin': 'file', 'DCIM': 'directory'}):
            raise AssertionError('native MTP enumeration lost or added synthetic dataset entries')
        photos = self._source.listing(dict(root, relative_path=prefix + 'DCIM'), deadline)
        if {entry['name']: entry['kind'] for entry in photos} != {'photo.bin': 'file'}:
            raise AssertionError('native MTP enumeration did not complete the synthetic camera folder')
        payloads = {prefix + name: data for name, data in PAYLOADS}
        sample = dict(root, relative_path=prefix + 'sample.bin')
        public = TransferMount(self._session.allocation, uuid.uuid4().hex, native['actual_root'],
                               str(PurePosixPath(native['actual_root']) / prefix), 'sample.bin')
        mounted = _Mount(public, record, deepcopy(native), deepcopy(bridge), payloads, sample)
        self._mounts.append(mounted)
        if len(self._mounts) > 1:
            if bridge != self._mounts[0].bridge:
                raise AssertionError('physical replug replaced the shared aggregate bridge')
            if native['handle'] == self._mounts[-2].native['handle']:
                raise StaleObservation('physical replug reused the retired full logical mount handle')
        self._devices.verify_source(self._dataset, deadline=deadline)
        return public

    def effect(self, subject, kind, *, deadline):
        self.require_session(self._session)
        if type(kind) is not TransferEffect:
            raise TypeError('the effect must name an approved transfer outcome')
        record = self._device(subject) if kind is TransferEffect.MOUNTED else self._mount_record(subject)
        if kind in {TransferEffect.MOUNTED, TransferEffect.DISCONNECTED}:
            window = self._windows[0]
            controls = self._connect_controls if kind is TransferEffect.MOUNTED else self._disconnect_controls
            self._operation_kind = kind
            self._operation_diagnostic = self._observations._capture_operation(
                window, self._roots[window], controls[window],
                control_ids=('browser-status-message',),
                resource_namespaces=('transfer.observer', 'transfer.device'))
        if kind is TransferEffect.IMPORTED:
            if self._import is not None:
                raise RuntimeError('this import completion baseline cannot be recreated')
            baseline = self._source.snapshot(deadline)
            self._import = {'source': deepcopy(record.sample), 'known': {handle(x['handle']) for x in baseline['imports']},
                            'record': None}
        nonce = uuid.uuid4().hex
        ref = ReceiverRef('transfer-devices', self._session.allocation + ':' + nonce, nonce,
                          'transfer-devices-v1', self._source.token)
        def read(bound):
            snapshot = self._ready_snapshot(bound)
            if snapshot is None:
                return None
            if kind is TransferEffect.MOUNTED:
                matches = self._mounted(record, snapshot) is not None
            elif kind is TransferEffect.DISCONNECTED:
                matches = not any(x['handle'] == record.native['handle'] for x in snapshot['mounts'])
                if snapshot['bridge'] != record.bridge:
                    raise AssertionError('logical Disconnect changed the shared aggregate bridge')
                if matches:
                    self._source.inherited_fuse(record.bridge, bound)
            else:
                matches = self._imported(record, snapshot, bound)
            return ReceiverObservation(ref, snapshot['revision'], {'matches': matches})
        self._receivers.register(ref, read)
        self._references.append(ref)
        return ref

    def _imported(self, mount, snapshot, deadline):
        found = [entry for entry in snapshot['imports'] if entry.get('source') == mount.sample
                 and entry.get('destination') == self._session.destination
                 and handle(entry['handle']) not in self._import['known']]
        if len(found) > 1:
            raise RuntimeError('the selected sample has ambiguous new native imports')
        if not found:
            return False
        entry = found[0]
        if entry.get('state') in ({'state': 'running'}, {'state': 'cancelling'}, {'state': 'finishing'}):
            return False
        if entry.get('state') != {'state': 'complete'} or entry.get('published') is not True:
            raise RuntimeError('the new native import did not complete its local publication')
        original = dict(PAYLOADS)['sample.bin']
        if entry.get('bytes') != len(original) or self._read_file('imports/sample.bin', deadline) != original:
            raise AssertionError('the native local import differs from the independent original bytes')
        self._devices.verify_source(self._dataset, deadline=deadline)
        self._import['record'] = deepcopy(entry)
        return True

    def import_control(self, window, mount, *, deadline):
        record = self._mount_record(mount)
        return self.row(window, record.device.public, 'import', deadline=deadline)

    def import_field(self, window, mount, *, deadline):
        self._mount_record(mount)
        control = self._control(window, 'transfer-import-destination-field', deadline)
        # Retain the ordinary executor's samples through focus/selection/input
        # too. The earlier Connect capture has already finished by this point.
        self._operation_kind = TransferEffect.IMPORTED
        self._operation_diagnostic = self._observations._capture_operation(
            window, self._roots[window], control,
            control_ids=('transfer-import-destination-field', 'transfer-import-confirm',
                         'browser-status-message'))
        return control

    def import_confirm(self, window, mount, *, deadline):
        record = self._mount_record(mount)
        def observed():
            nodes = self._inventory(window, deadline)
            if nodes is None:
                return None
            found = [node for node in nodes if node.get('control_id') == 'transfer-import-confirm']
            if len(found) > 1:
                raise RuntimeError('the selected-object import confirmation is ambiguous')
            if not found:
                return None
            node = found[0]
            key = decode_resource(node.get('value'))
            if key is None:
                return None
            if key.namespace != 'transfer.object' or json.loads(key.identity) != record.sample:
                raise StaleObservation('the Import confirmation changed its selected native object')
            # The confirm is itself a resource row; bind its observed control
            # and ResourceIdentity to the same node, without inventing a child.
            control = self._control(window, 'transfer-import-confirm', deadline)
            from .resource_observations import ResourceControl
            return ResourceControl(control, control, key)
        return self._wait(observed, deadline, 'the original selected ObjectRef on the Import confirmation')

    def import_receipt(self, window, mount, *, deadline):
        self._mount_record(mount)
        if self._import is None or self._import['record'] is None:
            raise RuntimeError('the native import has no observed new terminal receipt')
        def observed():
            nodes = self._inventory(window, deadline)
            if nodes is None:
                return None
            found = [node for node in nodes if node.get('control_id') == 'transfer-import-receipt']
            if len(found) > 1:
                raise RuntimeError('the App retained multiple last-import receipts')
            if not found:
                return None
            key = decode_resource(found[0].get('value'))
            if key is None:
                return None
            if key.namespace != 'transfer.import' or json.loads(key.identity) != self._import['record']:
                raise StaleObservation('the App last-import receipt is stale or foreign')
            return True
        self._wait(observed, deadline, 'the App accepting the exact newly published native import receipt')

    def probe(self, terminal, mount, *, absent=False, deadline):
        record = self._mount_record(mount)
        self._window(terminal, deadline)
        if terminal not in self._terminals:
            raise RuntimeError('path reads must execute inside an owned ordinary terminal')
        nonce = uuid.uuid4().hex
        marker = self._session.root + '/probe-' + nonce + '.json'
        request = {'allocation': nonce, 'bridge_root': record.bridge['actual_root'], 'mapped_root': mount.root,
                   'paths': [] if absent else list(record.payloads), 'absent': absent, 'seconds': deadline.remaining}
        command = ('python3 -c ' + shlex.quote(NAMESPACE_PROBE) + ' ' + shlex.quote(json.dumps(request))
                   + ' > ' + shlex.quote(marker + '.partial') + ' && mv -- '
                   + shlex.quote(marker + '.partial') + ' ' + shlex.quote(marker))
        with operation_scope(deadline, guest=self._guest):
            self._bridge.submit_terminal(terminal, command, marker, deadline=deadline)
        value = json.loads(self._read_file('probe-' + nonce + '.json', deadline))
        identity = validate_namespace_probe(value, allocation=nonce, bridge_root=record.bridge['actual_root'],
                                            mapped_root=mount.root, payloads={} if absent else record.payloads,
                                            expect_absence=absent)
        previous = self._namespace_witnesses.get(terminal)
        if previous is not None and identity != previous:
            raise AssertionError('the ordinary client no longer sees its original common bridge')
        self._namespace_witnesses[terminal] = identity
        if any(other != identity for other in self._namespace_witnesses.values()):
            raise AssertionError('old and new ordinary clients do not see the same FUSE superblock')
        if absent:
            snapshot = self._source.snapshot(deadline)
            if snapshot is None or snapshot['bridge'] != record.bridge:
                raise StaleObservation('the exact common bridge changed during logical Disconnect reconciliation')
            if any(entry['handle'] == record.native['handle'] for entry in snapshot['mounts']):
                raise StaleObservation('the retired logical mount returned during Disconnect reconciliation')
            self._source.inherited_fuse(record.bridge, deadline)
        self._devices.verify_source(self._dataset, deadline=deadline)

    def prepare_reload(self, session, deadline):
        self.require_session(session)
        if self._reload is not None:
            raise RuntimeError('the approved reload cannot be staged twice')
        path = session.root + '/reload'
        with operation_scope(deadline, guest=self._guest):
            arguments = generation_application_arguments('/opt/seeddesk/seeddesk-desktop', self._guest.application_ids)
            self._guest.ssh(copy_installed_executable('/opt/seeddesk/seeddesk-desktop', path) + ' && '
                'printf transfer-reload >> ' + shlex.quote(path) + ' && '  # atomic-write: exempt staged only after this finite append completes
                '/opt/seeddesk/seeddeskctl stage --desktop ' + shlex.quote(path) + ' --renderer /opt/seeddesk/seeddesk-renderer ' + arguments)
        value = self._file_operation('stat', deadline, path='reload')
        if (set(value) != {'identity'} or type(value['identity']) is not list or len(value['identity']) != 2
                or any(type(x) is not int or x < 0 for x in value['identity'])):
            raise RuntimeError('the reload executable has no retained inode identity')
        self._files['reload'] = value['identity']
        self._reload = path

    def assert_retained(self, mount, deadline):
        record = self._mount_record(mount)
        def observed():
            snapshot = self._ready_snapshot(deadline)
            if snapshot is None:
                return None
            current = self._mounted(record.device, snapshot)
            if current is None:
                return None
            if current != (record.native, record.bridge):
                raise StaleObservation('reload replaced the retained native service/mount/bridge')
            for window in self._windows:
                if window.instance.application == 'file-explorer' and self._watch(window, deadline, snapshot) is None:
                    return None
            return True
        self._wait(observed, deadline, 'the original logical mount and both registered clients surviving reload')
        self._source.inherited_fuse(record.bridge, deadline)

    def close(self, session, *, deadline):
        self.require_session(session)
        self._devices.verify_source(self._dataset, deadline=deadline)
        self._devices.close(deadline=deadline)
        atomic_file.write_text(self._guest.work / 'transfer-measurements.json',
                               json.dumps({'measurements': self._measurements,
                                           'comparison': 'descriptive; no timing thresholds'}, indent=2) + '\n')
        self._closed = True

    def retire_dependents(self, *, deadline):
        self._devices.retire(deadline=deadline)

    def restore_resources(self, *, deadline):
        self._observations._retire_capture()
        failures = []
        ended = False
        try:
            self._bridge.require_native_retired()
            ended = True
        except Exception as error:
            failures.append(error)
        try:
            if self._session_started:
                with operation_scope(deadline, guest=self._guest):
                    self._guest.ssh('sudo ' + TRUSTED_CONTROLLER_PATH + ' stop')
                self._session_started = False
        except Exception as error:
            failures.append(error)
        try:
            if self._session is not None and ended and not self._session_started:
                if self._directories is None:
                    raise RuntimeError('partial transfer setup retained no directory identities; Guest teardown owns it')
                if self._file_operation('retire', deadline, files=self._files) != {'retired': self._session.allocation}:
                    raise RuntimeError('transfer file retirement returned another allocation')
        except Exception as error:
            failures.append(error)
        retire_receivers(self._receivers, self._references, failures, clear=False)
        raise_cleanup_failures(failures, note_prefix='another independent transfer retirement failed: ')
        self._retired = True

    def capture_failure(self, error, *, deadline):
        if self._operation_diagnostic is not None:
            try:
                operation = {TransferEffect.MOUNTED: 'connect',
                             TransferEffect.IMPORTED: 'import',
                             TransferEffect.DISCONNECTED: 'disconnect'}[self._operation_kind]
                atomic_file.write_text(self._guest.work / ('transfer-failure-' + operation + '-ui.json'),
                                       json.dumps({'operation': operation, **self._operation_diagnostic.snapshot()},
                                                  ensure_ascii=True, separators=(',', ':')) + '\n')
            except Exception as unavailable:
                error.add_note('transfer operation UI evidence unavailable: ' + type(unavailable).__name__)
        for label, read in (('native', lambda: self._source.diagnostic(deadline)),
                            ('usb', lambda: self._source.usb(self._dataset.serial, deadline))):
            try:
                value = read()
                atomic_file.write_text(self._guest.work / ('transfer-failure-' + label + '.json'),
                                       json.dumps(value, indent=2) + '\n')
            except Exception as unavailable:
                error.add_note('transfer ' + label + ' failure evidence unavailable: ' + type(unavailable).__name__)
