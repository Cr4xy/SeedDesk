"""Failure-only bounded holder observations; no resource ownership or control."""
import json
import shlex

from .guest_bus import registered_connection_program
from .operation import operation_scope
from .removable_mounts import for_guest, image_mount, usb_mount


def mounts():
    return (usb_mount(), image_mount())


READ_AUTOMOUNT_STATE = registered_connection_program() + r'''
import json, math, os, signal, sys, time
request = json.loads(sys.argv[1])
seconds = request['seconds']
if (type(seconds) not in (int, float) or not math.isfinite(seconds) or not 0 < seconds <= 5
        or type(request['pid']) is not int or request['pid'] <= 0):
    raise ValueError('invalid automatic-mount diagnostic scope')
expires = time.monotonic() + seconds
signal.signal(signal.SIGALRM, signal.SIG_DFL)
signal.setitimer(signal.ITIMER_REAL, seconds)
from gi.repository import Gio, GLib
def milliseconds():
    remaining = expires - time.monotonic()
    if remaining <= 0:
        raise TimeoutError('automatic-mount diagnostic expired')
    return max(1, math.ceil(remaining * 1000))
# A connection of its own, registered by a Hello within the allowance: the
# shared connection registers by GDBus's own Hello, under its 25-second default.
bus, _ = registered_connection(Gio.dbus_address_get_for_bus_sync(Gio.BusType.SYSTEM, None), milliseconds())
def call(destination, path, interface, member, arguments, result):
    return bus.call_sync(destination, path, interface, member, arguments,
        GLib.VariantType.new(result), Gio.DBusCallFlags.NONE, milliseconds(), None).unpack()
objects = call('org.freedesktop.UDisks2', '/org/freedesktop/UDisks2',
    'org.freedesktop.DBus.ObjectManager', 'GetManagedObjects', None, '(a{oa{sa{sv}}})')[0]
if len(objects) > 4096:
    raise ValueError('disk objects exceed the diagnostic bound')
blocks = []
def unpack(value):
    while isinstance(value, GLib.Variant):
        value = value.unpack()
    return value
for path, interfaces in objects.items():
    block = interfaces.get('org.freedesktop.UDisks2.Block')
    if block is None:
        continue
    def prop(name):
        return unpack(block.get(name))
    row = dict(path=path, hint_auto=prop('HintAuto'), label=prop('IdLabel'),
                       filesystem=prop('IdType'), usage=prop('IdUsage'),
                       filesystem_interface='org.freedesktop.UDisks2.Filesystem' in interfaces)
    if row['label'] == 'SEEDUSB':
        drive = objects.get(prop('Drive'), {}).get('org.freedesktop.UDisks2.Drive', {})
        row['drive'] = dict(connection_bus=unpack(drive.get('ConnectionBus')),
                            media_removable=unpack(drive.get('MediaRemovable')))
        configurations = prop('Configuration') or []
        row['configuration_kinds'] = [entry[0] for entry in configurations[:16]]
        row['fstab_noauto'] = any(entry[0] == 'fstab' and
            b'noauto' in bytes(unpack(entry[1].get('opts', []))).rstrip(b'\0').split(b',')
            for entry in configurations)
        try:
            number = prop('DeviceNumber')
            if type(number) is not int or number < 0:
                raise ValueError('disk device number is unavailable')
            with open('/run/udev/data/b%d:%d' % (os.major(number), os.minor(number)), 'rb') as stream:
                properties = stream.read(65537)
            if len(properties) > 65536:
                raise ValueError('udev device properties exceed the diagnostic bound')
            wanted = {'UDISKS_AUTO', 'UDISKS_SYSTEM', 'UDISKS_IGNORE', 'ID_BUS', 'ID_FS_USAGE'}
            row['udev'] = {key: value for line in properties.decode(errors='replace').splitlines()
                           if line.startswith('E:') and '=' in line
                           for key, value in [line[2:].split('=', 1)] if key in wanted}
        except (OSError, ValueError) as error:
            row['udev_unavailable'] = str(error)[:1024]
    blocks.append(row)
print(json.dumps(dict(blocks=blocks)))
'''


def read_automount_state(guest, pid, *, deadline):
    """Native policy facts, without a SeedDesk observer endpoint or ordering fence."""
    if type(pid) is not int or pid <= 0:
        raise ValueError('the device diagnostic has no retained service PID')
    with operation_scope(deadline, guest=guest):
        deadline.check('reading automatic-mount diagnostic state')
        request = dict(pid=pid, seconds=min(5, deadline.remaining))
        answer = guest.ssh('python3 -c ' + shlex.quote(READ_AUTOMOUNT_STATE) + ' ' +
                           shlex.quote(json.dumps(request)), check=False)
        deadline.check('accepting automatic-mount diagnostic state')
    if answer.returncode != 0:
        raise RuntimeError('automatic-mount diagnostic exited with status ' + str(answer.returncode)
                           + ': ' + getattr(answer, 'stderr', '')[-1024:])
    if len(answer.stdout.encode()) > 1024 * 1024:
        raise RuntimeError('automatic-mount diagnostic state exceeds its output bound')
    return json.loads(answer.stdout)


