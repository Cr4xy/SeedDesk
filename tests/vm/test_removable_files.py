"""Execute finite media programs over real files and inherited descriptors; only privileged
device/service facts and external tool payloads are bounded, while open/fstat/dirfd checks,
descriptor inheritance, reads, and unlinks run unchanged.
"""
import hashlib
import json
import os
from pathlib import Path
import shutil
import subprocess
import sys
import tempfile
import unittest
from unittest import mock

from vm_acceptance.removable_files import ALLOCATE, CREATE_IMAGE, FORMAT, RETIRE, owned_tool_source
import atomic_file

def setUpModule():
    # The fixtures below are written for udisks2's /media mount root; the
    # host's own guest recipe must not move them.
    patcher = mock.patch("vm_acceptance.removable_mounts.mount_root", return_value="/media/seedtest")
    patcher.start()
    unittest.addModuleCleanup(patcher.stop)


ALLOCATION = '3' * 32
GUEST_ROOT = '/home/seedtest/media-' + ALLOCATION

PROGRAM_ENVIRONMENT = r'''
import json, os, pathlib, pwd, shutil, socket, stat, struct, subprocess, sys, time
from types import SimpleNamespace

fault = sys.argv.pop()
local = pathlib.Path(sys.argv.pop())
guest_root = '/home/seedtest/media-' + '3' * 32
host_root = local / 'allocation'
publish = lambda value: print(json.dumps(value))
def fixture_record(name, value):
    staged = local / (name + '.new')
    staged.write_text(json.dumps(value))
    staged.replace(local / name)
envelope = json.loads(sys.argv[1]) if sys.argv[1].startswith('{') else {}
owned_tool = envelope.get('operation')
real_open, real_stat, real_mkdir, real_rmdir = os.open, os.stat, os.mkdir, os.rmdir
real_iterdir, real_resolve = pathlib.Path.iterdir, pathlib.Path.resolve
real_run = subprocess.run
def translate(path):
    if isinstance(path, (str, os.PathLike)):
        text = str(path)
        if text == guest_root or text.startswith(guest_root + '/'):
            return str(host_root) + text[len(guest_root):]
        if text == '/dev/fixture':
            return str(local / 'device')
    return path
opened_flags = {}
def opened(path, flags, *args, **kwargs):
    if str(path) == '/dev/fixture':
        opened_flags['device'] = flags
    if owned_tool == 'create_image' and str(path) == guest_root:
        expected = (envelope['uid'], envelope['uid'], envelope['gid'], envelope['gid'], [])
        if (os.getuid(), os.geteuid(), os.getgid(), os.getegid(), os.getgroups()) != expected:
            raise AssertionError('image allocation opened before credentials were dropped')
        fixture_record('credentials-at-open', identity)
    return real_open(translate(path), flags, *args, **kwargs)
def stated(path, *args, **kwargs):
    return real_stat(translate(path), *args, **kwargs)
os.open = opened
os.stat = stated
os.mkdir = lambda path, *args, **kwargs: real_mkdir(translate(path), *args, **kwargs)
os.rmdir = lambda path, *args, **kwargs: real_rmdir(translate(path), *args, **kwargs)
pathlib.Path.iterdir = lambda path: real_iterdir(local / 'sys-class') if str(path) == '/sys/class/block' else real_iterdir(path)
pathlib.Path.resolve = lambda path, *args, **kwargs: (
    real_resolve(local / 'usb' / 'block', *args, **kwargs) if str(path) == '/sys/dev/block/8:16'
    else real_resolve(path, *args, **kwargs))
def tool(arguments, **kwargs):
    if kwargs.get('stdin') != subprocess.DEVNULL or kwargs.get('stdout') != subprocess.DEVNULL:
        raise AssertionError('external tool I/O could consume an ACK or replace the framed receipt')
    if arguments[0] == 'genisoimage':
        if arguments[:5] != ['genisoimage', '-quiet', '-V', 'SEEDISO', '-o']:
            raise AssertionError('the finite ISO tool arguments changed')
        image = int(arguments[5].removeprefix('/proc/self/fd/'))
        contents = int(kwargs['cwd'].removeprefix('/proc/self/fd/'))
        if arguments[6:] != ['.'] or kwargs['pass_fds'] != (image, contents):
            raise AssertionError('ISO generation did not inherit its two retained descriptors')
        body = 'import os,sys; image,contents=map(int,sys.argv[1:]); held=os.fstat(contents); current=os.stat("."); assert (held.st_dev,held.st_ino)==(current.st_dev,current.st_ino); note=os.open("note",os.O_RDONLY); data=os.read(note,7); os.close(note); assert data==b"inside"; os.write(image,b"finite ISO:"+data)'
        return real_run([sys.executable, '-c', body, str(image), str(contents)], **kwargs)
    if arguments[0] == 'mkfs.vfat':
        descriptor = int(arguments[-1].removeprefix('/proc/self/fd/'))
        if kwargs['pass_fds'] != (descriptor,) or arguments[1:-1] != ['-I', '--mbr=n', '-F', '32', '-n', 'SEEDUSB']:
            raise AssertionError('formatting did not inherit its exact admitted device descriptor')
        exclusive = bool(opened_flags.get('device', 0) & os.O_EXCL)
        if exclusive:
            # The formatter probes the device with an exclusive open of its own and
            # refuses one another opener already holds that way.
            sys.stderr.write(arguments[-1] + ' is apparently in use by the system; will not make a filesystem here!\n')
            raise subprocess.CalledProcessError(1, arguments)
        if fault == 'replace-during-tool':
            os.rename(local / 'device', local / 'retained-device')
            replacement = local / 'device.new'
            replacement.write_bytes(b'unrelated replacement')
            replacement.replace(local / 'device')
        fixture_record('tool-called', {'arguments': arguments, 'descriptor': descriptor,
                                       'euid': os.geteuid(), 'egid': os.getegid(),
                                       'exclusive': exclusive})
        body = 'import os,sys; descriptor=int(sys.argv[1]); os.lseek(descriptor,0,os.SEEK_SET); os.write(descriptor,b"formatted")'
        return real_run([sys.executable, '-c', body, str(descriptor)], **kwargs)
    if arguments[:2] == ['udevadm', 'settle']:
        return subprocess.CompletedProcess(arguments, 0)
    raise AssertionError('an undeclared external operation reached the finite file fixture')
subprocess.run = tool
if isinstance(sys.argv[1], str) and sys.argv[1].startswith('{'):
    specification = json.loads(sys.argv[1])
    if owned_tool is not None:
        specification = specification['request']
else:
    specification = {}
if 'kernel' in specification or owned_tool is not None:
    # Model only the remote root/user credential operations. Real files,
    # subprocesses and inherited descriptors still run as the test account.
    identity = {'uid': 0, 'euid': 0, 'gid': 0, 'egid': 0, 'groups': [0], 'changes': []}
    os.getuid = lambda: identity['uid']
    os.geteuid = lambda: identity['euid']
    os.getgid = lambda: identity['gid']
    os.getegid = lambda: identity['egid']
    os.getgroups = lambda: identity['groups']
    os.seteuid = lambda value: identity.__setitem__('euid', value)
    os.setegid = lambda value: identity.__setitem__('egid', value)
    def credential(name, value):
        identity['changes'].append([name, value])
        if fault == 'ignored-credential-drop':
            return
        identity[name] = value
        if name in ('uid', 'gid'):
            identity['e' + name] = value
    os.setgroups = lambda value: credential('groups', value)
    os.setgid = lambda value: credential('gid', value)
    os.setuid = lambda value: credential('uid', value)
    account = envelope if owned_tool is not None else specification
    pwd.getpwnam = lambda name: SimpleNamespace(
        pw_uid=account['uid'] + int(fault == 'wrong-account'), pw_gid=account['gid'])
if 'kernel' in specification:
    actual_fstat = os.fstat
    owned = real_stat(local / 'device')
    def device_view(value):
        return SimpleNamespace(st_mode=stat.S_IFBLK | 0o600, st_dev=value.st_dev,
            st_ino=value.st_ino, st_rdev=os.makedev(8,16))
    def fstat(descriptor):
        value = actual_fstat(descriptor)
        return device_view(value) if (value.st_dev, value.st_ino) == (owned.st_dev, owned.st_ino) else value
    os.fstat = fstat
    os.stat = lambda path, *args, **kwargs: (device_view(stated(path, *args, **kwargs))
        if str(path) == '/dev/fixture' else stated(path, *args, **kwargs))
    # The program runs under sudo on the guest; here its effective identity is
    # modelled so the stub service can apply the real service's peer rule.
    shutil.which = lambda name: 'mkfs.vfat' if name == 'mkfs.vfat' else None
    answer = json.dumps({'snapshot': {'service': specification['attachment']['service'],
        'drives': [{'attachment': specification['attachment']}]}, 'error': None}).encode()
    schedule = {'now': 0.0, 'receives': 0, 'timeouts': []}
    if fault == 'slow-service-frame':
        time.monotonic = lambda: schedule['now']
    class Service:
        def __init__(self, *args):
            self.answer = bytearray(struct.pack('<I', len(answer)) + answer)
        def __enter__(self):
            return self
        def __exit__(self, *args):
            if fault == 'replace-before-format':
                os.rename(local / 'device', local / 'retained-device')
                replacement = local / 'device.new'
                replacement.write_bytes(b'unrelated replacement')
                replacement.replace(local / 'device')
        def settimeout(self, value):
            assert value > 0
            schedule['timeouts'].append(value)
        def connect(self, address):
            assert address == '/run/user/%d/seeddesk-removable-devices-v2' % specification['uid']
            # The real service reads the peer's effective identity at connect
            # and drops another account's connection without reading it: the
            # request is buffered, and the first read is reset.
            self.admitted = identity['euid'] == specification['uid']
            fixture_record('service-peer', {'euid': identity['euid'], 'egid': identity['egid']})
        def getsockopt(self, *args):
            return struct.pack('3i', 100, specification['uid'], specification['gid'])
        def sendall(self, body):
            assert json.loads(body[4:]) == {'operation': 'list'}
        def recv(self, count):
            if not self.admitted:
                raise ConnectionResetError(104, 'Connection reset by peer')
            if fault == 'slow-service-frame':
                count = min(count, 1)
                schedule['now'] += .02
                schedule['receives'] += 1
                fixture_record('service-schedule', schedule)
            value = bytes(self.answer[:count]); del self.answer[:count]; return value
    socket.socket = Service
'''


