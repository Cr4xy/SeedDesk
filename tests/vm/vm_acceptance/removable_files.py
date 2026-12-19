from . import file_ops_probe

ALLOCATE = r'''
import json, os, re, sys
allocation = sys.argv[1]
if re.fullmatch('[0-9a-f]{32}', allocation) is None:
    raise RuntimeError('invalid media allocation')
root = '/home/seedtest/media-' + allocation
os.mkdir(root, 0o700)
parents = {}
for name, path in [('root', root), ('images', root + '/images'), ('contents', root + '/contents')]:
    if name != 'root':
        os.mkdir(path, 0o700)
    value = os.stat(path, follow_symlinks=False)
    parents[name] = [value.st_dev, value.st_ino]
print(json.dumps({'directories': parents, 'uid': os.getuid(), 'gid': os.getgid()}))
'''


FORMAT = r'''
import json, math, os, pwd, re, shutil, socket, stat, struct, subprocess, sys, time
from pathlib import Path
request = json.loads(sys.argv[1])
if set(request) != {'serial', 'kernel', 'attachment', 'uid', 'gid', 'seconds'}:
    raise RuntimeError('invalid finite disk-format request')
account = pwd.getpwnam('seedtest')
if (os.getuid() != 0 or request['uid'] != account.pw_uid or request['gid'] != account.pw_gid
        or re.fullmatch('sd-[0-9a-f]{17}', request['serial']) is None
        or type(request['seconds']) not in (int, float) or not math.isfinite(request['seconds'])
        or not 0 < request['seconds']):
    raise RuntimeError('the disk-format request has no owned desktop account')
expires = time.monotonic() + request['seconds']
expected = request['kernel']
path = expected['device']
if re.fullmatch('/dev/[A-Za-z0-9]+', path) is None:
    raise RuntimeError('the allocated block path is not a kernel device node')
# No exclusive claim here: the formatter probes the device with its own exclusive
# open and refuses a device another opener holds that way. The identity checks
# around the retained descriptor are what bind mkfs to the admitted block.
descriptor = os.open(path, os.O_RDWR | os.O_NOFOLLOW | os.O_NONBLOCK)
try:
    held = os.fstat(descriptor)
    if (not stat.S_ISBLK(held.st_mode) or [held.st_dev, held.st_ino] != expected['inode']
            or (os.major(held.st_rdev), os.minor(held.st_rdev)) != (expected['major'], expected['minor'])):
        raise RuntimeError('the allocated block node changed before formatting')
    # Open the exact block first. A later path or device-number replacement
    # cannot redirect mkfs through the inherited descriptor to a successor.
    real = Path('/sys/dev/block/' + str(expected['major']) + ':' + str(expected['minor'])).resolve(strict=True)
    serial = None
    for parent in (real, *real.parents):
        if (parent / 'idVendor').exists() and (parent / 'idProduct').exists():
            serial = (parent / 'serial').read_text().strip()
            break
    if serial != request['serial'] or (real / 'partition').exists():
        raise RuntimeError('the retained block is not the allocated whole USB medium')
    def socket_budget(stream):
        remaining = expires - time.monotonic()
        if remaining <= 0:
            raise RuntimeError('the format admission deadline expired')
        stream.settimeout(remaining)
    def receive(stream, count):
        output = bytearray()
        while len(output) < count:
            socket_budget(stream)
            chunk = stream.recv(count - len(output))
            if not chunk:
                raise RuntimeError('the service closed before the format admission check')
            output.extend(chunk)
        return bytes(output)
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as stream:
        socket_budget(stream)
        # The service admits only its own account and drops any other peer
        # unread, so the precondition asks as that account, exactly as the
        # desktop's own clients do. The kernel records the peer identity at
        # connect; the admitted block stays open and mkfs still runs as root.
        os.setegid(account.pw_gid)
        os.seteuid(account.pw_uid)
        try:
            stream.connect('/run/user/%d/seeddesk-removable-devices-v2' % account.pw_uid)
        finally:
            os.seteuid(0)
            os.setegid(0)
        peer = struct.unpack('3i', stream.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))
        if peer[0] <= 0 or peer[1] != account.pw_uid:
            raise RuntimeError('the formatting precondition reached another service account')
        body = b'{"operation":"list"}'
        socket_budget(stream)
        stream.sendall(struct.pack('<I', len(body)) + body)
        count = struct.unpack('<I', receive(stream, 4))[0]
        if not 0 < count <= 4 * 1024 * 1024:
            raise RuntimeError('the formatting precondition has an incomplete service snapshot')
        answer = json.loads(receive(stream, count))
    snapshot = answer['snapshot']
    attachment = request['attachment']
    if (answer.get('error') is not None or snapshot['service'] != attachment['service']
            or [item['attachment'] for item in snapshot['drives']
                if item['attachment']['hardware'] == attachment['hardware']] != [attachment]):
        raise RuntimeError('the admitted service attachment changed before formatting')
    named = os.stat(path, follow_symlinks=False)
    if (named.st_dev, named.st_ino, named.st_rdev) != (held.st_dev, held.st_ino, held.st_rdev):
        raise RuntimeError('the named block changed after the owned descriptor was opened')
    # Use the ordinary exchange filesystem across every guest. Native policy
    # may deliberately disable automatic mounts for ext filesystems; the case
    # observes that policy instead of overriding it for this fixture.
    mkfs = shutil.which('mkfs.vfat')
    if mkfs is None:
        raise RuntimeError('the guest requires dosfstools to prepare this medium')
    left = expires - time.monotonic()
    if left <= 0:
        raise RuntimeError('the format admission deadline expired')
    # Keep this whole-medium filesystem unpartitioned. The formatter otherwise
    # adds a compatibility MBR when the emulated USB drive is non-removable,
    # making the kernel mount a synthetic partition instead of our held block.
    subprocess.run([mkfs, '-I', '--mbr=n', '-F', '32', '-n', 'SEEDUSB',
                    '/proc/self/fd/' + str(descriptor)], pass_fds=(descriptor,),
                   stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, check=True, timeout=left)
    left = expires - time.monotonic()
    if left <= 0:
        raise RuntimeError('the format completion deadline expired')
    subprocess.run(['udevadm', 'settle', '--timeout=' + str(max(1, int(left)))],
                   stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, check=True, timeout=left)
    publish({'formatted': True, 'serial': request['serial'], 'attachment': attachment})
finally:
    os.close(descriptor)
'''