READ_HOLDERS = r'''
import json, math, signal, sys, time
request = json.loads(sys.argv[1])
seconds = request.get('seconds')
if type(seconds) not in (int, float) or not math.isfinite(seconds) or not 0 < seconds <= 5:
    raise ValueError('invalid inherited holder diagnostic allowance')
expires = time.monotonic() + seconds
signal.signal(signal.SIGALRM, signal.SIG_DFL)
signal.setitimer(signal.ITIMER_REAL, seconds)

import os, re, stat
mounts = ('/media/seedtest/SEEDUSB', '/media/seedtest/SEEDISO')
if (set(request) != {'allocation', 'mounts', 'seconds'}
        or type(request['allocation']) is not str
        or re.fullmatch('[0-9a-f]{32}', request['allocation']) is None
        or request['mounts'] != list(mounts)):
    raise ValueError('foreign holder diagnostic scope')
result = dict(allocation=request['allocation'], status='complete', mounts=list(mounts),
              processes=0, links=0, matches=[], mountinfo=[], reasons={})

def reason(name):
    result['status'] = 'partial'
    result['reasons'][name] = result['reasons'].get(name, 0) + 1

class CensusExpired(Exception):
    pass

def check():
    if time.monotonic() >= expires:
        raise CensusExpired()

def matching(path):
    return any(path == mount or path.startswith(mount + '/') for mount in mounts)

def read_file(directory, name, maximum):
    check()
    descriptor = os.open(name, os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW, dir_fd=directory)
    with os.fdopen(descriptor, 'rb') as stream:
        if not stat.S_ISREG(os.fstat(stream.fileno()).st_mode):
            raise ValueError('nonregular diagnostic fact')
        value = stream.read(maximum + 1)
    if len(value) > maximum:
        raise ValueError('oversized diagnostic fact')
    return value

def birth(directory):
    fields = read_file(directory, 'stat', 8192).rsplit(b')', 1)[1].split()
    value = int(fields[19])
    if value < 0:
        raise ValueError('invalid process birth')
    return value

def directory(parent, name):
    check()
    return os.open(name, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=parent)

class CensusLimit(Exception):
    pass

def inspect_link(parent, name, kind, candidates):
    check()
    if result['links'] == 8192:
        reason('link_limit')
        raise CensusLimit()
    result['links'] += 1
    target = os.readlink(name, dir_fd=parent)
    if matching(target):
        if len(target.encode('utf-8', 'replace')) > 2048:
            reason('target_limit')
        else:
            candidates.append((parent, name, kind, target))

def inspect_process(proc, name):
    pid = int(name)
    process = directory(proc, name)
    descriptors = None
    try:
        first = birth(process)
        command = read_file(process, 'comm', 256).decode('utf-8', 'replace').rstrip('\n')
        if len(command) > 128:
            reason('comm_limit')
        command = command[:128]
        try:
            namespace = os.stat('ns/mnt', dir_fd=process).st_ino
        except OSError:
            namespace = None
            reason('namespace_unavailable')
        candidates = []
        for name in ('cwd', 'root', 'exe'):
            try:
                inspect_link(process, name, name, candidates)
            except OSError:
                reason('link_unavailable')
        try:
            descriptors = directory(process, 'fd')
            with os.scandir(descriptors) as entries:
                count = 0
                for entry in entries:
                    check()
                    if not entry.name.isascii() or not entry.name.isdigit():
                        continue
                    if count == 256:
                        reason('descriptor_limit')
                        break
                    count += 1
                    try:
                        inspect_link(descriptors, entry.name, 'fd', candidates)
                    except OSError:
                        reason('link_unavailable')
        except OSError:
            reason('descriptors_unavailable')
        # Both the process directory and descriptor directory stay pinned.
        # Changed links are omitted; no published row grants signal authority.
        stable = []
        for parent, link, kind, target in candidates:
            check()
            try:
                if os.readlink(link, dir_fd=parent) != target:
                    reason('link_changed')
                    continue
            except OSError:
                reason('link_unavailable')
                continue
            stable.append(dict(kind=kind, descriptor=int(link) if kind == 'fd' else None,
                               target=target))
        if birth(process) != first:
            reason('process_changed')
            return
        for item in stable:
            if len(result['matches']) == 128:
                reason('match_limit')
                raise CensusLimit()
            item.update(pid=pid, start_ticks=first, comm=command, mount_namespace=namespace)
            result['matches'].append(item)
            # Reserve room for counts/reasons and the bounded mount summary.
            if len(json.dumps(result, ensure_ascii=True).encode()) > 60000:
                result['matches'].pop()
                reason('output_limit')
                raise CensusLimit()
    finally:
        if descriptors is not None:
            os.close(descriptors)
        os.close(process)

proc = None
try:
    check()
    proc = os.open('/proc', os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    current = directory(proc, str(os.getpid()))
    try:
        data = read_file(current, 'mountinfo', 1048576)
        for line in data.splitlines():
            check()
            fields = line.decode('utf-8', 'replace').split()
            if len(fields) < 10 or '-' not in fields:
                reason('mountinfo_unavailable')
                continue
            target = re.sub(r'\\([0-7]{3})', lambda match: chr(int(match.group(1), 8)), fields[4])
            if matching(target):
                if len(target) > 2048:
                    reason('mountinfo_limit')
                    continue
                if len(result['mountinfo']) == 16:
                    reason('mountinfo_limit')
                    break
                separator = fields.index('-')
                result['mountinfo'].append(dict(mount_id=int(fields[0]), parent_id=int(fields[1]),
                    device=fields[2][:32], target=target[:2048], filesystem=fields[separator + 1][:64]))
    except (OSError, ValueError, IndexError):
        reason('mountinfo_unavailable')
    finally:
        os.close(current)
    with os.scandir(proc) as entries:
        for entry in entries:
            check()
            if not entry.name.isascii() or not entry.name.isdigit():
                continue
            if result['processes'] == 1024:
                reason('process_limit')
                break
            result['processes'] += 1
            try:
                inspect_process(proc, entry.name)
            except (OSError, ValueError, IndexError):
                reason('process_unavailable')
except CensusLimit:
    pass
except CensusExpired:
    reason('deadline')
except OSError:
    reason('proc_unavailable')
finally:
    if proc is not None:
        os.close(proc)
if time.monotonic() >= expires and 'deadline' not in result['reasons']:
    reason('deadline')
encoded = json.dumps(result, ensure_ascii=True, separators=(',', ':'))
if len(encoded.encode()) > 65536:
    raise ValueError('holder diagnostic exceeded its output bound')
print(encoded)
'''


