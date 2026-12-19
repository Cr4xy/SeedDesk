"""Operation 40: grant only this account access to one safe kernel HID node."""
from __future__ import annotations

import json
import os
import re
import stat

from ...core import APPLIED, FAILED, MALFORMED, NOT_YOURS, Operation, Refused, login_scope, pidfd_pid
from . import acl
from .descriptor import MAX_DESCRIPTOR, safe_report

STATE = '/run/seeddesk-privileged/hidraw'
MAX_RECORDS = 256
MAX_RECORD = 20000
_pruned = False
INPUT_DRIVERS = frozenset(('logitech-djreceiver', 'logitech-hidpp-device', 'logitech-hidpp'))


def host_devtmpfs(fd, peer_pid=None, deadline=None):
    """Prove the pinned mount before an inode operation can reach FUSE."""
    if deadline is not None:
        deadline.remaining()
    with open(f'/proc/self/fdinfo/{fd}', 'rb') as stream:
        data = stream.read(4097)
    matches = re.findall(rb'^mnt_id:\s*([0-9]+)$', data, re.MULTILINE)
    if len(data) > 4096 or len(matches) != 1:
        raise Refused(MALFORMED)
    # Mount IDs are global and the received FD keeps its mount (and ID)
    # alive. Even PID reuse cannot make another mount answer to this ID.
    peers = (1,) if peer_pid is None else (1, peer_pid)
    for pid in peers:
        if deadline is not None:
            deadline.remaining()
        try:
            with open(f'/proc/{pid}/mountinfo', 'rb') as stream:
                mounts = stream.read(1024 * 1024 + 1)
        except OSError:
            continue
        if len(mounts) > 1024 * 1024:
            raise Refused(MALFORMED)
        found = []
        for line in mounts.splitlines():
            before, separator, after = line.partition(b' - ')
            fields, filesystem = before.split(), after.split()
            if fields and fields[0] == matches[0]:
                found.append(bool(separator and len(fields) >= 6 and len(filesystem) >= 3
                                  and fields[3] == b'/' and filesystem[0] == b'devtmpfs'))
        if deadline is not None:
            deadline.remaining()
        if found == [True]:
            return
        if found:
            raise Refused(MALFORMED)
    raise Refused(MALFORMED)


def prepare_mount(request):
    # The dispatcher owns this kernel-bound handle for both root and account
    # brokers. Derive the PID without touching the incoming node's inode.
    if request.peer_fd is None:
        raise Refused(MALFORMED)
    pid = pidfd_pid(request.peer_fd)
    if pid != request.peer_pid:
        raise Refused(MALFORMED)
    host_devtmpfs(request.fds[0], pid, request.deadline)


def safe_usb(hid, deadline):
    """Inspect every HID sibling of this physical USB device, never the hub."""
    current = os.dup(hid)
    try:
        for _ in range(32):
            deadline.remaining()
            subsystem = os.path.basename(os.readlink('subsystem', dir_fd=current))
            if subsystem == 'usb' and b'DEVTYPE=usb_device' in read_kernel(current, 'uevent', 4096).splitlines():
                break
            parent = os.open('..', os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC | os.O_NOFOLLOW, dir_fd=current)
            if inode(parent) == inode(current):
                os.close(parent)
                raise Refused(MALFORMED)
            os.close(current)
            current = parent
        else:
            raise Refused(MALFORMED)
        # Only immediate USB interfaces and their immediate HID children.
        # Nested receiver children are denied by their parent's driver family.
        interfaces = 0
        reports = 0
        with os.scandir(current) as entries:
            for entry in entries:
                deadline.remaining()
                if not re.fullmatch(r'[0-9]+-[0-9.]+:[0-9]+\.[0-9]+', entry.name):
                    continue
                interfaces += 1
                if interfaces > 256:
                    raise Refused(MALFORMED)
                interface = os.open(entry.name, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC | os.O_NOFOLLOW, dir_fd=current)
                try:
                    with os.scandir(interface) as children:
                        for child in children:
                            if not re.fullmatch(r'0003:[0-9A-Fa-f]{4}:[0-9A-Fa-f]{4}\.[0-9A-Fa-f]+', child.name):
                                continue
                            deadline.remaining()
                            reports += 1
                            if reports > 256:
                                raise Refused(MALFORMED)
                            sibling = os.open(child.name, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC | os.O_NOFOLLOW, dir_fd=interface)
                            try:
                                if os.path.basename(os.readlink('subsystem', dir_fd=sibling)) != 'hid':
                                    raise Refused(MALFORMED)
                                driver = os.path.basename(os.readlink('driver', dir_fd=sibling))
                                if driver in INPUT_DRIVERS or not safe_report(read_kernel(sibling, 'report_descriptor', MAX_DESCRIPTOR)):
                                    raise Refused(NOT_YOURS)
                            finally:
                                os.close(sibling)
                finally:
                    os.close(interface)
        if not reports:
            raise Refused(MALFORMED)
    finally:
        os.close(current)