_RETAINED_MOUNT = r'''
def retained_mount(expected):
    # Open the allocated USB mount, refusing a successor at the same place.
    if expected['target'] != '/media/seedtest/SEEDUSB':
        raise RuntimeError('the target is not the allocated USB mount')
    parent = os.open(expected['target'], os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW)
    try:
        held = os.fstat(parent)
        if (os.major(held.st_dev), os.minor(held.st_dev)) != (expected['major'], expected['minor']):
            raise RuntimeError('the mounted medium changed before the write')
        # The retained mount ID distinguishes an old namespace mount from a
        # successor using the same reusable block-device number.
        with open('/proc/self/mountinfo') as stream:
            lines = stream.read(2 * 1024 * 1024 + 1)
        if len(lines) > 2 * 1024 * 1024:
            raise RuntimeError('the mount admission observation is incomplete')
        matching = [line for line in lines.splitlines() if line.split()[4] == expected['target']]
        if (len(matching) != 1 or int(matching[0].split()[0]) != expected['identity']
                or matching[0].split()[2] != str(expected['major']) + ':' + str(expected['minor'])):
            raise RuntimeError('the retained USB mount was replaced')
    except BaseException:
        os.close(parent)
        raise
    return parent
'''


WRITE_NOTE = r'''
import json, os, stat, sys
''' + _RETAINED_MOUNT + r'''
request = json.loads(sys.argv[1])
parent = retained_mount(request['mount'])
try:
    descriptor = os.open('note', os.O_RDWR | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600, dir_fd=parent)
    try:
        before = os.fstat(descriptor)
        if not stat.S_ISREG(before.st_mode):
            raise RuntimeError('the allocated note is not a regular file')
        if os.write(descriptor, b'arrived') != 7:
            raise RuntimeError('the mounted filesystem did not accept the complete note')
        os.lseek(descriptor, 0, os.SEEK_SET)
        if os.read(descriptor, 8) != b'arrived':
            raise RuntimeError('the mounted filesystem did not return its written content')
        named = os.stat('note', dir_fd=parent, follow_symlinks=False)
        if (named.st_dev, named.st_ino) != (before.st_dev, before.st_ino):
            raise RuntimeError('the note was replaced during its readback')
        print(json.dumps({'identity': [before.st_dev, before.st_ino], 'data': 'arrived'}))
    finally:
        os.close(descriptor)
finally:
    os.close(parent)
'''