def read_holders(guest, allocation, *, deadline):
    """Return diagnostics only; failed/expired reads never mean no holders."""
    token = guest.observation_authority.capture()
    deadline.check('before holder diagnostic dispatch')
    request = dict(allocation=allocation, mounts=list(mounts()), seconds=min(5, deadline.remaining))
    with operation_scope(deadline, guest=guest):
        result = guest.ssh('python3 -c ' + shlex.quote(for_guest(READ_HOLDERS)) + ' '
                           + shlex.quote(json.dumps(request)), check=False)
    deadline.check('after holder diagnostic dispatch')
    token.check()
    if result.returncode != 0 or len(result.stdout.encode()) > 65536:
        raise RuntimeError('the bounded holder diagnostic was unavailable')
    value = json.loads(result.stdout)
    if (type(value) is not dict or set(value) != {'allocation', 'status', 'mounts', 'processes',
            'links', 'matches', 'mountinfo', 'reasons'} or value['allocation'] != allocation
            or value['mounts'] != list(mounts()) or value['status'] not in {'complete', 'partial'}
            or type(value['processes']) is not int or not 0 <= value['processes'] <= 1024
            or type(value['links']) is not int or not 0 <= value['links'] <= 8192
            or type(value['matches']) is not list or len(value['matches']) > 128
            or type(value['mountinfo']) is not list or len(value['mountinfo']) > 16
            or type(value['reasons']) is not dict or len(value['reasons']) > 32
            or any(type(name) is not str or len(name) > 64 or type(count) is not int or count <= 0
                   for name, count in value['reasons'].items())
            or (value['status'] == 'complete') != (not value['reasons'])):
        raise ValueError('the bounded holder diagnostic returned a malformed or foreign envelope')
    for row in value['matches']:
        if (type(row) is not dict or set(row) != {'kind', 'descriptor', 'target', 'pid',
                'start_ticks', 'comm', 'mount_namespace'}
                or row['kind'] not in {'cwd', 'root', 'exe', 'fd'}
                or (row['kind'] == 'fd' and (type(row['descriptor']) is not int or row['descriptor'] < 0))
                or (row['kind'] != 'fd' and row['descriptor'] is not None)
                or type(row['target']) is not str or len(row['target'].encode('utf-8', 'replace')) > 2048
                or not any(row['target'] == mount or row['target'].startswith(mount + '/') for mount in mounts())
                or type(row['pid']) is not int or row['pid'] <= 0
                or type(row['start_ticks']) is not int or row['start_ticks'] < 0
                or type(row['comm']) is not str or len(row['comm']) > 128
                or row['mount_namespace'] is not None and (
                    type(row['mount_namespace']) is not int or row['mount_namespace'] < 0)):
            raise ValueError('the holder diagnostic returned an unrelated or malformed process row')
    for row in value['mountinfo']:
        if (type(row) is not dict or set(row) != {'mount_id', 'parent_id', 'device', 'target', 'filesystem'}
                or any(type(row[name]) is not int or row[name] < 0 for name in ('mount_id', 'parent_id'))
                or any(type(row[name]) is not str or len(row[name]) > maximum
                       for name, maximum in (('device', 32), ('target', 2048), ('filesystem', 64)))
                or not any(row['target'] == mount or row['target'].startswith(mount + '/') for mount in mounts())):
            raise ValueError('the holder diagnostic returned an unrelated or malformed mount row')
    return value