def read_kernel(directory, name, maximum):
    fd = os.open(name, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=directory)
    with os.fdopen(fd, 'rb') as stream:
        data = stream.read(maximum + 1)
    if len(data) > maximum:
        raise Refused(MALFORMED)
    return data


def identity(metadata):
    if not stat.S_ISCHR(metadata.st_mode) or metadata.st_uid != 0 or metadata.st_nlink != 1 or metadata.st_mode & 0o7000:
        raise Refused(MALFORMED)
    return [metadata.st_dev, metadata.st_ino, metadata.st_rdev]


def inode(directory):
    metadata = os.fstat(directory)
    return [metadata.st_dev, metadata.st_ino]


def usb_identity(hid):
    uevent = read_kernel(hid, 'uevent', 4096).decode('ascii')
    identifiers = re.findall(r'^HID_ID=([0-9A-Fa-f]{4}):([0-9A-Fa-f]{8}):([0-9A-Fa-f]{8})$', uevent, re.MULTILINE)
    if len(identifiers) != 1:
        raise Refused(MALFORMED)
    bus, vendor, device = (int(value, 16) for value in identifiers[0])
    if bus != 3 or vendor > 0xffff or device > 0xffff:
        raise Refused(NOT_YOURS)
    return vendor | device << 16


def class_path(rdev):
    return f'/sys/dev/char/{os.major(rdev)}:{os.minor(rdev)}'


def check_class(directory, rdev):
    if os.path.basename(os.readlink('subsystem', dir_fd=directory)) != 'hidraw':
        raise Refused(MALFORMED)
    if read_kernel(directory, 'dev', 64).decode().strip() != f'{os.major(rdev)}:{os.minor(rdev)}':
        raise Refused(MALFORMED)


def validate(fd, product, deadline, check_report=True):
    host_devtmpfs(fd, deadline=deadline)
    return node_identity(fd, product, deadline, check_report)


def node_identity(fd, product, deadline, check_report=True):
    """Recheck identity on a descriptor whose immutable mount is proven."""
    metadata = os.fstat(fd)
    key = identity(metadata)
    # This root-owned kernel path is derived from fstat, never from a caller's
    # path/name. Pin both the hidraw class node and its HID device directory.
    directory = os.open(class_path(metadata.st_rdev), os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC)
    try:
        check_class(directory, metadata.st_rdev)
        hid = os.open('device', os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC, dir_fd=directory)
        try:
            kernel_product = usb_identity(hid)
            if kernel_product != product & 0xffffffff:
                raise Refused(NOT_YOURS)
            kernel = inode(directory) + inode(hid) + [kernel_product]
            if check_report:
                driver = os.path.basename(os.readlink('driver', dir_fd=hid))
                if driver in INPUT_DRIVERS or not safe_report(read_kernel(hid, 'report_descriptor', MAX_DESCRIPTOR)):
                    raise Refused(NOT_YOURS)
                safe_usb(hid, deadline)
            deadline.remaining()
            if identity(os.fstat(fd)) != key:
                raise Refused(MALFORMED)
            # A removed pinned sysfs inode cannot answer its attributes. Read
            # again immediately before allowing the pinned device mutation.
            if read_kernel(directory, 'dev', 64).decode().strip() != f'{os.major(metadata.st_rdev)}:{os.minor(metadata.st_rdev)}':
                raise Refused(MALFORMED)
        finally:
            os.close(hid)
    finally:
        os.close(directory)
    return key, kernel