CREATE_IMAGE = r'''
import hashlib, json, math, os, re, stat, subprocess, sys
request = json.loads(sys.argv[1])
allocation, expected = request['allocation'], request['directories']
if (re.fullmatch('[0-9a-f]{32}', allocation) is None or type(request['seconds']) not in (int, float)
        or not math.isfinite(request['seconds']) or not 0 < request['seconds']):
    raise RuntimeError('invalid allocated image preparation')
root = '/home/seedtest/media-' + allocation
descriptors = []
try:
    def directory(path, identity, parent=None):
        descriptor = os.open(path, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=parent)
        descriptors.append(descriptor)
        value = os.fstat(descriptor)
        if [value.st_dev, value.st_ino] != identity:
            raise RuntimeError('an allocated image directory was replaced')
        return descriptor
    parent = directory(root, expected['root'])
    images = directory('images', expected['images'], parent)
    contents = directory('contents', expected['contents'], parent)
    note = os.open('note', os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600, dir_fd=contents)
    descriptors.append(note)
    if os.write(note, b'inside') != 6:
        raise RuntimeError('the image fixture content was not written')
    image = os.open('fixture.iso', os.O_RDWR | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, 0o600, dir_fd=images)
    descriptors.append(image)
    subprocess.run(['genisoimage', '-quiet', '-V', 'SEEDISO', '-o', '/proc/self/fd/' + str(image), '.'],
                   cwd='/proc/self/fd/' + str(contents), pass_fds=(image, contents),
                   stdin=subprocess.DEVNULL, stdout=subprocess.DEVNULL, check=True, timeout=request['seconds'])
    os.lseek(image, 0, os.SEEK_SET)
    digest, count = hashlib.sha256(), 0
    while True:
        data = os.read(image, 1024 * 1024)
        if not data:
            break
        count += len(data)
        if count > 16 * 1024 * 1024:
            raise RuntimeError('the tiny fixture image exceeded its finite bound')
        digest.update(data)
    value = os.fstat(image)
    named = os.stat('fixture.iso', dir_fd=images, follow_symlinks=False)
    if not stat.S_ISREG(value.st_mode) or (named.st_dev, named.st_ino) != (value.st_dev, value.st_ino):
        raise RuntimeError('the allocated image was replaced during creation')
    content = os.fstat(note)
    publish({'identity': [value.st_dev, value.st_ino], 'digest': digest.hexdigest(), 'size': count,
             'content_identity': [content.st_dev, content.st_ino]})
finally:
    for descriptor in reversed(descriptors):
        os.close(descriptor)
'''


