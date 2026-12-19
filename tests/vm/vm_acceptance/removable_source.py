from __future__ import annotations

from dataclasses import dataclass, field
from host_pressure import dilated
import json
import shlex

from .guest_bus import registered_connection_program
from .operation import ObservationToken, StaleObservation, operation_scope
from .removable_fixtures import MediaEffect, MediaRow
from .removable_mounts import for_guest, image_mount, usb_mount
from .resource_identity import ResourceKey
from .scheduling import DelayLane, sleep_for


READ_MEDIA = registered_connection_program() + r'''
import json, math, signal, sys, time
request = json.loads(sys.argv[1])
seconds = request.get('seconds')
# The longest existing media component is 60s; host pressure is capped at 16.
# This is a remote lifetime bound, not synchronization with the host clock.
if type(seconds) not in (int, float) or not math.isfinite(seconds) or not 0 < seconds <= 960:
    raise RuntimeError('invalid inherited media observation allowance')
expires = time.monotonic() + seconds
signal.signal(signal.SIGALRM, signal.SIG_DFL)
signal.setitimer(signal.ITIMER_REAL, seconds)

import hashlib, os, re, socket, stat, struct
from pathlib import Path
from gi.repository import Gio, GLib

def remaining():
    value = expires - time.monotonic()
    if value <= 0:
        raise TimeoutError('the complete media observation expired')
    return value

# Each step of one look (the device service's socket, the bus's Hello, UDisks'
# GetManagedObjects) waits at most a written 3 s, or what is left of the look.
# That is a pace, not a verdict: running out ends this program nonzero,
# MediaSource.read answers None (unknown, neither presence nor absence), and
# the host's wait looks again until its own operation ends. Only that
# operation's deadline fails the case.
def step_seconds():
    return min(3.0, remaining())

if (set(request) != {'allocation', 'root', 'serials', 'image_identity', 'seconds'}
        or re.fullmatch('[0-9a-f]{32}', request['allocation']) is None
        or request['root'] != '/home/seedtest/media-' + request['allocation']
        or not isinstance(request['serials'], list) or len(request['serials']) > 16
        or any(re.fullmatch('sd-[0-9a-f]{17}', serial) is None for serial in request['serials'])):
    raise RuntimeError('invalid finite media observation request')

def bounded_file(path, maximum):
    with open(path, 'rb') as stream:
        value = stream.read(maximum + 1)
    if len(value) > maximum:
        raise RuntimeError('media observation exceeded its finite bound')
    return value

def exact_receive(stream, count):
    answer = bytearray()
    while len(answer) < count:
        stream.settimeout(step_seconds())
        chunk = stream.recv(count - len(answer))
        if not chunk:
            raise RuntimeError('device service closed an incomplete observation')
        answer.extend(chunk)
    return bytes(answer)

with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as stream:
    stream.settimeout(step_seconds())
    stream.connect('/run/user/%d/seeddesk-removable-devices-v2' % os.getuid())
    peer = struct.unpack('3i', stream.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))
    if peer[0] <= 0 or peer[1] != os.getuid():
        raise RuntimeError('device observation reached another account')
    body = b'{"operation":"list"}'
    stream.settimeout(step_seconds())
    stream.sendall(struct.pack('<I', len(body)) + body)
    count = struct.unpack('<I', exact_receive(stream, 4))[0]
    if not 0 < count <= 4 * 1024 * 1024:
        raise RuntimeError('invalid device snapshot length')
    reply = json.loads(exact_receive(stream, count))
    if (type(reply) is not dict or set(reply) != {'snapshot', 'error', 'message', 'opened',
            'opened_image', 'plan', 'busy_volumes', 'next_holder_query', 'holders'}
            or reply['error'] is not None or reply['opened'] is not None or reply['plan'] is not None
            or reply['opened_image'] is not None or reply['holders'] is not None
            or type(reply['busy_volumes']) is not list or len(reply['busy_volumes']) > 1024
            or type(reply['next_holder_query']) is not int or not 0 < reply['next_holder_query'] < 2**64):
        raise RuntimeError('device service refused its observation')
    snapshot = reply['snapshot']

remaining()
# A connection of its own, registered by a Hello paced as each step is: the
# shared connection registers by GDBus's own Hello, under its 25-second default.
bus, _ = registered_connection(Gio.dbus_address_get_for_bus_sync(Gio.BusType.SYSTEM, None),
                               max(1, math.ceil(step_seconds() * 1000)))
objects = bus.call_sync('org.freedesktop.UDisks2', '/org/freedesktop/UDisks2',
    'org.freedesktop.DBus.ObjectManager', 'GetManagedObjects', None,
    GLib.VariantType.new('(a{oa{sa{sv}}})'), Gio.DBusCallFlags.NONE,
    max(1, math.ceil(step_seconds() * 1000)), None).unpack()[0]
remaining()
if len(objects) > 4096:
    raise RuntimeError('udisks objects exceeded the fixture observation bound')

def unwrap(value):
    while isinstance(value, GLib.Variant):
        value = value.unpack()
    return value

def prop(properties, name, default=None):
    return unwrap(properties.get(name, default))

def byte_path(value):
    value = unwrap(value)
    if not isinstance(value, (bytes, list, tuple)):
        raise RuntimeError('udisks did not publish a byte path')
    raw = bytes(value)
    if not raw.endswith(b'\0') or b'\0' in raw[:-1]:
        raise RuntimeError('udisks published an invalid byte path')
    return raw[:-1].decode('utf-8', 'strict')

drives, blocks = [], []
for path, interfaces in objects.items():
    if 'org.freedesktop.UDisks2.Drive' in interfaces:
        properties = interfaces['org.freedesktop.UDisks2.Drive']
        drives.append({'path': path, 'serial': prop(properties, 'Serial', ''),
                       'optical': prop(properties, 'Optical', False)})
    if 'org.freedesktop.UDisks2.Block' in interfaces:
        properties = interfaces['org.freedesktop.UDisks2.Block']
        item = {'path': path, 'device': byte_path(properties['Device']),
                'drive': prop(properties, 'Drive', '/'), 'uuid': prop(properties, 'IdUUID', ''),
                'label': prop(properties, 'IdLabel', ''), 'filesystem': prop(properties, 'IdType', ''),
                'size': prop(properties, 'Size', 0), 'read_only': prop(properties, 'ReadOnly', False),
                'partition': 'org.freedesktop.UDisks2.Partition' in interfaces}
        blocks.append(item)

disks = []
entries = list(Path('/sys/class/block').iterdir())
if len(entries) > 4096:
    raise RuntimeError('kernel block enumeration exceeded its finite bound')
for entry in entries:
    real = entry.resolve(strict=True)
    if (real / 'partition').exists():
        continue
    serial = None
    for parent in (real, *real.parents):
        if (parent / 'idVendor').exists() and (parent / 'idProduct').exists():
            serial = bounded_file(parent / 'serial', 256).decode('utf-8', 'strict').strip()
            break
    if serial not in request['serials']:
        continue
    number = bounded_file(real / 'dev', 64).decode('ascii').strip()
    if re.fullmatch('[0-9]+:[0-9]+', number) is None:
        raise RuntimeError('the allocated block device has no exact device number')
    major, minor = map(int, number.split(':'))
    path = '/dev/' + entry.name
    value = os.stat(path, follow_symlinks=False)
    if not stat.S_ISBLK(value.st_mode) or (os.major(value.st_rdev), os.minor(value.st_rdev)) != (major, minor):
        raise RuntimeError('the allocated block node changed during observation')
    disks.append({'serial': serial, 'device': path, 'major': major, 'minor': minor,
                  'inode': [value.st_dev, value.st_ino]})

def unescape(value):
    if re.search(r'\\(?![0-7]{3})', value):
        raise RuntimeError('invalid mountinfo escape')
    return re.sub(r'\\([0-7]{3})', lambda match: chr(int(match[1], 8)), value)

mounts = []
mount_body = bounded_file('/proc/self/mountinfo', 2 * 1024 * 1024)
for line in mount_body.decode('utf-8', 'strict').splitlines():
    before, after = line.split(' - ', 1)
    left, right = before.split(), after.split()
    if len(left) < 6 or len(right) != 3 or re.fullmatch('[0-9]+:[0-9]+', left[2]) is None:
        raise RuntimeError('incomplete mountinfo record')
    major, minor = map(int, left[2].split(':'))
    mounts.append({'identity': int(left[0]), 'major': major, 'minor': minor,
                   'target': unescape(left[4]), 'options': left[5].split(','),
                   'filesystem': right[0], 'source': unescape(right[1])})
if len(mounts) > 4096 or bounded_file('/proc/self/mountinfo', 2 * 1024 * 1024) != mount_body:
    raise RuntimeError('mount state changed during its complete observation')

notes = {}
for target in ('/media/seedtest/SEEDUSB', '/media/seedtest/SEEDISO'):
    mounted = [item for item in mounts if item['target'] == target]
    if len(mounted) > 1:
        raise RuntimeError('the fixture mount is shadowed or ambiguous')
    if not mounted:
        notes[target] = None
        continue
    parent = os.open(target, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        directory = os.fstat(parent)
        if (os.major(directory.st_dev), os.minor(directory.st_dev)) != (mounted[0]['major'], mounted[0]['minor']):
            raise RuntimeError('the fixture mount changed before content observation')
        try:
            descriptor = os.open('note', os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=parent)
        except FileNotFoundError:
            notes[target] = {'kind': 'missing'}
            continue
        try:
            before = os.fstat(descriptor)
            if not stat.S_ISREG(before.st_mode):
                raise RuntimeError('the fixture note is not a regular file')
            data = os.read(descriptor, 4097)
            after = os.fstat(descriptor)
            named = os.stat('note', dir_fd=parent, follow_symlinks=False)
            if (len(data) > 4096 or (before.st_dev, before.st_ino, before.st_size, before.st_mtime_ns)
                    != (after.st_dev, after.st_ino, after.st_size, after.st_mtime_ns)
                    or (named.st_dev, named.st_ino) != (before.st_dev, before.st_ino)):
                raise RuntimeError('the allocated content changed during observation')
            notes[target] = {'kind': 'file', 'identity': [before.st_dev, before.st_ino],
                             'data': data.decode('utf-8', 'strict')}
        finally:
            os.close(descriptor)
    finally:
        os.close(parent)

loops = []
for entry in entries:
    if not entry.name.startswith('loop'):
        continue
    backing = entry / 'loop' / 'backing_file'
    try:
        value = bounded_file(backing, 4096).decode('utf-8', 'strict').strip()
    except FileNotFoundError:
        # A loop block with no loop/backing_file is an explicit unused loop,
        # not a failed losetup query interpreted as an empty list.
        if not entry.exists():
            raise RuntimeError('loop enumeration changed during observation')
        continue
    loops.append({'device': '/dev/' + entry.name, 'backing': value})

image = None
if request['image_identity'] is not None:
    path = request['root'] + '/images/fixture.iso'
    descriptor = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK)
    try:
        before = os.fstat(descriptor)
        if not stat.S_ISREG(before.st_mode) or [before.st_dev, before.st_ino] != request['image_identity']:
            raise RuntimeError('the allocated image was replaced')
        digest = hashlib.sha256()
        count = 0
        while True:
            data = os.read(descriptor, 1024 * 1024)
            if not data:
                break
            count += len(data)
            if count > 16 * 1024 * 1024:
                raise RuntimeError('the tiny image exceeded its finite content bound')
            digest.update(data)
        after = os.fstat(descriptor)
        named = os.stat(path, follow_symlinks=False)
        if ((before.st_dev, before.st_ino, before.st_size, before.st_mtime_ns)
                != (after.st_dev, after.st_ino, after.st_size, after.st_mtime_ns)
                or (named.st_dev, named.st_ino) != (before.st_dev, before.st_ino)):
            raise RuntimeError('the allocated image changed during its observation')
        image = {'identity': [before.st_dev, before.st_ino], 'digest': digest.hexdigest(), 'size': count}
    finally:
        os.close(descriptor)
encoded = json.dumps({'schema': 1, 'peer': list(peer), 'snapshot': snapshot, 'drives': drives,
                  'blocks': blocks, 'disks': disks, 'mounts': mounts, 'loops': loops,
                  'notes': notes, 'image': image},
                 separators=(',', ':'))
remaining()
print(encoded)
'''


