from __future__ import annotations

import json
import shlex
from copy import deepcopy

from .operation import operation_scope, StaleObservation
from .transfer_observations import complete, handle, listing_page, usb_address


READ_SERVICE = r'''
import errno, json, math, os, signal, socket, struct, sys
from pathlib import Path
request = json.loads(sys.argv[1])
seconds = request['seconds']
if type(seconds) not in (int, float) or not math.isfinite(seconds) or seconds <= 0:
    raise RuntimeError('invalid inherited transfer observation allowance')
signal.signal(signal.SIGALRM, signal.SIG_DFL)
signal.setitimer(signal.ITIMER_REAL, seconds)
command = request['command']
if (type(command) is not dict or command.get('operation') not in ('snapshot', 'enumerate')
        or set(command) != ({'operation'} if command['operation'] == 'snapshot' else {'operation', 'object', 'cursor'})):
    raise RuntimeError('this reader permits only finite native observations')
def birth(root):
    fields = (root / 'stat').read_text().rsplit(')', 1)[1].split()
    if len(fields) < 20 or fields[0] in ('Z', 'X', 'x'):
        raise RuntimeError('the authenticated transfer peer is not live')
    return int(fields[19])
def receive(stream, count):
    answer = bytearray()
    while len(answer) < count:
        data = stream.recv(count - len(answer))
        if not data:
            raise RuntimeError('the transfer observation ended before its complete reply')
        answer.extend(data)
    return answer
with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as stream:
    stream.settimeout(seconds)
    try:
        stream.connect('/run/user/%d/seeddesk-session-gvfs' % os.getuid())
    except OSError as error:
        if error.errno not in (errno.ENOENT, errno.ECONNREFUSED):
            raise
        print(json.dumps({'unavailable': error.errno}))
        sys.exit(0)
    pid, uid, gid = struct.unpack('3i', stream.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))
    if pid <= 0 or uid != os.getuid():
        raise RuntimeError('the transfer reader reached another account')
    root = Path('/proc') / str(pid)
    before = birth(root)
    body = json.dumps(command, separators=(',', ':')).encode()
    if len(body) > 1024 * 1024:
        raise RuntimeError('the transfer request exceeded its bound')
    stream.sendall(struct.pack('<I', len(body)) + body)
    count = struct.unpack('<I', receive(stream, 4))[0]
    if not 0 < count <= 1024 * 1024:
        raise RuntimeError('the transfer reply exceeded its bound')
    reply = json.loads(receive(stream, count))
    after = birth(root)
    if before != after:
        raise RuntimeError('the authenticated transfer peer was replaced')
    peer = {'pid': pid, 'start_ticks': before,
            'pid_namespace': (root / 'ns/pid').stat().st_ino}
print(json.dumps({'reply': reply, 'peer': peer}, separators=(',', ':')))
'''

READ_USB = r'''
import errno, json, math, os, signal, stat, sys
from pathlib import Path
request = json.loads(sys.argv[1])
seconds, serial = request['seconds'], request['serial']
if (type(seconds) not in (int, float) or not math.isfinite(seconds) or seconds <= 0
        or type(serial) is not str or not serial.startswith('st-') or len(serial) != 35
        or any(c not in '0123456789abcdef' for c in serial[3:])):
    raise RuntimeError('invalid finite USB observation allocation')
signal.signal(signal.SIGALRM, signal.SIG_DFL)
signal.setitimer(signal.ITIMER_REAL, seconds)
def text(path):
    with path.open('rb') as stream:
        value = stream.read(4097)
    if len(value) > 4096:
        raise RuntimeError('the USB attribute exceeded its finite bound')
    return value.decode('utf-8', 'strict').strip()
entries = list(Path('/sys/bus/usb/devices').iterdir())
if len(entries) > 512:
    raise RuntimeError('the USB inventory exceeded its finite bound')
found, complete = [], True
for entry in entries:
    try:
        current_serial = text(entry / 'serial')
    except FileNotFoundError:
        continue  # Interface entries and retired devices have no serial.
    if current_serial != serial:
        continue
    try:
        vendor, product = text(entry / 'idVendor'), text(entry / 'idProduct')
        bus, device = int(text(entry / 'busnum')), int(text(entry / 'devnum'))
        attributes = dict(line.split('=', 1) for line in text(entry / 'uevent').splitlines() if '=' in line)
        devname = attributes['DEVNAME']
        if (vendor, product) != ('46f4', '0004') or devname != 'bus/usb/%03d/%03d' % (bus, device):
            raise RuntimeError('the allocated serial names another USB model or kernel path')
        actual = entry.resolve(strict=True)
        before = entry.stat()
        node = Path('/dev') / devname
        permissions = False
        try:
            descriptor = os.open(node, os.O_RDWR | os.O_CLOEXEC | os.O_NOFOLLOW)
        except OSError as error:
            if error.errno not in (errno.EACCES, errno.ENOENT):
                raise
        else:
            try:
                held = os.fstat(descriptor)
                if not stat.S_ISCHR(held.st_mode):
                    raise RuntimeError('the kernel USB node is not a character device')
                permissions = True
            finally:
                os.close(descriptor)
        after = entry.stat()
        if (before.st_dev, before.st_ino) != (after.st_dev, after.st_ino) or text(entry / 'serial') != serial:
            raise RuntimeError('the allocated USB changed while observed')
        found.append({'serial': serial, 'usb': {'bus': bus, 'device': device},
                      'sysfs': str(actual), 'sysfs_identity': [before.st_dev, before.st_ino],
                      'node': str(node), 'permissions': permissions})
    except FileNotFoundError:
        # Removal is not immediate. A later complete scan establishes absence;
        # this inconsistent scan cannot publish a partial address as evidence.
        complete = False
if len(found) > 1:
    raise RuntimeError('the allocated MTP serial is ambiguous')
print(json.dumps({'device': found[0] if found else None, 'complete': complete}, separators=(',', ':')))
'''