def kernel_matches(rdev, kernel, deadline):
    """Only an absent or positively different identity permits pruning."""
    directory = os.open(class_path(rdev), os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC)
    try:
        if inode(directory) != kernel[:2]:
            return False
        check_class(directory, rdev)
        hid = os.open('device', os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC, dir_fd=directory)
        try:
            if inode(hid) != kernel[2:4]:
                return False
            deadline.remaining()
            return usb_identity(hid) == kernel[4]
        finally:
            os.close(hid)
    finally:
        os.close(directory)


def state_directory():
    try:
        directory = os.open(STATE, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC | os.O_NOFOLLOW)
    except OSError as error:
        # A broken installation is a visible failure, never "device gone".
        raise Refused(FAILED) from error
    metadata = os.fstat(directory)
    if metadata.st_uid != 0 or metadata.st_mode & 0o777 != 0o700:
        os.close(directory)
        raise Refused(FAILED)
    return directory


def record_name(key):
    return '-'.join(str(value) for value in key) + '.json'


def load(directory, name, key, uid):
    try:
        fd = os.open(name, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=directory)
    except FileNotFoundError:
        return None
    with os.fdopen(fd, 'rb') as stream:
        metadata = os.fstat(stream.fileno())
        if not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != 0 or metadata.st_mode & 0o077:
            raise Refused(FAILED)
        data = stream.read(MAX_RECORD + 1)
    if len(data) > MAX_RECORD:
        raise Refused(FAILED)
    record = json.loads(data)
    if (not isinstance(record, dict)
            or set(record) != {'version', 'key', 'kernel', 'uid', 'before', 'mode', 'expected'}
            or record['version'] != 1 or record['key'] != key or record['uid'] != uid
            or not isinstance(record['kernel'], list) or len(record['kernel']) != 5
            or any(type(value) is not int or not 0 <= value < 2**64 for value in record['kernel'])
            or record['kernel'][4] > 0xffffffff
            or record['before'] is not None and type(record['before']) is not str
            or type(record['expected']) is not str
            or type(record['mode']) is not int or not 0 <= record['mode'] <= 0o777):
        raise Refused(FAILED)
    before = bytes.fromhex(record['before']) if record['before'] is not None else None
    expected = bytes.fromhex(record['expected'])
    acl.decode(before, record['mode'])
    acl.decode(expected, record['mode'])
    return before, record['mode'], expected, record['kernel']


def prune(directory, uid, deadline):
    with os.scandir(directory) as entries:
        count = 0
        for entry in entries:
            deadline.remaining()
            count += 1
            if count > MAX_RECORDS + 1:
                raise Refused(FAILED)
            match = re.fullmatch(r'([0-9]+)-([0-9]+)-([0-9]+)\.json(\.pending)?', entry.name)
            if match is None:
                continue
            key = [int(value) for value in match.groups()[:3]]
            if any(value >= 2**64 for value in key):
                raise Refused(FAILED)
            if match[4]:
                # Under the mutation lock no writer can be using this scratch
                # leaf. It precedes journal commit and every ACL mutation.
                metadata = entry.stat(follow_symlinks=False)
                if not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != 0 or metadata.st_mode & 0o077:
                    raise Refused(FAILED)
                os.unlink(entry.name, dir_fd=directory)
                continue
            record = load(directory, entry.name, key, uid)
            if record is None:
                continue
            try:
                live = kernel_matches(key[2], record[3], deadline)
            except FileNotFoundError:
                live = False
            except (OSError, Refused, ValueError):
                # A temporary/invalid sysfs read is not proof of removal.
                deadline.remaining()
                continue
            if not live:
                os.unlink(entry.name, dir_fd=directory)


def prepare_state(directory, uid, deadline):
    global _pruned
    if not _pruned:
        prune(directory, uid, deadline)
        _pruned = True


def record_count(directory, deadline):
    with os.scandir(directory) as entries:
        count = 0
        for _ in entries:
            deadline.remaining()
            count += 1
            if count >= MAX_RECORDS:
                break
    return count


