"""Independent fixtures for the installed privileged implementation."""
import unittest

from privileged_service_fixture import run_isolated_check


class ComponentTests(unittest.TestCase):
    def check(self, module, program):
        run_isolated_check(self, "privileged_service.operations." + module, program)

    def test_kernel_report_classifier_refuses_input_tokens_mixed_and_malformed_descriptors(self):
        self.check('hid_grant.descriptor', r"""
# SeedDesk-authored minimal vendor reports: no third-party descriptor fixtures.
def report(page=b'\x06\x00\xff', usage=b'\x09\x01'):
    return page + usage + b'\xa1\x01\x75\x08\x95\x40\x81\x00\x91\x00\xc0'
safe = report()
assert s.safe_report(safe)
assert s.safe_report(report(b'\x05\x0b'))  # telephone controls are not a keyboard
for dangerous in [report(b'\x05\x07'), report(b'\x05\x0d'), report(b'\x06\xd0\xf1'), *[report(b'\x05\x01', bytes([9, key])) for key in [1, 2, 6, 7]]]:
    assert not s.safe_report(dangerous)
    assert not s.safe_report(safe + dangerous)  # second collection cannot hide
# Extended usage and ranges cannot hide an input/security-token usage.
assert not s.safe_report(report(usage=b'\x0b\x01\x00\xd0\xf1'))
assert not s.safe_report(report(usage=b'\x0b\x06\x00\x01\x00'))
# Kernel concatenates the final page before a Main item, including Collection.
assert not s.safe_report(report(usage=b'\x09\x06\x05\x01'))
assert not s.safe_report(report(usage=b'\x19\x00\x29\x08\x05\x01'))
assert s.safe_report(report(usage=b'\x0b\x06\x00\x00\xff\x05\x01'))
assert not s.safe_report(report(b'\x05\x01', b'\x19\x00\x29\x08'))
assert not s.safe_report(report(usage=b'\x1b\x00\x00\x07\x00\x2b\xff\x00\x07\x00'))
# Global pop restores a previously safe usage page; rejected pages remain
# rejected even if followed by a safe page. Incomplete stacks fail closed.
assert s.safe_report(b'\x06\x00\xff\xa4\x06\x01\xff\xb4' + safe)
for malformed in [b'', b'\xfe\x00\x00', b'\x06\x00', safe[:-1], b'\xb4' + safe, b'\xa4' + safe, safe + b'\xc0', b'\x0c' + safe, report(usage=b'\x29\x02'), safe + b'\xa9\x01', b'\x00' * 4097]:
    assert not s.safe_report(malformed), malformed.hex()
# Every truncation of one report is rejected.
for end in range(len(safe)):
    assert not s.safe_report(safe[:end])
""")

    def test_acl_grants_preserve_every_other_accounts_effective_permissions(self):
        self.check('hid_grant.acl', r"""
uid = 1000
before = s.encode([(s.USER_OBJ, 6, s.UNDEFINED), (s.USER, 7, 2000),
                   (s.GROUP_OBJ, 7, s.UNDEFINED), (s.GROUP, 7, 3000),
                   (s.MASK, 1, s.UNDEFINED), (s.OTHER, 0, s.UNDEFINED)])
planned = s.grant(before, 0o610, uid)
entries = s.decode(planned, 0)
assert (s.USER, 6, uid) in entries
assert all(permissions == 1 for tag, permissions, identifier in entries if tag in (s.USER, s.GROUP_OBJ, s.GROUP) and identifier != uid)
assert s.grant(planned, 0, uid) == planned
# Named entry with dormant rights is granted only its old effective rights + rw.
own = s.encode([(s.USER_OBJ, 6, s.UNDEFINED), (s.USER, 7, uid), (s.GROUP_OBJ, 0, s.UNDEFINED), (s.MASK, 0, s.UNDEFINED), (s.OTHER, 0, s.UNDEFINED)])
assert (s.USER, 6, uid) in s.decode(s.grant(own, 0o600, uid), 0)
# Preserve a concurrent administrator change for another user on withdrawal.
changed = s.encode([(tag, 3 if tag == s.USER and identifier == 2000 else permissions, identifier) for tag, permissions, identifier in entries])
restored = s.decode(s.withdraw_changed(changed, 0o670, uid, before, 0o610, planned), 0)
assert (s.USER, 3, 2000) in restored and not any(tag == s.USER and identifier == uid for tag, _, identifier in restored)
# Their own changed account entry is administrator policy, and is retained.
changed_own = s.encode([(tag, 4 if tag == s.USER and identifier == uid else permissions, identifier) for tag, permissions, identifier in entries])
assert s.withdraw_changed(changed_own, 0o670, uid, before, 0o610, planned) == changed_own
for blob in [b'', b'\0' * 28, before + b'x', s.encode([(s.USER_OBJ, 8, s.UNDEFINED), (s.GROUP_OBJ, 0, s.UNDEFINED), (s.OTHER, 0, s.UNDEFINED)])]:
    expect_raises(ValueError, lambda b=blob: s.decode(b, 0))
""")

    def test_hid_identity_is_kernel_bound_and_rejects_wrong_devices_before_mutation(self):
        self.check('hid_grant', r"""
from privileged_service.core import Deadline, MALFORMED, NOT_YOURS
with tempfile.TemporaryDirectory() as temporary:
    root = make_hid_sysfs(Path(temporary), report=bytes.fromhex('0600ff0901a101750895018100c0'))
    real_open, real_fstat = os.open, os.fstat
    node_fd = real_open(root / 'dev', os.O_RDONLY)
    metadata = SimpleNamespace(st_dev=99, st_ino=88, st_rdev=os.makedev(240, 7), st_uid=0, st_nlink=1, st_mode=stat.S_IFCHR | 0o600)
    def open_kernel(path, *args, **kwargs):
        if str(path).startswith('/sys/dev/char/'):
            assert str(path) == '/sys/dev/char/240:7'
            return real_open(root, *args, **kwargs)
        return real_open(path, *args, **kwargs)
    try:
        with patch.object(s.os, 'open', open_kernel), patch.object(s.os, 'fstat', lambda fd: metadata if fd == node_fd else real_fstat(fd)), \
             patch.object(s, 'host_devtmpfs'), patch.object(s, 'safe_usb'):
            key, kernel = s.validate(node_fd, 0x0e275b3d, Deadline(clock=lambda: 0))
            assert key == [99, 88, os.makedev(240, 7)] and kernel[-1] == 0x0e275b3d
            assert kernel[:2] == [root.stat().st_dev, root.stat().st_ino]
            for product in [0x0e265b3d, 0x0e270000]:
                expect_refused(lambda p=product: s.validate(node_fd, p, Deadline(clock=lambda: 0)), NOT_YOURS)
            for field, value in [('st_uid', 1000), ('st_nlink', 0), ('st_mode', stat.S_IFREG | 0o600)]:
                old = getattr(metadata, field)
                setattr(metadata, field, value)
                expect_refused(lambda: s.validate(node_fd, 0x0e275b3d, Deadline(clock=lambda: 0)), MALFORMED)
                setattr(metadata, field, old)
            write_fixture(root / 'device/report_descriptor', bytes.fromhex('05070906a101750895018100c0'))
            expect_refused(lambda: s.validate(node_fd, 0x0e275b3d, Deadline(clock=lambda: 0)), NOT_YOURS)
            (root / 'subsystem').unlink()
            (root / 'subsystem').symlink_to('/sys/class/input')
            expect_refused(lambda: s.validate(node_fd, 0x0e275b3d, Deadline(clock=lambda: 0)), MALFORMED)
    finally:
        os.close(node_fd)
""")

    def test_pinned_acl_roundtrip_and_reassert_restore_from_reopened_journal(self):
        self.check('hid_grant', r"""
from privileged_service.core import Deadline, APPLIED, FAILED
from privileged_service.operations import hid_revoke as r
with tempfile.TemporaryDirectory() as temporary:
    root = Path(temporary)
    path = root / 'node'; path.touch(mode=0o600)
    fd = os.open(path, os.O_PATH | os.O_NOFOLLOW)
    original = os.fstat(fd)
    key = [original.st_dev, original.st_ino, original.st_rdev]
    kernel = [11, 12, 13, 14, 0x0e275b3d]
    real_fstat = os.fstat
    # Scratch nodes/records belong to the test account. Kernel-node identity
    # validation is independently covered above; only those fixture seams change.
    state = root / 'state'; state.mkdir(mode=0o700)
    open_state = lambda: os.open(state, os.O_RDONLY | os.O_DIRECTORY)
    grant = lambda: s.grant_node(fd, 1000, 0x0e275b3d, Deadline(clock=lambda: 0))
    revoke = lambda: r.revoke_node(fd, 1000, 0x0e275b3d, Deadline(clock=lambda: 0))
    with patch.object(s, 'validate', return_value=(key, kernel)), patch.object(s, 'node_identity', return_value=(key, kernel)), \
         patch.object(r, 'node_identity', return_value=(key, kernel)), patch.object(r, 'host_devtmpfs'), \
         patch.object(s, 'login_scope', return_value='/adopted'), patch.object(s, 'state_directory', side_effect=open_state), \
         patch.object(r, 'state_directory', side_effect=open_state), patch.object(s.os, 'fstat', root_fstat(real_fstat)):
        assert grant() == APPLIED and s.acl.read(f'/proc/self/fd/{fd}') is not None
        # Replace the pathname: all writes and restoration still use the pinned
        # original inode, never the replacement. No raw device open is needed.
        replacement = root / 'replacement'; replacement.touch(mode=0o640)
        path.rename(root / 'original'); replacement.rename(path)
        # The separate revoke module reopens the journal; it has no in-memory grant state.
        assert revoke() == APPLIED and s.acl.read(f'/proc/self/fd/{fd}') is None
        assert real_fstat(fd).st_mode & 0o777 == 0o600 and path.stat().st_mode & 0o777 == 0o640 and list(state.iterdir()) == []
        assert grant() == APPLIED
        os.chmod(root / 'original', 0o600)  # udev overwrites the ACL mask
        assert grant() == APPLIED and revoke() == APPLIED
        assert s.acl.read(f'/proc/self/fd/{fd}') is None and real_fstat(fd).st_mode & 0o777 == 0o600
        # An administrator removes our ACL and restricts the mode. Revoke must
        # preserve that mode, rather than replaying our original group access.
        os.chmod(root / 'original', 0o640)
        assert grant() == APPLIED
        os.removexattr(root / 'original', s.acl.ATTRIBUTE)
        os.chmod(root / 'original', 0o600)
        assert revoke() == APPLIED and s.acl.read(f'/proc/self/fd/{fd}') is None and real_fstat(fd).st_mode & 0o777 == 0o600
        # A pre-existing mask-only extended ACL must be restored byte-for-byte,
        # including dormant group-object rights, rather than reduced to chmod.
        extended = s.acl.encode([(s.acl.USER_OBJ, 6, s.acl.UNDEFINED), (s.acl.GROUP_OBJ, 7, s.acl.UNDEFINED), (s.acl.MASK, 1, s.acl.UNDEFINED), (s.acl.OTHER, 0, s.acl.UNDEFINED)])
        s.acl.write(f'/proc/self/fd/{fd}', extended, 0o610)
        assert s.acl.read(f'/proc/self/fd/{fd}') == extended
        assert grant() == APPLIED and revoke() == APPLIED
        assert s.acl.read(f'/proc/self/fd/{fd}') == extended and real_fstat(fd).st_mode & 0o777 == 0o610
        # A logind/udev ACL edit after planning is retained on both paths;
        # neither refusal retires the journal needed for a later retry.
        actual_read = s.acl.read
        def intervening_edit(callback):
            calls, external = [0], [None]
            def reread(path):
                calls[0] += 1
                if calls[0] == 2:
                    entries = s.acl.decode(actual_read(path), real_fstat(fd).st_mode & 0o777)
                    external[0] = s.acl.encode([(tag, permissions ^ 1 if tag == s.acl.OTHER else permissions, uid) for tag, permissions, uid in entries])
                    s.acl.write(path, external[0], real_fstat(fd).st_mode & 0o777)
                return actual_read(path)
            with patch.object(s.acl, 'read', side_effect=reread):
                expect_refused(callback, FAILED)
            assert actual_read(f'/proc/self/fd/{fd}') == external[0] and len(list(state.iterdir())) == 1
        intervening_edit(grant)
        assert revoke() == APPLIED and grant() == APPLIED
        intervening_edit(revoke)
        assert revoke() == APPLIED and list(state.iterdir()) == []
    os.close(fd)
""")

    def test_hid_operation_packages_and_unit_keep_device_isolation_and_capabilities(self):
        self.check('hid_grant', r"""
from privileged_service.server import load_operations
ops = load_operations()
assert {40, 41} <= set(ops)
for code in (40, 41):
    assert ops[code].descriptors == (1,) and ops[code].nice and not ops[code].start and ops[code].mutation and ops[code].peer_identity
sys.path.insert(0, str(Path(sys.argv[1]) / 'scripts'))
import host_privileged_service as package
import configparser
UNIT = dict(package.POLICY.read(Path(sys.argv[1]).parent, DESKTOP_ACCOUNT="null", DESKTOP_UID="1"))["usr/lib/systemd/system/seeddesk-privileged.service"]
unit = configparser.ConfigParser(interpolation=None, strict=False)
unit.read_string(UNIT)
assert 'PrivateDevices=yes\n' in UNIT
assert unit['Service']['ProtectKernelTunables'] == 'yes' and 'ProtectProc' not in unit['Service']
assert 'CAP_SYS_PTRACE' not in unit['Service']['CapabilityBoundingSet'].split()
assert unit['Service']['ReadWritePaths'] == '/sys/fs/cgroup' and 'RestrictAddressFamilies=AF_UNIX\n' in UNIT
assert 'seeddesk-privileged/hidraw' in unit['Service']['RuntimeDirectory'].split()
assert unit['Service']['RuntimeDirectoryMode'] == '0700' and unit['Service']['RuntimeDirectoryPreserve'] == 'yes'
capabilities = next(line for line in UNIT.splitlines() if line.startswith('CapabilityBoundingSet='))
assert not any(capability in capabilities for capability in ['CAP_FOWNER', 'CAP_SYS_ADMIN', 'CAP_MKNOD'])
""")

    def test_restoration_records_are_bounded_and_expired_requests_do_not_write_acls(self):
        self.check('hid_grant', r"""
from privileged_service.core import Deadline, FAILED
with tempfile.TemporaryDirectory() as temporary:
    root = Path(temporary)
    directory = os.open(root, os.O_RDONLY | os.O_DIRECTORY)
    with patch.object(s, 'STATE', root / 'missing'):
        expect_refused(s.state_directory, FAILED)
    key, uid, kernel = [1, 2, 3], 1000, [11, 12, 13, 14, 0x0e275b3d]
    planned = s.acl.grant(None, 0o600, uid)
    save = lambda: s.save(directory, s.record_name(key), key, uid, kernel, None, 0o600, planned, Deadline(clock=lambda: 0))
    write_fixture(root / 'existing.json', b'already occupied')
    with patch.object(s, 'MAX_RECORDS', 1):
        expect_refused(save, FAILED)
    assert [item.name for item in root.iterdir()] == ['existing.json']
    (root / 'existing.json').unlink()
    with patch.object(s, 'MAX_RECORD', 1):
        expect_refused(save, FAILED)
    assert list(root.iterdir()) == []
    clock = [0.0]
    deadline = Deadline(clock=lambda: clock[0])
    clock[0] = 2.0
    with patch.object(s, 'validate', return_value=(key, kernel)), patch.object(s, 'node_identity', return_value=(key, kernel)), \
         patch.object(s, 'login_scope', return_value='/adopted'), patch.object(s.os, 'fstat', return_value=SimpleNamespace(st_mode=0o600)), \
         patch.object(s.acl, 'read', return_value=None), patch.object(s.acl, 'write') as write, \
         patch.object(s, 'state_directory', side_effect=lambda: os.dup(directory)):
        expect_refused(lambda: s.grant_node(77, uid, 0x0e275b3d, deadline), FAILED)
        write.assert_not_called()
    os.close(directory)
""")

    def test_stale_journals_free_capacity_but_live_or_unreadable_identities_survive_pruning(self):
        self.check('hid_grant', r"""
from contextlib import contextmanager
from privileged_service.core import Deadline, APPLIED
with tempfile.TemporaryDirectory() as temporary:
    root = Path(temporary)
    state = root / 'state'; state.mkdir(mode=0o700)
    tree = make_hid_sysfs(root / 'sysfs', driver=None)
    kernel = [tree.stat().st_dev, tree.stat().st_ino, (tree / 'device').stat().st_dev, (tree / 'device').stat().st_ino, 0x0e275b3d]
    real_open, real_fstat, real_scandir = os.open, os.fstat, os.scandir
    def open_kernel(path, *args, **kwargs):
        if str(path).startswith('/sys/dev/char/'):
            if str(path) == '/sys/dev/char/240:7': return real_open(tree, *args, **kwargs)
            raise FileNotFoundError(errno.ENOENT, 'fixture node removed')
        return real_open(path, *args, **kwargs)
    @contextmanager
    def root_entries(directory):
        class RootEntry:
            def __init__(self, entry): self.name, self.entry = entry.name, entry
            def stat(self, **kwargs): return SimpleNamespace(st_mode=self.entry.stat(**kwargs).st_mode, st_uid=0)
        with real_scandir(directory) as entries:
            yield (RootEntry(entry) for entry in entries)
    directory = real_open(state, os.O_RDONLY | os.O_DIRECTORY)
    clock, uid = Deadline(clock=lambda: 0), 1000
    expected = s.acl.grant(None, 0o600, uid)
    live, stale = [1, 2, os.makedev(240, 7)], [1, 3, os.makedev(240, 8)]
    with patch.object(s.os, 'fstat', root_fstat(real_fstat)), patch.object(s.os, 'open', open_kernel), patch.object(s.os, 'scandir', root_entries):
        s.save(directory, s.record_name(live), live, uid, kernel, None, 0o600, expected, clock)
        s.prune(directory, uid, clock)
        assert (state / s.record_name(live)).exists()  # live identity survives
        with patch.object(s, 'kernel_matches', side_effect=OSError(errno.EIO, 'temporary read failure')):
            s.prune(directory, uid, clock)
        assert (state / s.record_name(live)).exists()
        # A reused kernel number is a positively different inode identity.
        reused = [*kernel]; reused[1] += 1
        reused_key = [1, 4, os.makedev(240, 7)]
        s.save(directory, s.record_name(reused_key), reused_key, uid, reused, None, 0o600, expected, clock)
        s.prune(directory, uid, clock)
        assert not (state / s.record_name(reused_key)).exists() and (state / s.record_name(live)).exists()
        (state / s.record_name(live)).unlink()
        s.save(directory, s.record_name(stale), stale, uid, kernel, None, 0o600, expected, clock)
        node = root / 'node'; node.touch(mode=0o600)
        fd = real_open(node, os.O_PATH | os.O_NOFOLLOW)
        actual = real_fstat(fd)
        key = [actual.st_dev, actual.st_ino, actual.st_rdev]
        # Force capacity admission to do the pruning, independently of startup.
        with patch.object(s, 'MAX_RECORDS', 1), patch.object(s, '_pruned', True), patch.object(s, 'validate', return_value=(key, kernel)), \
             patch.object(s, 'node_identity', return_value=(key, kernel)), patch.object(s, 'login_scope', return_value='/adopted'), \
             patch.object(s, 'state_directory', side_effect=lambda: os.dup(directory)):
            assert s.grant_node(fd, uid, 0x0e275b3d, clock) == APPLIED
        assert not (state / s.record_name(stale)).exists() and (state / s.record_name(key)).exists()
        assert s.acl.read(f'/proc/self/fd/{fd}') == expected
        # Incomplete scratch state never describes an executed ACL mutation.
        pending = state / (s.record_name(stale) + '.pending')
        pending.write_bytes(b'incomplete json')  # atomic-write: exempt deliberately models an interrupted scratch-journal write
        pending.chmod(0o600)
        with patch.object(s, 'kernel_matches', return_value=True):
            s.prune(directory, uid, clock)
        assert not pending.exists() and (state / s.record_name(key)).exists()
        os.close(fd)
    os.close(directory)
""")

    def test_physical_usb_siblings_and_receiver_drivers_refuse_input_without_blocking_declared_devices(self):
        self.check('hid_grant', r"""
import shutil
from privileged_service.core import Deadline, NOT_YOURS
# SeedDesk-authored reports in the shapes real devices present: a vendor-page
# light, a microphone with vendor reports beside telephony controls, a
# vendor-only receiver interface, a boot keyboard and a wheel mouse.
# No product names, serials or device contents are part of the authorization.
light = bytes.fromhex('0642ff0901a10119102930150026ff00750895208100191029309100c0')
microphone = bytes.fromhex('0607ff0901a101850319012920150026ff00750895208100190129209100c0065aff0902a1018507150026ff0075089510b102c0050b0905a101850a150025017501950109208122092f8106950681010508850b091709099502912295069101c0')
vendor = bytes.fromhex('0631ff0901a101850595087508150026ff000901810009019100c0')
keyboard = bytes.fromhex('05010906a101050719e029e71500250175019508810295017508810195057501050819012905910295017503910195067508150025650507190029658100c0')
mouse = bytes.fromhex('05010902a1010901a1000509190129051500250195057501810295017503810105010930093109381581257f750895038106c0c0')
def usb_device(root, name):
    device = root / name; device.mkdir()
    (device / 'subsystem').symlink_to('/sys/bus/usb')
    write_fixture(device / 'uevent', b'DEVTYPE=usb_device\n')
    return device
def interface(physical, index, report, driver='hid-generic'):
    usb = physical / f'{physical.name}:1.{index}'; usb.mkdir()
    (usb / 'subsystem').symlink_to('/sys/bus/usb')
    write_fixture(usb / 'uevent', b'DEVTYPE=usb_interface\n')
    hid = usb / '0003:1234:5678.0001'; hid.mkdir()
    (hid / 'subsystem').symlink_to('/sys/bus/hid')
    (hid / 'driver').symlink_to('/sys/bus/hid/drivers/' + driver)
    write_fixture(hid / 'report_descriptor', report)
    return hid
with tempfile.TemporaryDirectory() as temporary:
    root = Path(temporary)
    interface(usb_device(root, '1-9'), 0, keyboard)
    for name, report in [('1-1', light), ('1-2', microphone)]:
        physical = usb_device(root, name)
        hid = interface(physical, 0, report)
        (hid / 'input/input9').mkdir(parents=True)  # telephony input is allowed
        fd = os.open(hid, os.O_RDONLY | os.O_DIRECTORY)
        try:
            assert s.safe_report(report)
            s.safe_usb(fd, Deadline(clock=lambda: 0))
            # A keyboard on another physical device (even on the same hub)
            # does not invalidate the light or microphone.
            for sibling in [keyboard, mouse, bytes.fromhex('050d0901a101750895018100c0'), bytes.fromhex('06d0f10901a101750895018100c0')]:
                other = interface(physical, 1, sibling)
                expect_refused(lambda: s.safe_usb(fd, Deadline(clock=lambda: 0)), NOT_YOURS)
                shutil.rmtree(other.parent)
        finally:
            os.close(fd)
    physical = usb_device(root, '1-3')
    for driver in s.INPUT_DRIVERS:
        hid = interface(physical, 0, vendor, driver)
        assert s.safe_report(vendor), 'the vendor report alone is insufficient'
        fd = os.open(hid, os.O_RDONLY | os.O_DIRECTORY)
        try:
            expect_refused(lambda: s.safe_usb(fd, Deadline(clock=lambda: 0)), NOT_YOURS)
        finally:
            os.close(fd)
        shutil.rmtree(hid.parent)
""")

    def test_hid_mount_provenance_refuses_foreign_nodes_before_fstat(self):
        self.check('hid_grant', r"""
from privileged_service.core import Deadline, MALFORMED
for mount in [b'42 1 0:9 / /dev rw - fuse.fake fake rw\n',
              b'42 1 0:9 / /dev rw - tmpfs tmpfs rw\n',
              b'42 1 0:9 /subtree /dev rw - devtmpfs devtmpfs rw\n',
              b'99 1 0:9 / /dev rw - devtmpfs devtmpfs rw\n']:
    opened = lambda path, mode, m=mount: io.BytesIO(b'mnt_id:\t42\n' if path == '/proc/self/fdinfo/77' else m)
    with patch('builtins.open', side_effect=opened), patch.object(s.os, 'fstat', side_effect=AssertionError('foreign inode reached fstat')):
        expect_refused(lambda: s.validate(77, 0, Deadline(clock=lambda: 0)), MALFORMED)
mount = b'42 1 0:9 / /dev rw - devtmpfs devtmpfs rw\n'
with patch('builtins.open', side_effect=lambda path, mode: io.BytesIO(b'mnt_id:\t42\n' if 'fdinfo' in path else mount)):
    s.host_devtmpfs(77)
""")

    def test_peer_mount_tables_prove_grant_and_revoke_before_any_inode_access(self):
        self.check('hid_grant', r"""
from privileged_service.core import Deadline, MALFORMED
from privileged_service.operations import hid_revoke as r
request = SimpleNamespace(fds=[77], nice=0x0e275b3d, uid=1000, peer_pid=42, peer_fd=88, deadline=Deadline(clock=lambda: 0))
good = b'77 1 0:9 / /dev rw - devtmpfs devtmpfs rw\n'
# A namespace clone (or whole-devtmpfs bind) can have any mountpoint. Its
# root and filesystem, rather than that caller-controlled name, prove origin.
elsewhere = good.replace(b'/dev', b'/elsewhere')
missing = good.replace(b'77 1', b'99 1')
metadata = SimpleNamespace(st_mode=stat.S_IFCHR | 0o600, st_uid=0, st_nlink=1)
for operation in (s, r):
    for host, peer, allowed in [(good, missing, True), (missing, good, True),
                                (missing, elsewhere, True), (b'', b'', False),
                                (missing, missing, False),
                                (missing, good.replace(b'devtmpfs', b'fuse.fake'), False),
                                (missing, good.replace(b'devtmpfs', b'tmpfs'), False),
                                (missing, good.replace(b' / /dev ', b' /subtree /dev '), False),
                                (missing, good + good, False),
                                (missing, b'x' * (1024 * 1024 + 1), False),
                                (b'x' * (1024 * 1024 + 1), good, False)]:
        opened_paths = []
        def opened(path, mode, h=host, p=peer):
            opened_paths.append(path)
            return io.BytesIO({'/proc/self/fdinfo/77': b'mnt_id:\t77\n', '/proc/1/mountinfo': h, '/proc/42/mountinfo': p}[path])
        def inode_access(*args, **kwargs):
            assert allowed, 'foreign mount reached an inode operation'
            assert '/proc/1/mountinfo' in opened_paths and (host == good or '/proc/42/mountinfo' in opened_paths)
            return metadata
        def identified(*args, **kwargs):
            inode_access()
            return [1, 2, 3], [4, 5, 6, 7, request.nice]
        with patch('builtins.open', side_effect=opened), patch.object(s, 'pidfd_pid', return_value=42), \
             patch.object(s, 'login_scope'), patch.object(s.os, 'fstat', side_effect=inode_access), \
             patch.object(s, 'node_identity', side_effect=identified), patch.object(r, 'node_identity', side_effect=identified):
            if allowed:
                operation.prepare(request)
            else:
                expect_refused(lambda: operation.prepare(request), MALFORMED)
            if host == good:
                assert '/proc/42/mountinfo' not in opened_paths
# Missing/unreadable peer tables cannot add authority; the PID 1 route keeps
# working even when the peer table cannot be inspected.
for host, allowed in [(good, True), (missing, False)]:
    def opened(path, mode, h=host):
        if path == '/proc/42/mountinfo': raise FileNotFoundError(path)
        return io.BytesIO(b'mnt_id:\t77\n' if 'fdinfo' in path else h)
    with patch('builtins.open', side_effect=opened):
        if allowed:
            s.host_devtmpfs(77, 42, request.deadline)
        else:
            expect_refused(lambda: s.host_devtmpfs(77, 42, request.deadline), MALFORMED)
for fdinfo in (b'', b'mnt_id:\t77\nmnt_id:\t77\n', b'x' * 4097):
    with patch('builtins.open', return_value=io.BytesIO(fdinfo)):
        expect_refused(lambda: s.host_devtmpfs(77, 42, request.deadline), MALFORMED)
# A dead or mismatched kernel peer handle never reaches a node operation.
for operation in (s, r):
    with patch.object(s, 'pidfd_pid', side_effect=ProcessLookupError()), patch.object(s, 'host_devtmpfs') as provenance:
        expect_raises(ProcessLookupError, lambda: operation.prepare(request))
        provenance.assert_not_called()
    with patch.object(s, 'pidfd_pid', return_value=43), patch.object(s, 'host_devtmpfs') as provenance:
        expect_refused(lambda: operation.prepare(request), MALFORMED)
        provenance.assert_not_called()
""")

    def test_root_and_account_peers_grant_and_restore_through_namespace_only_mounts(self):
        self.check('hid_grant', r"""
from privileged_service import core as c, server
from privileged_service.core import Deadline, APPLIED
from privileged_service.operations import hid_revoke as r
with tempfile.TemporaryDirectory() as temporary:
    root = Path(temporary)
    tree = make_hid_sysfs(root / 'kernel', uevent=None, report=bytes.fromhex('0600ff0901a101750895018100c0'))
    state = root / 'state'; state.mkdir(mode=0o700)
    node = root / 'node'; node.touch(mode=0o600)
    source = os.open(node, os.O_PATH | os.O_NOFOLLOW)
    real_open, real_fstat = os.open, os.fstat
    local_nodes, held, events, released = set(), [False], [], []
    def acquire(**kwargs):
        assert events[-1] == 'prepared'
        held[0] = True
        return True
    lock = SimpleNamespace(acquire=acquire, release=lambda: held.__setitem__(0, False))
    workers = make_workers(released)
    def opened(path, mode):
        assert not held[0], 'mount provenance read under the mutation lock'
        if path.startswith('/proc/self/fdinfo/'):
            events.append('fdinfo'); return io.BytesIO(b'mnt_id:\t77\n')
        if path == '/proc/1/mountinfo':
            events.append('host'); return io.BytesIO(b'99 1 0:9 / /dev rw - devtmpfs devtmpfs rw\n')
        assert path == '/proc/42/mountinfo'
        events.append('peer'); return io.BytesIO(b'77 1 0:9 / /dev rw - devtmpfs devtmpfs rw\n')
    def metadata(fd):
        actual = real_fstat(fd)
        if fd in local_nodes:
            assert 'peer' in events, 'node inode reached before peer mount proof'
            return SimpleNamespace(st_dev=actual.st_dev, st_ino=actual.st_ino,
                st_rdev=os.makedev(240, 7), st_mode=stat.S_IFCHR | (actual.st_mode & 0o777), st_uid=0, st_nlink=1)
        return SimpleNamespace(st_dev=actual.st_dev, st_ino=actual.st_ino,
            st_mode=actual.st_mode, st_uid=0, st_nlink=actual.st_nlink)
    def received(stream, operations, deadline):
        fd = os.dup(source); local_nodes.add(fd)
        return code, product, 0, [fd]
    def prepared(request, operation):
        result = c.prepare_request(request, operation)
        events.append('prepared')
        return result
    try:
        for peer_uid in (0, 1000):
            for product in (0x0e275b3d, 0x56781234):
                write_fixture(tree / 'device/uevent', ('HID_ID=0003:%08X:%08X\n' % (product & 0xffff, product >> 16)).encode())
                for code, operation in [(40, s.OPERATION), (41, r.OPERATION)]:
                    events.clear(); local_nodes.clear()
                    stream = FakeStream()
                    before = set(os.listdir('/proc/self/fd'))
                    with patch('builtins.open', side_effect=opened), \
                         patch.object(s.os, 'open', side_effect=lambda p, *a, **kw: real_open(tree if str(p) == '/sys/dev/char/240:7' else p, *a, **kw)), \
                         patch.object(s.os, 'fstat', side_effect=metadata), patch.object(s, 'pidfd_pid', return_value=42), \
                         patch.object(s, 'safe_usb'), patch.object(s, 'login_scope'), patch.object(s, 'STATE', str(state)), \
                         patch.object(server, 'receive', side_effect=received), \
                         patch.object(server, 'peer_pidfd', side_effect=lambda st: os.dup(source)) as peer_handle, \
                         patch.object(server, 'prepare_request', side_effect=prepared):
                        server.answer(stream, 1000, (42, peer_uid, peer_uid), {}, lock, workers, Deadline(clock=lambda: 0), {code: operation})
                        peer_handle.assert_called_once_with(stream)
                    assert stream.sent == [bytes([APPLIED])], (code, peer_uid, stream.sent)
                    assert events.count('host') == events.count('peer') == 1
                    assert not held[0] and set(os.listdir('/proc/self/fd')) == before
                    acl = s.acl.read(f'/proc/self/fd/{source}')
                    if code == 40:
                        assert (s.acl.USER, 6, 1000) in s.acl.decode(acl, 0)
                    else:
                        assert acl is None and real_fstat(source).st_mode & 0o777 == 0o600 and list(state.iterdir()) == []
        assert len(released) == 8
    finally:
        os.close(source)
""")

    def test_final_acl_comparison_refuses_intervening_acl_and_mode_edits(self):
        self.check('hid_grant.acl', r"""
before = s.grant(None, 0o600, 1000)
changed = s.grant(before, 0o660, 2000)
with patch.object(s, 'read', return_value=changed), patch.object(s.os, 'stat', return_value=SimpleNamespace(st_mode=0o660)), patch.object(s, 'write') as write:
    expect_refused(lambda: s.write_if_unchanged('/pinned', None, 0o600, before, 0o660), s.FAILED)
    write.assert_not_called()
with patch.object(s, 'read', return_value=before), patch.object(s.os, 'stat', return_value=SimpleNamespace(st_mode=0o600)), patch.object(s, 'write') as write:
    expect_refused(lambda: s.write_if_unchanged('/pinned', None, 0o600, before, 0o660))
    write.assert_not_called()
with patch.object(s, 'read', return_value=before), patch.object(s.os, 'stat', return_value=SimpleNamespace(st_mode=0o660)), patch.object(s, 'write') as write:
    s.write_if_unchanged('/pinned', None, 0o600, before, 0o660)
    write.assert_called_once_with('/pinned', None, 0o600)
""")