READ_FUSE = r'''
import json, math, os, signal, stat, sys
from pathlib import Path
request = json.loads(sys.argv[1])
seconds, peer, owner = request['seconds'], request['peer'], request['owner']
if type(seconds) not in (int, float) or not math.isfinite(seconds) or seconds <= 0:
    raise RuntimeError('invalid inherited FUSE observation allowance')
signal.signal(signal.SIGALRM, signal.SIG_DFL)
signal.setitimer(signal.ITIMER_REAL, seconds)
def birth(root):
    fields = (root / 'stat').read_text().rsplit(')', 1)[1].split()
    if len(fields) < 20 or fields[0] in ('Z', 'X', 'x'):
        raise RuntimeError('the exact FUSE owner is not live')
    return int(fields[19])
service = Path('/proc') / str(peer['pid'])
if birth(service) != peer['start_ticks'] or (service / 'ns/pid').stat().st_ino != peer['pid_namespace']:
    raise RuntimeError('the original service namespace was replaced')
# Helper PIDs are published in the service's PID namespace, not SSH's.
helper = service / 'root/proc' / str(owner['pid'])
if birth(helper) != owner['start_ticks']:
    raise RuntimeError('the original FUSE helper birth was replaced')
with (helper / 'cmdline').open('rb') as stream:
    command = stream.read(8193)
if len(command) > 8192:
    raise RuntimeError('the FUSE argument evidence exceeded its bound')
argument = '/dev/fd/' + str(owner['descriptor'])
if owner['argument'] != argument or command.split(b'\0').count(argument.encode()) != 1:
    raise RuntimeError('the FUSE helper did not consume the published inherited descriptor argument')
held = (helper / 'fd' / str(owner['descriptor'])).stat()
# The helper may deliberately lack a reopenable /dev/fuse pathname. The
# disposable guest's kernel node independently identifies its device type.
fuse = Path('/dev/fuse').stat()
if (not stat.S_ISCHR(held.st_mode) or [held.st_dev, held.st_ino, held.st_rdev] !=
        [owner['device'], owner['inode'], owner['rdev']] or not stat.S_ISCHR(fuse.st_mode)
        or held.st_rdev != fuse.st_rdev):
    raise RuntimeError('the FUSE helper did not retain the published descriptor')
if birth(helper) != owner['start_ticks'] or birth(service) != peer['start_ticks']:
    raise RuntimeError('the FUSE owner changed while its descriptor was observed')
print(json.dumps({'peer': peer, 'owner': owner, 'inherited_descriptor': True}, separators=(',', ':')))
'''