class MediaFileContracts(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory(prefix='owned-media-files-')))
        (self.root / 'sys-class').mkdir()
        (self.root / 'usb' / 'block').mkdir(parents=True)
        for name, value in [('serial', 'sd-' + '2' * 17), ('idVendor', '1234'), ('idProduct', '5678')]:
            atomic_file.write_text(self.root / 'usb' / name, value)

    def program(self, source, request, *, fault='none', check=True):
        argument = request if type(request) is str else json.dumps(request)
        result = subprocess.run([sys.executable, '-c', PROGRAM_ENVIRONMENT + '\n' + source,
                                 argument, str(self.root), fault], text=True, capture_output=True, timeout=10)
        if check and result.returncode != 0:
            self.fail(result.stderr)
        return result

    def run_json(self, source, request, **kwargs):
        return json.loads(self.program(source, request, **kwargs).stdout)

    def read_json(self, name):
        return json.loads((self.root / name).read_text())

    def assert_image_receipt(self, receipt):
        image = self.root / 'allocation' / 'images' / 'fixture.iso'
        self.assertEqual(image.read_bytes(), b'finite ISO:inside')
        self.assertEqual(receipt['identity'], [image.stat().st_dev, image.stat().st_ino])
        self.assertEqual(receipt['digest'], hashlib.sha256(image.read_bytes()).hexdigest())

    def assert_format_refused(self, request, *, fault='none', expected_device=b'blank medium'):
        result = self.program(FORMAT, request, fault=fault, check=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertFalse((self.root / 'tool-called').exists())
        self.assertEqual((self.root / 'device').read_bytes(), expected_device)
        return result

    def allocated_image(self):
        allocation = self.run_json(ALLOCATE, ALLOCATION)
        image = self.run_json(CREATE_IMAGE, {'allocation': ALLOCATION,
            'directories': allocation['directories'], 'seconds': 5})
        return {'allocation': ALLOCATION, 'directories': allocation['directories'], 'image': image}

    def owned_request(self, operation, request):
        return {'operation': operation, 'allocation': ALLOCATION,
                'uid': os.getuid(), 'gid': os.getgid(), 'request': request}

    def test_owned_image_drops_only_payload_credentials_before_open_and_returns_the_exact_file(self):
        allocation = self.run_json(ALLOCATE, ALLOCATION)
        request = self.owned_request('create_image', {'allocation': ALLOCATION,
            'directories': allocation['directories'], 'seconds': 5})
        value = self.run_json(owned_tool_source('create_image'), request)
        self.assertEqual(set(value), {'operation', 'allocation', 'receipt'})
        self.assertEqual((value['operation'], value['allocation']), ('create_image', ALLOCATION))
        credentials = self.read_json('credentials-at-open')
        self.assertEqual(credentials['changes'], [['groups', []], ['gid', os.getgid()], ['uid', os.getuid()]])
        self.assert_image_receipt(value['receipt'])

    def test_owned_image_refuses_foreign_account_allocation_or_failed_drop_before_any_file_open(self):
        allocation = self.run_json(ALLOCATE, ALLOCATION)
        for fault in ('wrong-account', 'ignored-credential-drop', 'wrong-allocation'):
            with self.subTest(fault=fault):
                request = self.owned_request('create_image', {'allocation': ALLOCATION,
                    'directories': allocation['directories'], 'seconds': 5})
                if fault == 'wrong-allocation':
                    request['allocation'] = '4' * 32
                result = self.program(owned_tool_source('create_image'), request, fault=fault, check=False)
                self.assertNotEqual(result.returncode, 0)
                self.assertFalse((self.root / 'credentials-at-open').exists())
                self.assertEqual(list((self.root / 'allocation' / 'images').iterdir()), [])
                self.assertEqual(list((self.root / 'allocation' / 'contents').iterdir()), [])

    def test_owned_formatter_preserves_root_tool_and_user_service_credentials_in_one_receipt(self):
        request = self.owned_request('format', self.format_request())
        value = self.run_json(owned_tool_source('format'), request)
        self.assertEqual(value, {'operation': 'format', 'allocation': ALLOCATION,
            'receipt': {'formatted': True, 'serial': request['request']['serial'],
                        'attachment': request['request']['attachment']}})
        self.assertEqual(self.read_json('service-peer'), {'euid': os.getuid(), 'egid': os.getgid()})
        call = self.read_json('tool-called')
        self.assertEqual((call['euid'], call['egid']), (0, 0))

    def test_allocated_image_tool_inherits_exact_files_and_cleanup_retires_only_the_same_inodes(self):
        request = self.allocated_image()
        note = self.root / 'allocation' / 'contents' / 'note'
        self.assert_image_receipt(request['image'])
        self.assertEqual(note.read_bytes(), b'inside')
        self.assertEqual(self.run_json(RETIRE, request), {'retired': ALLOCATION})
        self.assertFalse((self.root / 'allocation').exists())

    def test_replaced_image_or_directory_is_never_unlinked(self):
        for fault in ('image', 'directory'):
            with self.subTest(fault=fault):
                # Each subcase retains its replaced original until the actual
                # refusal has been asserted, so inode reuse cannot hide it.
                request = self.allocated_image()
                parent = self.root / 'allocation'
                if fault == 'image':
                    target = parent / 'images' / 'fixture.iso'
                    target.rename(self.root / 'retained.iso')
                    atomic_file.write_bytes(target, b'unrelated')
                else:
                    parent.rename(self.root / 'retained-allocation')
                    parent.mkdir()
                    atomic_file.write_bytes(parent / 'unrelated', b'unrelated')
                    target = parent / 'unrelated'
                result = self.program(RETIRE, request, check=False)
                self.assertNotEqual(result.returncode, 0)
                self.assertEqual(target.read_bytes(), b'unrelated')
                shutil.rmtree(parent)
                retained = self.root / 'retained-allocation'
                if retained.exists():
                    shutil.rmtree(retained)

    def test_a_retained_loop_or_missing_creation_receipt_prevents_image_unlink(self):
        request = self.allocated_image()
        loop = self.root / 'sys-class' / 'loop0' / 'loop'
        loop.mkdir(parents=True)
        atomic_file.write_text(loop / 'backing_file', GUEST_ROOT + '/images/fixture.iso')
        image = self.root / 'allocation' / 'images' / 'fixture.iso'
        result = self.program(RETIRE, request, check=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertTrue(image.exists())
        (loop / 'backing_file').unlink()
        request['image'] = None
        result = self.program(RETIRE, request, check=False)
        self.assertNotEqual(result.returncode, 0)
        self.assertTrue(image.exists())

    def format_request(self):
        device = self.root / 'device'
        atomic_file.write_bytes(device, b'blank medium')
        value = device.stat()
        return {'serial': 'sd-' + '2' * 17,
            'kernel': {'device': '/dev/fixture', 'major': 8, 'minor': 16,
                       'inode': [value.st_dev, value.st_ino]},
            'attachment': {'service': '1' * 32, 'hardware': 'drives/Fixture', 'arrival': 1},
            'uid': os.getuid(), 'gid': os.getgid(), 'seconds': 5}

    def test_formatting_keeps_the_admitted_descriptor_even_when_the_path_is_replaced_inside_the_tool(self):
        request = self.format_request()
        self.assertTrue(self.run_json(FORMAT, request, fault='replace-during-tool')['formatted'])
        self.assertTrue((self.root / 'retained-device').read_bytes().startswith(b'formatted'))
        self.assertEqual((self.root / 'device').read_bytes(), b'unrelated replacement')
        call = self.read_json('tool-called')
        self.assertEqual(call['arguments'][-1], '/proc/self/fd/' + str(call['descriptor']))

    def test_a_format_request_carries_what_is_left_of_the_operation_whatever_its_length(self):
        # The host passes the operation's remaining deadline, which on a busy machine is longer than any written
        # number; the program bounds its own steps by it and refuses only a deadline that is no deadline.
        request = dict(self.format_request(), seconds=600.0)
        self.assertTrue(self.run_json(FORMAT, request)['formatted'])
        for seconds in (0, -1, float('inf'), 'soon'):
            with self.subTest(seconds=seconds):
                result = self.program(FORMAT, dict(self.format_request(), seconds=seconds), check=False)
                self.assertNotEqual(result.returncode, 0)

    def test_format_precondition_asks_the_service_as_the_desktop_account_and_formats_as_root(self):
        request = self.format_request()
        self.assertTrue(self.run_json(FORMAT, request)['formatted'])
        self.assertEqual(self.read_json('service-peer'), {'euid': request['uid'], 'egid': request['gid']})
        call = self.read_json('tool-called')
        self.assertEqual((call['euid'], call['egid']), (0, 0))

    def test_the_admitted_block_is_held_without_an_exclusive_claim_so_mkfs_can_make_its_own(self):
        self.assertTrue(self.run_json(FORMAT, self.format_request())['formatted'])
        self.assertFalse(self.read_json('tool-called')['exclusive'])
        self.assertTrue((self.root / 'device').read_bytes().startswith(b'formatted'))

    def test_a_replaced_device_before_dispatch_never_reaches_mkfs(self):
        self.assert_format_refused(
            self.format_request(), fault='replace-before-format', expected_device=b'unrelated replacement')
        self.assertEqual((self.root / 'retained-device').read_bytes(), b'blank medium')

    def test_another_usb_serial_is_rejected_before_opened_device_io(self):
        request = self.format_request()
        atomic_file.write_text(self.root / 'usb' / 'serial', 'sd-' + '9' * 17)
        self.assert_format_refused(request)

    def test_an_overlong_or_foreign_namespace_serial_never_reaches_mkfs(self):
        for serial in ['seeddesk-' + '2' * 17, 'xx-' + '2' * 17, 'sd-' + '2' * 16, 'sd-' + '2' * 32]:
            with self.subTest(serial=serial):
                request = self.format_request()
                request['serial'] = serial
                self.assert_format_refused(request)

    def test_partial_service_frames_share_one_deadline_before_any_format_dispatch(self):
        request = self.format_request()
        request['seconds'] = .03
        result = self.assert_format_refused(request, fault='slow-service-frame')
        self.assertIn('format admission deadline expired', result.stderr)
        schedule = self.read_json('service-schedule')
        self.assertEqual(schedule['receives'], 2)
        self.assertLess(schedule['timeouts'][-1], schedule['timeouts'][0])


# What the probe does on the stick, without File Explorer's code: enough for
# the steps around it to be judged on real files. `fault` breaks one claim.
STAND_IN_PROBE = r'''
import json, os, shutil, sys, zipfile
fault = FAULT
request = json.loads(os.environ['SEEDDESK_FILE_OPS_PROBE'])
assert sys.argv[1:] == ['--exact', '--ignored', '--nocapture', '--test-threads=1',
                        'vm_probe::run_one_file_operation'], sys.argv
trash = os.environ['HOME'] + '/.local/share/Trash'
touch = lambda path: os.close(os.open(path, os.O_WRONLY | os.O_CREAT | os.O_EXCL, 0o644))
if request['operation'] == 'copy':
    destination = shutil.copy(request['source'], request['into'])
    if fault == 'copy-leftover':
        touch(os.path.join(request['into'], '.seeddesk-copy-left'))
    answer = {'ok': {'destination': destination, 'metadata_kept': fault == 'metadata-kept'}}
elif request['operation'] == 'move':
    name = os.path.basename(request['source'])
    destination = os.path.join(request['into'], name)
    shutil.copytree(request['source'], destination)
    os.makedirs(trash + '/files', exist_ok=True)
    os.makedirs(trash + '/info', exist_ok=True)
    os.rename(request['source'], trash + '/files/' + name)
    touch(trash + '/info/' + name + '.trashinfo')
    answer = {'ok': {'destination': destination, 'trashed': trash + '/files/' + name,
                     'warning': None, 'metadata_kept': False}}
elif request['operation'] == 'save':
    with open(request['path'], 'w') as stream:
        stream.write(request['text'][:-1] if fault == 'save-short' else request['text'])
    answer = {'ok': {'bytes': len(request['text'].encode())}}
elif request['operation'] == 'compress':
    source = request['source']
    with zipfile.ZipFile(request['archive'], 'x') as archive:
        for name in os.listdir(source):
            archive.write(os.path.join(source, name), os.path.basename(source) + '/' + name)
    answer = {'ok': {'archive': request['archive']}}
elif request['operation'] == 'extract':
    with zipfile.ZipFile(request['archive']) as archive:
        archive.extractall(request['destination'])
    # An archive of one folder becomes that folder, under the name that was asked for.
    inside = os.listdir(request['destination'])
    if len(inside) == 1 and os.path.isdir(os.path.join(request['destination'], inside[0])):
        single = request['destination'] + '.single'
        os.rename(os.path.join(request['destination'], inside[0]), single)
        os.rmdir(request['destination'])
        os.rename(single, request['destination'])
    if fault == 'workspace-leftover':
        os.mkdir(os.path.join(os.path.dirname(request['destination']), '.seeddesk-extract-left'))
    answer = {'ok': {'destination': request['destination']}}
else:
    destination = os.path.join(os.path.dirname(request['path']), request['name'])
    if fault == 'rename-refused':
        answer = {'error': 'Something here is already called ' + request['name'] + '.'}
    else:
        os.rename(request['path'], destination)
        answer = {'ok': {'destination': destination}}
print('test vm_probe::run_one_file_operation ... ')
print('seeddesk-file-ops-probe ' + json.dumps(answer))
'''


class FileOperationsOnTheStick(unittest.TestCase):

    def run_steps(self, fault='none'):
        from vm_acceptance.removable_files import FILE_OPERATION_STEPS

        root = Path(self.enterContext(tempfile.TemporaryDirectory(prefix='file-operations-')))
        home, stick = root / 'home', root / 'stick'
        (home / ('media-' + ALLOCATION)).mkdir(parents=True)
        stick.mkdir()
        atomic_file.write_bytes(stick / 'note', b'arrived')
        probe = root / 'probe'
        atomic_file.write_text(probe, '#!' + sys.executable + '\n' + STAND_IN_PROBE.replace('FAULT', repr(fault)),
                               permissions=0o755)
        request = {'allocation': ALLOCATION, 'mount': {'target': str(stick)}, 'home': str(home),
                   'probe': str(probe), 'seconds': 30}
        prefix = ('import json, os\npublish = lambda value: print(json.dumps(value))\n'
                  'def retained_mount(expected):\n    return os.open(expected["target"], os.O_RDONLY)\n')
        result = subprocess.run([sys.executable, '-c', prefix + FILE_OPERATION_STEPS, json.dumps(request)],
                                text=True, capture_output=True, timeout=30)
        return result, home, stick

    def assert_home_retired(self, home):
        self.assertEqual(list((home / ('media-' + ALLOCATION)).iterdir()), [])
        trash = home / '.local/share/Trash'
        self.assertEqual([path.name for path in trash.rglob('*') if path.is_file()] if trash.exists() else [], [])

    def test_every_operation_lands_once_and_the_home_side_is_retired(self):
        result, home, stick = self.run_steps()
        self.assertEqual(result.returncode, 0, result.stderr)
        self.assertEqual(json.loads(result.stdout), {'copied': True, 'moved': True, 'renamed': True,
                                                     'saved': True, 'compressed': True, 'extracted': True,
                                                     'move_metadata_kept': False})
        token = ALLOCATION[:8]
        folder = 'moved-' + token
        self.assertEqual(sorted(path.name for path in stick.iterdir()),
                         sorted(['Foto.jpg', 'copied-' + token + '.txt', folder, 'note', 'saved-' + token + '.txt',
                                 'packed-' + token + '.zip', 'unpacked-' + token]))
        self.assertEqual((stick / folder / 'inside.txt').read_bytes(), b'moved onto FAT32\n')
        self.assertEqual((stick / ('saved-' + token + '.txt')).read_bytes(), b'saved again on FAT32\n')
        self.assertEqual((stick / ('unpacked-' + token) / 'inside.txt').read_bytes(),
                         b'moved onto FAT32\n')
        self.assert_home_retired(home)

    def test_each_broken_claim_fails_and_still_retires_the_home_side(self):
        for fault, words in (('metadata-kept', 'permissions and time were not kept'),
                             ('copy-leftover', 'temporary entry'),
                             ('rename-refused', 'rename on the FAT32 stick failed'),
                             ('save-short', 'does not hold the saved text'),
                             ('workspace-leftover', 'temporary entry')):
            with self.subTest(fault=fault):
                result, home, _stick = self.run_steps(fault)
                self.assertNotEqual(result.returncode, 0)
                self.assertIn(words, result.stderr)
                self.assertEqual(result.stdout, '')
                self.assert_home_retired(home)


class FileOperationsProbeStaging(unittest.TestCase):
    def setUp(self):
        self.root = Path(self.enterContext(tempfile.TemporaryDirectory(prefix='file-operations-probe-')))

    def test_only_a_planned_case_that_runs_it_stages_the_recorded_executable(self):
        from vm_acceptance import file_ops_probe
        import test_job_rust

        self.assertTrue(file_ops_probe.required(('guest-preflight', 'removable-media')))
        self.assertFalse(file_ops_probe.required(('guest-preflight', 'sshfs')))
        staged = []
        with self.assertRaisesRegex(RuntimeError, file_ops_probe.BUILD_JOB):
            file_ops_probe.stage(self.root, self.root / 'medium', lambda *pair: staged.append(pair))
        executable = self.root / 'tests-executable'
        atomic_file.write_bytes(executable, b'')
        record = test_job_rust.record_path(self.root, file_ops_probe.RECORD)
        record.parent.mkdir(parents=True)
        atomic_file.write_text(record, json.dumps({'schema': test_job_rust.RECORD_SCHEMA, 'executables': [
            {'package': 'seeddesk-app-file-ops', 'manifest_path': 'Cargo.toml', 'kind': 'lib',
             'name': 'seeddesk_app_file_ops', 'executable': str(executable)}]}))
        file_ops_probe.stage(self.root, self.root / 'medium', lambda *pair: staged.append(pair))
        self.assertEqual(staged, [(executable, self.root / 'medium' / 'seeddesk-file-ops-probe')])

    def test_a_focused_run_builds_it_with_the_jobs_own_command_only_when_planned(self):
        from vm_acceptance import file_ops_probe

        root = Path(__file__).resolve().parents[2]
        definitions = json.loads((root / 'TestJobDefinitions.json').read_text())
        command = next(job['command'] for job in definitions['jobs'] if job['id'] == file_ops_probe.BUILD_JOB)
        with mock.patch('subprocess.run', return_value=subprocess.CompletedProcess([], 0)) as run:
            self.assertEqual(file_ops_probe.prepare(root, 'desktop', 'sshfs'), 0)
            run.assert_not_called()
            self.assertEqual(file_ops_probe.prepare(root, 'desktop', 'removable-media'), 0)
            self.assertEqual(file_ops_probe.prepare(root, 'desktop', ''), 0)
        self.assertEqual([call.args[0] for call in run.call_args_list], [command.split()] * 2)
        job = next(job for job in definitions['jobs'] if job['id'] == 'vm-desktop-removable-media')
        self.assertIn(file_ops_probe.BUILD_JOB, job['depends_on'])