def save(directory, name, key, uid, kernel, before, mode, expected, deadline):
    if load(directory, name, key, uid) is None:
        if record_count(directory, deadline) >= MAX_RECORDS:
            prune(directory, uid, deadline)
        if record_count(directory, deadline) >= MAX_RECORDS:
            raise Refused(FAILED)
    record = dict(version=1, key=key, kernel=kernel, uid=uid, before=before.hex() if before is not None else None,
                  mode=mode, expected=expected.hex())
    data = json.dumps(record, sort_keys=True).encode()
    if len(data) > MAX_RECORD:
        raise Refused(FAILED)
    # One mutation lock covers every operation. A fixed scratch leaf is safe
    # inside this root-only directory; replace it after a failed older write.
    temporary = name + '.pending'
    try:
        os.unlink(temporary, dir_fd=directory)
    except FileNotFoundError:
        pass
    fd = os.open(temporary, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_CLOEXEC | os.O_NOFOLLOW, 0o600, dir_fd=directory)
    try:
        with os.fdopen(fd, 'wb') as stream:
            stream.write(data)
            stream.flush()
        os.replace(temporary, name, src_dir_fd=directory, dst_dir_fd=directory)
    finally:
        try:
            os.unlink(temporary, dir_fd=directory)
        except FileNotFoundError:
            pass


def prepare(request):
    prepare_mount(request)
    login_scope(request.uid)
    try:
        key, kernel = node_identity(request.fds[0], request.nice, request.deadline)
        return key, kernel, True
    except Refused as error:
        if error.outcome != NOT_YOURS:
            raise
        key, kernel = node_identity(request.fds[0], request.nice, request.deadline, check_report=False)
        return key, kernel, False


def grant_node(fd, uid, product, deadline, prepared=None):
    login_scope(uid)
    try:
        if prepared is None:
            key, kernel = validate(fd, product, deadline)
        else:
            key, kernel, safe = prepared
            if not safe:
                raise Refused(NOT_YOURS)
            if node_identity(fd, product, deadline, check_report=False) != (key, kernel):
                raise Refused(MALFORMED)
    except Refused as error:
        if error.outcome == NOT_YOURS:
            # A now-unsafe descriptor must not retain an earlier service grant.
            # Revoke still checks hidraw type and the exact USB identity, and
            # can only withdraw a root-journaled grant, never add permissions.
            from ..hid_revoke import node_state, revoke_node
            revoke_node(fd, uid, product, deadline, node_state(fd, product, deadline))
        raise
    path = f'/proc/self/fd/{fd}'
    mode = os.fstat(fd).st_mode & 0o777
    current = acl.read(path)
    directory = state_directory()
    try:
        prepare_state(directory, uid, deadline)
        name = record_name(key)
        record = load(directory, name, key, uid)
        before, before_mode = current, mode
        if record is not None:
            old, old_mode, expected, old_kernel = record
            if old_kernel != kernel:
                # A reused node identity must never replay the prior device's
                # ACL. The positively different kernel identity retires it.
                os.unlink(name, dir_fd=directory)
            elif current == expected:
                return APPLIED
            else:
                before = acl.withdraw_changed(current, mode, uid, old, old_mode, expected)
                if old is None and before != current:
                    before, before_mode = acl.canonical(before, before_mode)
        planned = acl.grant(current, mode, uid)
        if planned == current:
            return APPLIED
        # Journal before mutation, so a process death after setxattr retains
        # the exact restoration data. /run is volatile across host reboot,
        # just as devtmpfs is; preserve it across service/broker restarts.
        save(directory, name, key, uid, kernel, before, before_mode, planned, deadline)
        deadline.remaining()
        if node_identity(fd, product, deadline, check_report=False) != (key, kernel):
            raise Refused(MALFORMED)
        acl.write_if_unchanged(path, planned, mode, current, mode)
        if acl.read(path) != planned:
            raise Refused(FAILED)
        return APPLIED
    finally:
        os.close(directory)


def handle(request):
    return grant_node(request.fds[0], request.uid, request.nice, request.deadline, request.prepared), b''


# For HID only, bytes 8..11 are the packed vendor/product pair, not niceness.
OPERATION = Operation(40, handle, descriptors=(1,), nice=True, mutation=True, prepare=prepare, peer_identity=True)