# The steps run as the desktop account, beside its own files: they read
# their locations from the request the fixture builds, so a host test can run
# them unchanged on temporary directories with a stand-in probe.
FILE_OPERATION_STEPS = (
    'REQUEST, TEST, RESULT = ' + repr((file_ops_probe.REQUEST, file_ops_probe.TEST, file_ops_probe.RESULT)) + '\n'
    + r'''
import json, math, os, re, shutil, subprocess, sys, time
request = json.loads(sys.argv[1])
if (type(request) is not dict or set(request) != {'allocation', 'mount', 'home', 'probe', 'seconds'}
        or type(request['allocation']) is not str or re.fullmatch('[0-9a-f]{32}', request['allocation']) is None
        or type(request['home']) is not str or type(request['probe']) is not str
        or type(request['seconds']) not in (int, float) or not math.isfinite(request['seconds'])
        or not 0 < request['seconds']):
    raise RuntimeError('invalid finite file-operations request')
expires = time.monotonic() + request['seconds']
allocation, home, probe_path = request['allocation'], request['home'], request['probe']
stick = request['mount']['target']
transfers = home + '/media-' + allocation + '/transfers'
trash = home + '/.local/share/Trash'
note, folder, photo = 'copied-' + allocation[:8] + '.txt', 'moved-' + allocation[:8], 'foto.jpg'
saved, packed, unpacked = 'saved-' + allocation[:8] + '.txt', 'packed-' + allocation[:8] + '.zip', 'unpacked-' + allocation[:8]
NOTE, INSIDE, PHOTO = b'copied onto FAT32\n', b'moved onto FAT32\n', b'not really a JPEG\n'
SAVED, SAVED_AGAIN = 'saved on FAT32\n', 'saved again on FAT32\n'
# An odd second and a half: FAT keeps modification times in two-second steps.
MODIFIED = 1700000001 * 10 ** 9 + 500000000

def probe(operation):
    left = expires - time.monotonic()
    if left <= 0:
        raise RuntimeError('the file-operations deadline expired before the ' + operation['operation'])
    environment = {'HOME': home, 'PATH': '/usr/bin:/bin', 'LANG': 'C.UTF-8', REQUEST: json.dumps(operation)}
    answer = subprocess.run([probe_path, '--exact', '--ignored', '--nocapture', '--test-threads=1', TEST],
                            cwd=home, env=environment, stdin=subprocess.DEVNULL, capture_output=True,
                            text=True, timeout=left, check=False)
    results = [line[len(RESULT):] for line in answer.stdout.splitlines() if line.startswith(RESULT)]
    if answer.returncode != 0 or len(results) != 1:
        raise RuntimeError('the file-operations probe did not complete one ' + operation['operation'] + ': '
                           + answer.stdout[-2048:] + answer.stderr[-2048:])
    value = json.loads(results[0])
    if type(value) is not dict or set(value) != {'ok'} or type(value['ok']) is not dict:
        raise AssertionError('the ' + operation['operation'] + ' on the FAT32 stick failed: ' + results[0][:2048])
    return value['ok']

def read(path):
    with open(path, 'rb') as stream:
        data = stream.read(4097)
    if len(data) > 4096:
        raise AssertionError('a tiny fixture file grew: ' + path)
    return data

def write(path, data, mode):
    descriptor = os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW, mode)
    try:
        if os.write(descriptor, data) != len(data):
            raise RuntimeError('a tiny fixture file was not written whole: ' + path)
    finally:
        os.close(descriptor)

def require(condition, message):
    if not condition:
        raise AssertionError(message)

def operate():
    # Every name this check creates is absent before it starts, so what is
    # found afterwards is its own work.
    before = os.listdir(stick)
    require(not {note, folder, photo, 'Foto.jpg', saved, packed, unpacked} & {name for name in before}
            and not any(name.startswith('.seeddesk-') for name in before),
            'the stick already holds a name this check creates: ' + repr(before))
    require(not os.path.lexists(trash + '/files/' + folder), 'the home Trash already holds ' + folder)
    os.mkdir(transfers, 0o700)
    write(transfers + '/' + note, NOTE, 0o600)
    os.utime(transfers + '/' + note, ns=(MODIFIED, MODIFIED))
    os.mkdir(transfers + '/' + folder, 0o700)
    write(transfers + '/' + folder + '/inside.txt', INSIDE, 0o600)

    copied = probe({'operation': 'copy', 'source': transfers + '/' + note, 'into': stick})
    require(copied == {'destination': stick + '/' + note, 'metadata_kept': False},
            'the copy onto FAT32 did not land saying its permissions and time were not kept: ' + json.dumps(copied))
    require(read(stick + '/' + note) == NOTE and read(transfers + '/' + note) == NOTE,
            'the copy or its original does not hold the original bytes')

    moved = probe({'operation': 'move', 'source': transfers + '/' + folder, 'into': stick})
    trashed = moved.get('trashed')
    require(set(moved) == {'destination', 'trashed', 'warning', 'metadata_kept'}
            and moved['destination'] == stick + '/' + folder and moved['warning'] is None
            and type(moved['metadata_kept']) is bool and type(trashed) is str
            and os.path.dirname(trashed) == trash + '/files',
            'the move onto FAT32 did not complete with its original in the home Trash: ' + json.dumps(moved))
    require(not os.path.lexists(transfers + '/' + folder), 'the moved folder is still in the home folder')
    require(os.listdir(stick + '/' + folder) == ['inside.txt']
            and read(stick + '/' + folder + '/inside.txt') == INSIDE,
            'the moved folder on the stick does not hold exactly its one original file')
    require(os.listdir(trashed) == ['inside.txt'] and read(trashed + '/inside.txt') == INSIDE
            and os.path.isfile(trash + '/info/' + os.path.basename(trashed) + '.trashinfo'),
            'the moved original is not whole in the home Trash with its Trash record')

    write(stick + '/' + photo, PHOTO, 0o644)
    renamed = probe({'operation': 'rename', 'path': stick + '/' + photo, 'name': 'Foto.jpg'})
    require(renamed == {'destination': stick + '/Foto.jpg'}, 'the case-only rename failed: ' + json.dumps(renamed))
    after = os.listdir(stick)
    require([name for name in after if name.lower() == 'foto.jpg'] == ['Foto.jpg']
            and read(stick + '/Foto.jpg') == PHOTO,
            'the stick does not list the renamed file exactly once as Foto.jpg: ' + repr(after))

    # A new file, then its replacement, as Notepad's Save publishes them: the
    # stage folder shows the mount's permissions on FAT32.
    for text in (SAVED, SAVED_AGAIN):
        written = probe({'operation': 'save', 'path': stick + '/' + saved, 'text': text})
        require(written == {'bytes': len(text.encode())}, 'saving on the FAT32 stick failed: ' + json.dumps(written))
        require(read(stick + '/' + saved) == text.encode(), 'the saved file on the stick does not hold the saved text')

    # Compress the moved folder beside it and extract that archive beside it:
    # each works in a workspace folder on the stick itself.
    compressed = probe({'operation': 'compress', 'source': stick + '/' + folder, 'archive': stick + '/' + packed})
    require(compressed == {'archive': stick + '/' + packed} and os.path.isfile(stick + '/' + packed),
            'compressing on the FAT32 stick did not publish its archive: ' + json.dumps(compressed))
    extracted = probe({'operation': 'extract', 'archive': stick + '/' + packed, 'destination': stick + '/' + unpacked})
    require(extracted == {'destination': stick + '/' + unpacked},
            'extracting on the FAT32 stick did not publish its folder: ' + json.dumps(extracted))
    require(os.listdir(stick + '/' + unpacked) == [folder]
            and os.listdir(stick + '/' + unpacked + '/' + folder) == ['inside.txt']
            and read(stick + '/' + unpacked + '/' + folder + '/inside.txt') == INSIDE,
            'the folder extracted on the stick does not hold exactly the compressed folder')

    after = os.listdir(stick)
    require(not [name for name in after if name.startswith('.seeddesk-')],
            'a file operation, save or archive left its temporary entry on the stick: ' + repr(after))
    return {'copied': True, 'moved': True, 'renamed': True, 'saved': True, 'compressed': True, 'extracted': True,
            'move_metadata_kept': moved['metadata_kept']}

def retire():
    # Only what this program made in the home folder. The stick's files go
    # with its disposable medium. A Trash entry under the move's name was
    # proved absent before the move, so one found there is the move's own.
    failures = []
    for path, info in ((trash + '/files/' + folder, trash + '/info/' + folder + '.trashinfo'),
                       (transfers, None)):
        try:
            if os.path.lexists(path):
                shutil.rmtree(path)
            if info is not None and os.path.lexists(info):
                os.unlink(info)
        except OSError as error:
            failures.append(error)
    return failures

held = retained_mount(request['mount'])
try:
    try:
        receipt = operate()
    except BaseException as error:
        for failure in retire():
            error.add_note('the file-operations fixture could not remove its own file: ' + str(failure))
        raise
    failures = retire()
    if failures:
        raise failures[0]
finally:
    os.close(held)
publish(receipt)
''')