@dataclass
class MediaSource:
    guest: object
    session: object
    token: ObservationToken = field(init=False)
    service: str | None = None
    serials: list[str] = field(default_factory=list)
    image_identity: tuple[int, int] | None = None
    image_digest: str | None = None

    def __post_init__(self):
        self.token = self.guest.observation_authority.capture()

    def read(self, deadline):
        self.token.check()
        request = {'allocation': self.session.allocation,
                   'root': self.session.image_directory.rsplit('/', 1)[0],
                   'serials': self.serials,
                   'image_identity': list(self.image_identity) if self.image_identity is not None else None}
        with operation_scope(deadline, guest=self.guest) as observed_deadline:
            observed_deadline.check('dispatching the finite media observation')
            request['seconds'] = min(dilated(60), observed_deadline.remaining)
            answer = self.guest.ssh('python3 -c ' + shlex.quote(for_guest(READ_MEDIA)) + ' ' +
                                    shlex.quote(json.dumps(request, separators=(',', ':'))), check=False)
            observed_deadline.check('accepting the finite media observation')
            self.token.check()
        if answer.returncode != 0:
            # A changing kernel/bus snapshot or failed read is unknown. It
            # cannot supply either presence or complete absence to an oracle.
            return None
        if len(answer.stdout.encode()) > 8 * 1024 * 1024:
            raise RuntimeError('the finite media observation is too large')
        value = json.loads(answer.stdout)
        if (type(value) is not dict or set(value) != {'schema', 'peer', 'snapshot', 'drives', 'blocks',
                'disks', 'mounts', 'loops', 'notes', 'image'} or type(value['schema']) is not int or value['schema'] != 1):
            raise RuntimeError('the media source returned an unsupported observation')
        snapshot = value['snapshot']
        service = snapshot.get('service') if type(snapshot) is dict else None
        if (type(service) is not str or len(service) != 32 or service == '0' * 32
                or any(char not in '0123456789abcdef' for char in service)):
            raise RuntimeError('the device service did not identify its incarnation')
        if self.service is not None and service != self.service:
            raise StaleObservation('the retained device service was replaced')
        for name, bound in (('drives', 128), ('volumes', 1024), ('images', 32)):
            if type(snapshot.get(name)) is not list or len(snapshot[name]) > bound:
                raise RuntimeError('the device snapshot is incomplete')
        if type(snapshot.get('revision')) is not int or not 0 <= snapshot['revision'] < 2**64:
            raise RuntimeError('the device snapshot has no valid revision')
        for name in ('drives', 'volumes'):
            for row in snapshot[name]:
                self.attachment(row['attachment'], service)
                if name == 'volumes':
                    self.attachment(row['drive'], service)
        for name in ('drives', 'blocks', 'disks', 'mounts', 'loops'):
            if type(value[name]) is not list or len(value[name]) > 4096 or any(type(item) is not dict for item in value[name]):
                raise RuntimeError('the physical media observation is incomplete')
        self.validate(value)
        if snapshot.get('management') != {'management': 'available'}:
            # A service which cannot read/manage its backing graph does not
            # provide the disappearance acknowledgment required by replug.
            return None
        self.token.check()
        return value

    @staticmethod
    def validate(value):
        def string(item, *, empty=False):
            return (type(item) is str and (empty or bool(item)) and len(item.encode()) <= 4096
                    and not any(ord(char) < 32 or ord(char) == 127 for char in item))

        def integer(item):
            return type(item) is int and 0 <= item < 2**64

        def identity(item):
            return type(item) is list and len(item) == 2 and all(integer(part) for part in item)

        def nullable(item):
            return item is None or string(item, empty=True)

        def require(condition):
            if not condition:
                raise RuntimeError('the media source returned a malformed or incomplete fact')

        require(type(value['peer']) is list and len(value['peer']) == 3
                and all(integer(part) for part in value['peer']) and value['peer'][0] > 0)
        for name in ('drives', 'volumes'):
            records = value['snapshot'][name]
            hardware = [item['attachment']['hardware'] for item in records]
            require(len(set(hardware)) == len(hardware))
            for item in records:
                require(string(item.get('title')) and 'activity' in item and nullable(item['activity'])
                        and 'failure' in item and nullable(item['failure']))
                if name == 'drives':
                    require(all(type(item.get(key)) is bool for key in
                                ('ejectable', 'can_power_off', 'eligible'))
                            and 'image' in item and nullable(item['image']))
                else:
                    require(type(item.get('read_only')) is bool and type(item.get('eligible')) is bool
                            and string(item.get('state')) and 'filesystem' in item and nullable(item['filesystem'])
                            and 'mount_point' in item and nullable(item['mount_point']))
        paths = []
        for item in value['snapshot']['images']:
            require(type(item) is dict and set(item) == {'attachment', 'path', 'mount_point', 'failure', 'activity'}
                    and string(item['path']) and nullable(item['mount_point'])
                    and nullable(item['failure']) and nullable(item['activity']))
            if item['attachment'] is not None:
                MediaSource.attachment(item['attachment'], value['snapshot']['service'])
            paths.append(item['path'])
        require(len(set(paths)) == len(paths))
        for item in value['drives']:
            require(set(item) == {'path', 'serial', 'optical'} and string(item['path'])
                    and string(item['serial'], empty=True) and type(item['optical']) is bool)
        for item in value['blocks']:
            require(set(item) == {'path', 'device', 'drive', 'uuid', 'label', 'filesystem', 'size', 'read_only', 'partition'}
                    and all(string(item[key]) for key in ('path', 'device', 'drive'))
                    and all(string(item[key], empty=True) for key in ('uuid', 'label', 'filesystem'))
                    and integer(item['size']) and type(item['read_only']) is bool and type(item['partition']) is bool)
        for item in value['disks']:
            require(set(item) == {'serial', 'device', 'major', 'minor', 'inode'}
                    and string(item['serial']) and string(item['device'])
                    and integer(item['major']) and integer(item['minor']) and identity(item['inode']))
        for item in value['mounts']:
            require(set(item) == {'identity', 'major', 'minor', 'target', 'options', 'filesystem', 'source'}
                    and all(integer(item[key]) for key in ('identity', 'major', 'minor'))
                    and all(string(item[key]) for key in ('target', 'filesystem', 'source'))
                    and type(item['options']) is list and len(item['options']) <= 128
                    and all(string(option) for option in item['options']))
        for item in value['loops']:
            require(set(item) == {'device', 'backing'} and all(string(item[key]) for key in item))
        for name, key in (('drives', 'path'), ('blocks', 'path'), ('disks', 'device'), ('mounts', 'identity'), ('loops', 'device')):
            require(len({item[key] for item in value[name]}) == len(value[name]))
        require(type(value['notes']) is dict and set(value['notes']) ==
                {usb_mount(), image_mount()})
        for note in value['notes'].values():
            require(note is None or type(note) is dict)
            if note is not None:
                require(note == {'kind': 'missing'} or
                        (set(note) == {'kind', 'identity', 'data'} and note['kind'] == 'file'
                         and identity(note['identity']) and string(note['data'], empty=True)))
        image = value['image']
        require(image is None or (type(image) is dict and set(image) == {'identity', 'digest', 'size'}
                and identity(image['identity']) and integer(image['size'])
                and type(image['digest']) is str and len(image['digest']) == 64
                and all(char in '0123456789abcdef' for char in image['digest'])))

    @staticmethod
    def attachment(value, service):
        if (type(value) is not dict or set(value) != {'service', 'hardware', 'arrival'}
                or value['service'] != service or type(value['hardware']) is not str or not value['hardware']
                or len(value['hardware'].encode()) > 4096
                or any(ord(char) < 32 or ord(char) == 127 for char in value['hardware'])
                or type(value['arrival']) is not int or not 0 < value['arrival'] < 2**64):
            raise RuntimeError('the device attachment has no exact service lifetime')
        return value

    def bind(self, deadline):
        if self.service is not None:
            raise RuntimeError('a media service observation cannot be rebound')
        self.service = self.current(deadline)['snapshot']['service']

    def current(self, deadline):
        while True:
            deadline.check('the complete allocated media observation')
            value = self.read(deadline)
            if value is not None:
                return value
            sleep_for(.1, lane=DelayLane.OBSERVATION, deadline=deadline)

    @staticmethod
    def one(values, boundary):
        if len(values) > 1:
            raise RuntimeError(boundary + ' is ambiguous')
        return values[0] if values else None

    def usb(self, value, serial):
        if serial not in self.serials:
            raise StaleObservation('the USB serial was not allocated by this fixture')
        disk = self.one([item for item in value['disks'] if item.get('serial') == serial],
                        'the exact allocated kernel USB device')
        drive = self.one([item for item in value['drives'] if item.get('serial') == serial],
                         'the exact allocated UDisks drive')
        if disk is None or drive is None:
            return None
        path = drive.get('path')
        if type(path) is not str or not path.startswith('/org/freedesktop/UDisks2/drives/'):
            raise RuntimeError('the allocated USB drive has no exact UDisks identity')
        hardware = path.removeprefix('/org/freedesktop/UDisks2/')
        accepted = self.one([item for item in value['snapshot']['drives']
                            if item['attachment']['hardware'] == hardware], 'the accepted USB drive')
        block = self.one([item for item in value['blocks'] if item.get('device') == disk.get('device')],
                         'the allocated USB block object')
        if accepted is None or block is None:
            return None
        if (block.get('drive') != path or block.get('partition') is not False
                or type(block.get('size')) is not int or block['size'] != 96 * 1024 * 1024):
            raise RuntimeError('the allocated USB block does not belong to its complete physical medium')
        block_path = block.get('path')
        if type(block_path) is not str or not block_path.startswith('/org/freedesktop/UDisks2/block_devices/'):
            raise RuntimeError('the allocated USB block has no exact UDisks identity')
        uuid = block.get('uuid')
        if type(uuid) is not str:
            raise RuntimeError('the allocated USB block has no explicit filesystem identity')
        volume_key = hardware + ('/volume-' + uuid if uuid else '/' + block_path.rsplit('/', 1)[1])
        volume = self.one([item for item in value['snapshot']['volumes']
                           if item['attachment']['hardware'] == volume_key], 'the accepted USB filesystem')
        if volume is not None and volume['drive'] != accepted['attachment']:
            raise RuntimeError('the allocated USB filesystem belongs to another drive arrival')
        return {'kernel': disk, 'drive': accepted, 'block': block, 'volume': volume}

    def usb_gone(self, value, serial, attachment):
        self.attachment(attachment, self.service)
        if any(item.get('serial') == serial for item in value['disks'] + value['drives']):
            return False
        if any(item['attachment']['hardware'] == attachment['hardware']
               for item in value['snapshot']['drives']):
            return False
        if any(item['drive']['hardware'] == attachment['hardware']
               for item in value['snapshot']['volumes']):
            return False
        return not any(item.get('target') == usb_mount() for item in value['mounts'])

    def usb_mounted(self, value, serial, attachment):
        current = self.usb(value, serial)
        if current is None:
            return False
        if current['drive']['attachment'] != attachment:
            raise StaleObservation('the USB operation names another service arrival')
        volume, block, kernel = current['volume'], current['block'], current['kernel']
        if volume is None:
            return False
        mount = self.one([item for item in value['mounts'] if item['target'] == usb_mount()],
                         'the allocated USB mount')
        return (volume['mount_point'] == usb_mount() and volume['filesystem'] == 'vfat'
                and block['label'] == 'SEEDUSB' and block['filesystem'] == 'vfat'
                and mount is not None and mount['source'] == kernel['device']
                and (mount['major'], mount['minor']) == (kernel['major'], kernel['minor'])
                and mount['filesystem'] == 'vfat' and 'rw' in mount['options'])

    def image(self, value):
        path = self.session.image_path
        record = self.one([item for item in value['snapshot']['images'] if item['path'] == path],
                          'the allocated image record')
        if record is None or record['attachment'] is None:
            return None
        attachment = record['attachment']
        if attachment['hardware'] != 'image/' + path:
            raise RuntimeError('the allocated image record names another backing file')
        drive = self.one([item for item in value['snapshot']['drives'] if item['attachment'] == attachment],
                         'the exact allocated image drive')
        if drive is None:
            return None
        if drive['image'] != path:
            raise RuntimeError('the allocated image drive names another backing file')
        loop = self.one([item for item in value['loops'] if item['backing'] == path],
                        'the exact allocated image loop')
        if loop is None:
            return None
        block = self.one([item for item in value['blocks'] if item['device'] == loop['device']],
                         'the allocated image loop block')
        if block is None:
            return None
        return record, drive, loop, block

    def image_unchanged(self, value):
        if self.image_identity is None or self.image_digest is None:
            raise RuntimeError('the image has no allocation-time file identity and digest')
        image = value['image']
        if image is None:
            return False
        if tuple(image['identity']) != self.image_identity or image['digest'] != self.image_digest:
            raise RuntimeError('the owned image changed while it was mounted or closed')
        return True

    def matches(self, effect, value, *, serial=None, attachment=None):
        if value is None:
            return None
        if effect is MediaEffect.USB_MOUNTED:
            return self.usb_mounted(value, serial, attachment)
        if effect is MediaEffect.USB_GONE:
            return self.usb_gone(value, serial, attachment)
        if not self.image_unchanged(value):
            return False
        if effect is MediaEffect.IMAGE_GONE:
            return (not any(item['path'] == self.session.image_path for item in value['snapshot']['images'])
                    and not any(item['image'] == self.session.image_path for item in value['snapshot']['drives'])
                    and not any(item['backing'] == self.session.image_path for item in value['loops'])
                    and not any(item['target'] == image_mount() for item in value['mounts']))
        if effect is not MediaEffect.IMAGE_MOUNTED:
            raise TypeError('the finite media source has no such effect')
        image = self.image(value)
        if image is None:
            return False
        record, _, loop, block = image
        mount = self.one([item for item in value['mounts'] if item['target'] == image_mount()],
                         'the exact allocated image mount')
        note = value['notes'][image_mount()]
        return (record['mount_point'] == image_mount() and record['failure'] is None
                and record['activity'] is None and block['read_only'] is True
                and block['label'] == 'SEEDISO' and block['filesystem'] == 'iso9660'
                and mount is not None and mount['source'] == loop['device']
                and mount['filesystem'] == 'iso9660' and 'ro' in mount['options']
                and note is not None and note.get('kind') == 'file' and note['data'] == 'inside')

    def optical(self, value):
        block = self.one([item for item in value['blocks']
                          if item.get('label') == 'SEEDDESK' and item.get('filesystem') == 'iso9660'
                          and item.get('read_only') is True], 'the borrowed harness artifact disc')
        if block is None:
            return None
        drive = self.one([item for item in value['drives'] if item.get('path') == block.get('drive')
                         and item.get('optical') is True], 'the borrowed optical drive')
        if drive is None:
            return None
        hardware = drive['path'].removeprefix('/org/freedesktop/UDisks2/')
        parent = self.one([item for item in value['snapshot']['drives']
                          if item['attachment']['hardware'] == hardware], 'the accepted optical drive')
        if parent is None:
            return None
        volumes = [item for item in value['snapshot']['volumes']
                   if item['drive'] == parent['attachment'] and item.get('title') == 'SEEDDESK'
                   and item.get('read_only') is True and item.get('filesystem') == 'iso9660']
        volume = self.one(volumes, 'the accepted artifact filesystem')
        if volume is None or volume.get('mount_point') is None:
            return None
        mount = self.one([item for item in value['mounts'] if item.get('target') == volume['mount_point']
                         and item.get('source') == block['device']], 'the mounted artifact disc')
        if mount is None or 'ro' not in mount.get('options', ()):
            return None
        if parent.get('ejectable') is not True or parent.get('can_power_off') is not False:
            raise RuntimeError('the borrowed optical drive does not exercise its distinct removal capability')
        return parent, volume

    def row(self, value, namespace):
        attachment = self.attachment(value['attachment'], self.service)
        title = value.get('title')
        if type(title) is not str or not title or len(title) > 64:
            raise RuntimeError('the allocated device has no bounded displayed title')
        return MediaRow(ResourceKey(namespace, attachment['hardware'],
                                    attachment['service'] + ':' + str(attachment['arrival'])), title)
