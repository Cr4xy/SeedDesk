"""Operation 41: withdraw only the service's grant on one pinned HID inode."""
from __future__ import annotations

import os
import stat

from ...core import APPLIED, GONE, FAILED, MALFORMED, Operation, Refused
from ..hid_grant import acl, host_devtmpfs, load, prepare_state, record_name, state_directory, node_identity, prepare_mount


def prepare_node(fd, product, deadline):
    host_devtmpfs(fd, deadline=deadline)
    return node_state(fd, product, deadline)


def node_state(fd, product, deadline):
    """Prepare/recheck only after the pinned mount has been proven."""
    metadata = os.fstat(fd)
    # An unplugged O_PATH handle has no directory entry to grant/restore. Its
    # record can be retired without looking up a now-reused kernel number.
    removed = stat.S_ISCHR(metadata.st_mode) and metadata.st_uid == 0 and metadata.st_nlink == 0
    if removed:
        key, kernel = [metadata.st_dev, metadata.st_ino, metadata.st_rdev], None
    else:
        key, kernel = node_identity(fd, product, deadline, check_report=False)
    deadline.remaining()
    return key, kernel, metadata, removed


def prepare(request):
    prepare_mount(request)
    return node_state(request.fds[0], request.nice, request.deadline)


def revoke_node(fd, uid, product, deadline, prepared=None):
    key, kernel, metadata, removed = prepared or prepare_node(fd, product, deadline)
    directory = state_directory()
    try:
        prepare_state(directory, uid, deadline)
        name = record_name(key)
        record = load(directory, name, key, uid)
        if record is None:
            return GONE if removed else APPLIED
        if not removed and kernel == record[3]:
            before, mode, expected, _ = record
            path = f'/proc/self/fd/{fd}'
            current = acl.read(path)
            current_mode = metadata.st_mode & 0o777
            if current == expected:
                planned, restore_mode = before, mode
            else:
                planned = acl.withdraw_changed(current, current_mode, uid, before, mode, expected)
                restore_mode = current_mode
                if before is None and planned != current:
                    planned, restore_mode = acl.canonical(planned, restore_mode)
            deadline.remaining()
            if node_identity(fd, product, deadline, check_report=False) != (key, kernel):
                raise Refused(MALFORMED)
            if planned != current or (planned is None and metadata.st_mode & 0o777 != restore_mode):
                acl.write_if_unchanged(path, planned, restore_mode, current, current_mode)
                if acl.read(path) != planned or (planned is None and os.fstat(fd).st_mode & 0o777 != restore_mode):
                    raise Refused(FAILED)
        os.unlink(name, dir_fd=directory)
        return GONE if removed else APPLIED
    finally:
        os.close(directory)


def handle(request):
    return revoke_node(request.fds[0], request.uid, request.nice, request.deadline, request.prepared), b''


OPERATION = Operation(41, handle, descriptors=(1,), nice=True, mutation=True, prepare=prepare, peer_identity=True)