FILE_OPERATIONS = r'''
import os
''' + _RETAINED_MOUNT + FILE_OPERATION_STEPS


_OWNED_TOOL = r'''
import json, os, pwd, re, sys
_media_request = json.loads(sys.argv[1])
if (type(_media_request) is not dict
        or set(_media_request) != {'operation', 'allocation', 'uid', 'gid', 'request'}
        or _media_request['operation'] != _media_operation
        or type(_media_request['allocation']) is not str
        or re.fullmatch('[0-9a-f]{32}', _media_request['allocation']) is None
        or type(_media_request['uid']) is not int or _media_request['uid'] <= 0
        or type(_media_request['gid']) is not int or _media_request['gid'] < 0
        or type(_media_request['request']) is not dict or os.getuid() != 0):
    raise RuntimeError('the owned media tool has no exact allocation and account')
_media_account = pwd.getpwnam('seedtest')
if (_media_request['uid'], _media_request['gid']) != (_media_account.pw_uid, _media_account.pw_gid):
    raise RuntimeError('the owned media tool account changed before release')
if _media_operation in ('create_image', 'file_operations'):
    if _media_request['request'].get('allocation') != _media_request['allocation']:
        raise RuntimeError('the owned media tool names another allocation')
    # GuestProbeProcess already forked this payload. Its root supervisor
    # retains cancellation authority; only the file-creating child changes ID.
    os.setgroups([])
    os.setgid(_media_account.pw_gid)
    os.setuid(_media_account.pw_uid)
    if (os.getuid(), os.geteuid(), os.getgid(), os.getegid(), os.getgroups()) != (
            _media_account.pw_uid, _media_account.pw_uid,
            _media_account.pw_gid, _media_account.pw_gid, []):
        raise RuntimeError('the media payload did not assume the exact unprivileged account')
elif (_media_request['request'].get('uid'), _media_request['request'].get('gid')) != (
        _media_account.pw_uid, _media_account.pw_gid):
    raise RuntimeError('the owned format tool names another desktop account')
_media_publish = publish
def publish(receipt):
    _media_publish({'operation': _media_operation, 'allocation': _media_request['allocation'],
                    'receipt': receipt})
sys.argv = ['owned-removable-tool', json.dumps(_media_request['request'], separators=(',', ':'))]
'''