class TransferSource:
    def __init__(self, guest):
        self.guest = guest
        self.token = guest.observation_authority.capture()
        self.service = self.peer = None
        self.revision = -1
        self._last_packet = None

    def program(self, source, request, deadline, *, privileged=False):
        self.token.check()
        with operation_scope(deadline, guest=self.guest):
            answer = self.guest.ssh(('sudo ' if privileged else '') + 'python3 -c ' + shlex.quote(source)
                                    + ' ' + shlex.quote(json.dumps(dict(request, seconds=deadline.remaining), separators=(',', ':'))))
        if len(answer.stdout.encode()) > 2 * 1024 * 1024:
            raise RuntimeError('the finite transfer observer exceeded its output bound')
        value = json.loads(answer.stdout)
        if type(value) is not dict:
            raise RuntimeError('the finite transfer observer returned no complete record')
        self.token.check()
        return value

    def call(self, command, deadline):
        value = self.program(READ_SERVICE, {'command': command}, deadline)
        if set(value) == {'unavailable'} and type(value['unavailable']) is int and value['unavailable'] in (2, 111):
            if self.service is None and command == {'operation': 'snapshot'}:
                return None
            raise StaleObservation('the already accepted native transfer endpoint disappeared')
        if set(value) != {'reply', 'peer'} or type(value['peer']) is not dict:
            raise RuntimeError('the native transfer observer has no authenticated peer')
        peer = value['peer']
        if (set(peer) != {'pid', 'start_ticks', 'pid_namespace'}
                or any(type(number) is not int or number <= 0 for number in peer.values())):
            raise RuntimeError('the native transfer observer has an incomplete peer birth')
        # Keep a bounded, authenticated packet for failure diagnostics before
        # terminal native evidence is rejected. This never supplies business
        # readiness or lets a failed observation become accepted state.
        self._last_packet = deepcopy(value)
        reply = value['reply']
        if (type(reply) is not dict or set(reply) != {'snapshot', 'failure', 'mount', 'enumeration', 'import'}
                or reply['failure'] is not None):
            raise RuntimeError('the native transfer service refused its observation')
        snapshot = reply['snapshot']
        if (type(snapshot) is not dict or set(snapshot) !=
                {'service', 'revision', 'readiness', 'bridge', 'devices', 'discovery', 'mounts', 'imports'}):
            raise RuntimeError('the native transfer service returned an incomplete snapshot')
        # Validate service UUID through the shared handle codec without
        # inventing a device or mount lifetime for it.
        handle({'service': snapshot['service'], 'id': snapshot['service'], 'epoch': 1})
        if self.service is None:
            self.service, self.peer = snapshot['service'], dict(peer)
        if snapshot['service'] != self.service or peer != self.peer:
            raise StaleObservation('the original transfer service was replaced')
        if (type(snapshot['revision']) is not int or snapshot['revision'] < self.revision
                or snapshot['revision'] >= 2**64):
            raise StaleObservation('the native transfer snapshot revision went backwards')
        self.revision = snapshot['revision']
        for key, maximum in (('devices', 128), ('mounts', 64), ('imports', 32)):
            entries = snapshot[key]
            if type(entries) is not list or len(entries) > maximum:
                raise RuntimeError('the native transfer snapshot exceeded its declared bound')
            identities = [handle(entry['handle'], service=self.service) for entry in entries]
            if len(set(identities)) != len(identities):
                raise RuntimeError('the native transfer snapshot repeats an attachment identity')
        readiness = snapshot['readiness']
        if readiness != {'state': 'ready'} and readiness != {'state': 'starting'}:
            failure = readiness.get('failure') if type(readiness) is dict else None
            message = failure.get('message') if type(failure) is dict else None
            detail = '' if type(message) is not str else ': ' + ' '.join(message[:512].split())
            raise RuntimeError('the native transfer service reported a terminal startup failure' + detail)
        if snapshot['discovery'] != {'state': 'partial', 'failure': None}:
            complete(snapshot['discovery'], subject='native device discovery')
        return reply

    def snapshot(self, deadline):
        reply = self.call({'operation': 'snapshot'}, deadline)
        return None if reply is None else reply['snapshot']

    def diagnostic(self, deadline):
        """Retain native Failed evidence without relaxing the strict observer."""
        try:
            packet = self.program(READ_SERVICE, {'command': {'operation': 'snapshot'}}, deadline)
        except Exception as error:
            if self._last_packet is None:
                raise
            return {'collection': 'retained', 'original_service': self.service,
                    'packet': self._last_packet, 'collection_error': type(error).__name__}
        return {'collection': 'current', 'original_service': self.service, 'packet': packet}

    def usb(self, serial, deadline):
        value = self.program(READ_USB, {'serial': serial}, deadline)
        if set(value) != {'device', 'complete'} or type(value['complete']) is not bool:
            raise RuntimeError('the kernel USB observer returned an incomplete inventory')
        result = value['device']
        if result is not None:
            if (type(result) is not dict or set(result) !=
                    {'serial', 'usb', 'sysfs', 'sysfs_identity', 'node', 'permissions'}
                    or result['serial'] != serial or type(result['permissions']) is not bool):
                raise RuntimeError('the kernel USB observer named another allocation')
            usb_address(result['usb'])
        return value

    def listing(self, object_ref, deadline):
        cursor, seen, entries = None, set(), []
        while True:
            deadline.check('the complete retained native MTP enumeration')
            reply = self.call({'operation': 'enumerate', 'object': object_ref, 'cursor': cursor}, deadline)
            page, cursor = listing_page(reply['enumeration'], object_ref=object_ref, cursor=cursor, seen=seen)
            entries.extend(page)
            seen.update(item['name'] for item in page)
            if cursor is None:
                return tuple(entries)

    def inherited_fuse(self, bridge, deadline):
        owner = bridge.get('owner') if type(bridge) is dict else None
        if (type(owner) is not dict or set(owner) !=
                {'pid', 'start_ticks', 'descriptor', 'device', 'inode', 'rdev', 'argument'}
                or any(type(owner[key]) is not int or owner[key] <= 0 for key in
                       ('pid', 'start_ticks', 'device', 'inode', 'rdev'))
                or type(owner['descriptor']) is not int or owner['descriptor'] < 0):
            raise RuntimeError('the shared bridge has no complete inherited FUSE owner')
        result = self.program(READ_FUSE, {'peer': self.peer, 'owner': owner}, deadline, privileged=True)
        if result != {'peer': self.peer, 'owner': owner, 'inherited_descriptor': True}:
            raise RuntimeError('the inherited FUSE observation names another owner')