def owned_tool_source(operation):
    """Only these finite tools need subprocess-tree custody in this case."""
    programs = {'format': FORMAT, 'create_image': CREATE_IMAGE, 'file_operations': FILE_OPERATIONS}
    if operation not in programs:
        raise ValueError('undeclared owned media tool')
    return '_media_operation = ' + repr(operation) + '\n' + _OWNED_TOOL + '\n' + programs[operation]


UNMOUNT_IMAGE = r'''
import json, math, os, socket, struct, sys, time
request = json.loads(sys.argv[1])
if (set(request) != {'attachment', 'seconds'} or type(request['attachment']) is not dict
        or set(request['attachment']) != {'service', 'hardware', 'arrival'}
        or type(request['seconds']) not in (int, float) or not math.isfinite(request['seconds'])
        or not 0 < request['seconds']):
    raise RuntimeError('invalid owned image cleanup request')
expires = time.monotonic() + request['seconds']
def socket_budget(stream):
    remaining = expires - time.monotonic()
    if remaining <= 0:
        raise RuntimeError('the image cleanup deadline expired; do not replay')
    stream.settimeout(remaining)
def receive(stream, count):
    answer = bytearray()
    while len(answer) < count:
        socket_budget(stream)
        part = stream.recv(count - len(answer))
        if not part:
            raise RuntimeError('the exact image cleanup reply was lost; do not replay')
        answer.extend(part)
    return bytes(answer)
with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as stream:
    socket_budget(stream)
    stream.connect('/run/user/%d/seeddesk-removable-devices-v2' % os.getuid())
    peer = struct.unpack('3i', stream.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))
    if peer[0] <= 0 or peer[1] != os.getuid():
        raise RuntimeError('image cleanup reached another account')
    body = json.dumps({'operation': 'unmount_image', 'image': request['attachment']}).encode()
    socket_budget(stream)
    stream.sendall(struct.pack('<I', len(body)) + body)
    count = struct.unpack('<I', receive(stream, 4))[0]
    if not 0 < count <= 4 * 1024 * 1024:
        raise RuntimeError('the image cleanup reply is incomplete')
    answer = json.loads(receive(stream, count))
    if answer.get('error') is not None or answer['snapshot']['service'] != request['attachment']['service']:
        raise RuntimeError('the exact allocated image could not be retired')
print(json.dumps({'retired': request['attachment']}))
'''


RETIRE = r'''
import hashlib, json, os, re, stat, sys
from pathlib import Path
request = json.loads(sys.argv[1])
allocation = request['allocation']
if re.fullmatch('[0-9a-f]{32}', allocation) is None:
    raise RuntimeError('invalid media file retirement allocation')
root = '/home/seedtest/media-' + allocation
expected = request['directories']
descriptors = []
try:
    def directory(path, identity, parent=None):
        descriptor = os.open(path, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW, dir_fd=parent)
        descriptors.append(descriptor)
        value = os.fstat(descriptor)
        if [value.st_dev, value.st_ino] != identity:
            raise RuntimeError('refusing retirement of a replaced media directory')
        return descriptor
    parent = directory(root, expected['root'])
    images = directory('images', expected['images'], parent)
    contents = directory('contents', expected['contents'], parent)
    if set(os.listdir(parent)) != {'images', 'contents'}:
        raise RuntimeError('unowned entries appeared in the media allocation')
    image = request['image']
    if image is None:
        if os.listdir(images) or os.listdir(contents):
            raise RuntimeError('partial image creation has no retained file identities; Guest teardown owns it')
    else:
        if set(os.listdir(images)) != {'fixture.iso'} or set(os.listdir(contents)) != {'note'}:
            raise RuntimeError('the allocated image entries changed before retirement')
        paths = [(images, 'fixture.iso', image['identity']), (contents, 'note', image['content_identity'])]
        for index, (directory_fd, name, identity) in enumerate(paths):
            descriptor = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=directory_fd)
            descriptors.append(descriptor)
            value = os.fstat(descriptor)
            if not stat.S_ISREG(value.st_mode) or [value.st_dev, value.st_ino] != identity:
                raise RuntimeError('refusing a replaced allocated image or source note')
            data = bytearray()
            maximum = 16 * 1024 * 1024 if index == 0 else 6
            while len(data) <= maximum:
                chunk = os.read(descriptor, min(1024 * 1024, maximum + 1 - len(data)))
                if not chunk:
                    break
                data.extend(chunk)
            if (len(data) > maximum or (index == 0 and hashlib.sha256(data).hexdigest() != image['digest'])
                    or (index == 1 and data != b'inside')):
                raise RuntimeError('refusing a modified owned image or source note')
            named = os.stat(name, dir_fd=directory_fd, follow_symlinks=False)
            if [named.st_dev, named.st_ino] != identity:
                raise RuntimeError('the allocated file changed at the retirement fence')
        # The service and every owned native writer are stopped before this
        # program. Even then, a still-associated loop keeps custody of the ISO.
        entries = list(Path('/sys/class/block').iterdir())
        if len(entries) > 4096:
            raise RuntimeError('loop retirement observation exceeded its finite bound')
        for entry in entries:
            if not entry.name.startswith('loop'):
                continue
            try:
                with open(entry / 'loop' / 'backing_file') as stream:
                    backing = stream.read(4097)
            except FileNotFoundError:
                if not entry.exists():
                    raise RuntimeError('loop enumeration changed during retirement')
                continue
            if len(backing) > 4096 or backing.strip() == root + '/images/fixture.iso':
                raise RuntimeError('the allocated image still has uncertain loop custody')
        for directory_fd, name, identity in paths:
            named = os.stat(name, dir_fd=directory_fd, follow_symlinks=False)
            if [named.st_dev, named.st_ino] != identity:
                raise RuntimeError('the allocated files changed before unlink')
        for directory_fd, name, _ in paths:
            os.unlink(name, dir_fd=directory_fd)
    for name, descriptor in [('images', images), ('contents', contents)]:
        named = os.stat(name, dir_fd=parent, follow_symlinks=False)
        held = os.fstat(descriptor)
        if (named.st_dev, named.st_ino) != (held.st_dev, held.st_ino):
            raise RuntimeError('the allocated child directory changed before retirement')
        os.rmdir(name, dir_fd=parent)
    named, held = os.stat(root, follow_symlinks=False), os.fstat(parent)
    if (named.st_dev, named.st_ino) != (held.st_dev, held.st_ino):
        raise RuntimeError('the media parent changed before retirement')
    os.rmdir(root)
    print(json.dumps({'retired': allocation}))
finally:
    for descriptor in reversed(descriptors):
        os.close(descriptor)
'''
