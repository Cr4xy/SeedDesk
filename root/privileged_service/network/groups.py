"""Root-owned groups below the one adopted login, with no controller changes."""
from __future__ import annotations

import ctypes
import errno
import os
import re
import stat

from ..core import login_scope, read_at

ROOT = "/sys/fs/cgroup"
PARENT = "seeddesk-applications"
PREFIX = "launch-"
MARKER = "user.seeddesk.network-created-v1"
FRONT = "user.seeddesk.front"
MAX_GROUPS = 4096


def identity(fd):
    metadata = os.fstat(fd)
    return metadata.st_dev, metadata.st_ino


# The cgroup2 root as PID 1 mounts it, and the unit's own copies: its
# read-only root and its writable bind of user.slice (ReadWritePaths).
FIXED_MOUNTS = {
    '/proc/1/mountinfo': ((b'/', b'/sys/fs/cgroup'),),
    '/proc/self/mountinfo': ((b'/', b'/sys/fs/cgroup'), (b'/user.slice', b'/sys/fs/cgroup/user.slice')),
}


def fixed_cgroup_mount(fd):
    # Read only procfs bookkeeping before examining a caller's inode. Include
    # the unit's fixed private binds, whose mount IDs differ from PID 1's.
    with open(f'/proc/self/fdinfo/{fd}', 'rb') as stream:
        data = stream.read(4097)
    matches = re.findall(rb'^mnt_id:\s*([0-9]+)$', data, re.MULTILINE)
    if len(data) > 4096 or len(matches) != 1:
        raise ValueError('invalid cgroup descriptor mount identity')
    for path, fixed in FIXED_MOUNTS.items():
        with open(path, 'rb') as stream:
            mounts = stream.read(1024 * 1024 + 1)
        if len(mounts) > 1024 * 1024:
            raise ValueError('oversized fixed mount table')
        found = []
        for line in mounts.splitlines():
            before, separator, after = line.partition(b' - ')
            fields, filesystem = before.split(), after.split()
            if fields and fields[0] == matches[0]:
                found.append(bool(separator and len(fields) >= 6 and len(filesystem) >= 3
                                  and tuple(fields[3:5]) in fixed
                                  and filesystem[0] == b'cgroup2'))
        if found == [True]:
            return
    raise ValueError('descriptor is not on the fixed cgroup2 mount')


def cgroup_directory(fd):
    fixed_cgroup_mount(fd)
    metadata = os.fstat(fd)
    if not stat.S_ISDIR(metadata.st_mode) or metadata.st_uid != 0 or metadata.st_mode & 0o022:
        raise ValueError("control group must be a protected root-owned directory")
    # fstatfs's first field is f_type on the supported Linux architectures.
    result = (ctypes.c_long * 32)()
    libc = ctypes.CDLL(None, use_errno=True)
    if libc.fstatfs(fd, ctypes.byref(result)) != 0:
        code = ctypes.get_errno()
        raise OSError(code, os.strerror(code))
    if result[0] != 0x63677270:
        raise ValueError("descriptor is not on cgroup2")


def parent(uid):
    scope = ROOT + login_scope(uid)
    session = os.open(scope, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC | os.O_NOFOLLOW)
    try:
        cgroup_directory(session)
        created = False
        try:
            os.mkdir(PARENT, 0o755, dir_fd=session)
            created = True
        except FileExistsError:
            pass
        directory = os.open(PARENT, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC | os.O_NOFOLLOW,
                            dir_fd=session)
        try:
            cgroup_directory(directory)
            if created:
                # Keep traversal available despite the unit's strict umask.
                os.fchmod(directory, 0o755)
        except BaseException:
            os.close(directory)
            raise
        return directory, scope + "/" + PARENT
    finally:
        os.close(session)


def create(uid):
    directory, _ = parent(uid)
    group = -1
    name = None
    created = False
    try:
        names = bounded_names(directory)
        serials = [int(name[len(PREFIX):]) for name in names
                   if re.fullmatch(r"launch-[1-9][0-9]{0,19}", name)]
        if len(serials) >= MAX_GROUPS:
            raise OSError(errno.ENOSPC, "application group limit reached")
        serial = max(serials, default=0) + 1
        if serial >= 2**64:
            raise OSError(errno.ENOSPC, "launch identity space exhausted")
        name = PREFIX + str(serial)
        os.mkdir(name, 0o755, dir_fd=directory)
        created = True
        group = os.open(name, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC | os.O_NOFOLLOW,
                        dir_fd=directory)
        cgroup_directory(group)
        os.fchmod(group, 0o755)
        # Protected by the directory's root ownership. An O_PATH handle does
        # not transfer an open-time root write credential for any kernel file.
        # This marker survives component restart without a second state store.
        os.setxattr(group, MARKER, b"created-v1")
        handle = os.open(name, os.O_PATH | os.O_DIRECTORY | os.O_CLOEXEC | os.O_NOFOLLOW,
                         dir_fd=directory)
        if identity(handle) != identity(group):
            os.close(handle)
            raise ValueError("created group identity changed")
        return handle, serial
    except BaseException:
        if created:
            try:
                os.rmdir(name, dir_fd=directory)
            except OSError:
                pass
        raise
    finally:
        if group >= 0:
            os.close(group)
        os.close(directory)


def validate(fd, uid):
    cgroup_directory(fd)
    path = os.readlink(f"/proc/self/fd/{fd}")
    expected = ROOT + login_scope(uid) + "/" + PARENT + "/"
    if not path.startswith(expected) or not re.fullmatch(r"launch-[1-9][0-9]{0,19}", path[len(expected):]):
        raise ValueError("descriptor is not an immediate launch group in the adopted login")
    directory, base = parent(uid)
    group = -1
    name = path[len(expected):]
    try:
        if base + "/" + name != path:
            raise ValueError("adopted login changed")
        group = os.open(name, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC | os.O_NOFOLLOW,
                        dir_fd=directory)
        cgroup_directory(group)
        if identity(group) != identity(fd) or os.getxattr(group, MARKER) != b"created-v1":
            raise ValueError("group is stale or was not created by this component")
        return directory, group, name
    except BaseException:
        if group >= 0:
            os.close(group)
        os.close(directory)
        raise


# The login's account-delegated part, where the broker makes launch groups
# itself and starts its programs in them without root.
DELEGATED_PARENT = "seeddesk/" + PARENT


def validate_delegated(fd, uid):
    """Open, through this unit's own fixed cgroup2 mount, the account-made
    immediate launch group of the adopted login's delegated part that `fd`
    names. The broker opens its groups inside its session view, whose mounts
    are copies with mount IDs of their own, so `fd`'s path only names the
    group: the group is the one this service reopens itself, and `fd` must be
    that same directory. The account owns it; root only attaches counters.
    Returns the service's own descriptor, which the caller closes."""
    path = os.readlink(f"/proc/self/fd/{fd}")
    expected = ROOT + login_scope(uid) + "/" + DELEGATED_PARENT + "/"
    name = path[len(expected):]
    if not path.startswith(expected) or not re.fullmatch(r"launch-[1-9][0-9]{0,19}", name):
        raise ValueError("descriptor is not an immediate launch group of the adopted login's delegated part")
    directory = os.open(ROOT + login_scope(uid), os.O_PATH | os.O_DIRECTORY | os.O_CLOEXEC | os.O_NOFOLLOW)
    try:
        # The group itself is opened for reading: counters attach to it.
        for component, access in [*((part, os.O_PATH) for part in DELEGATED_PARENT.split("/")),
                                  (name, os.O_RDONLY)]:
            step = os.open(component, access | os.O_DIRECTORY | os.O_CLOEXEC | os.O_NOFOLLOW,
                           dir_fd=directory)
            os.close(directory)
            directory = step
        fixed_cgroup_mount(directory)
        metadata = os.fstat(directory)
        if not stat.S_ISDIR(metadata.st_mode) or metadata.st_uid != uid:
            raise ValueError("an adopted launch group must be the account's own directory")
        result = (ctypes.c_long * 32)()
        libc = ctypes.CDLL(None, use_errno=True)
        if libc.fstatfs(directory, ctypes.byref(result)) != 0:
            code = ctypes.get_errno()
            raise OSError(code, os.strerror(code))
        if result[0] != 0x63677270:
            raise ValueError("descriptor is not on cgroup2")
        if identity(directory) != identity(fd):
            raise ValueError("descriptor is not the launch group its path names")
        return directory
    except BaseException:
        os.close(directory)
        raise


def bounded_names(directory):
    names = []
    with os.scandir(directory) as entries:
        for entry in entries:
            if len(names) >= MAX_GROUPS + 128:
                raise OSError(errno.ENOSPC, "application group limit reached")
            names.append(entry.name)
    return names


def created_handles(uid):
    """Recover only protected marker-proven groups after component restart."""
    directory, _ = parent(uid)
    try:
        for name in bounded_names(directory):
            if not re.fullmatch(r"launch-[1-9][0-9]{0,19}", name):
                continue
            handle = os.open(name, os.O_PATH | os.O_DIRECTORY | os.O_CLOEXEC | os.O_NOFOLLOW,
                             dir_fd=directory)
            try:
                parent_fd, group, _ = validate(handle, uid)
            except OSError as error:
                if error.errno not in (errno.ENOENT, errno.ENODATA):
                    raise
            else:
                try:
                    yield group
                finally:
                    os.close(group)
                    os.close(parent_fd)
            finally:
                os.close(handle)
    finally:
        os.close(directory)


def remove(fd, uid):
    directory, group, name = validate(fd, uid)
    try:
        values = dict(line.split() for line in read_at(group, "cgroup.events").splitlines())
        if values.get("populated") != "0":
            raise OSError(errno.EBUSY, "launch group still contains processes")
        # rmdir is the kernel's atomic empty check; a new birth or return makes
        # this fail, never kills a process or changes a CPU policy.
        os.rmdir(name, dir_fd=directory)
    finally:
        os.close(group)
        os.close(directory)


def publish_front(handle, uid):
    """Name only a component-created launch, or clear the fixed login parent."""
    if handle is None:
        directory, _ = parent(uid)
        group, name = -1, None
    else:
        directory, group, name = validate(handle, uid)
    try:
        try:
            previous = os.getxattr(directory, FRONT)
        except OSError as error:
            if error.errno != errno.ENODATA:
                raise
            previous = None
        wanted = name.encode('ascii') if name is not None else None
        if previous == wanted:
            return
        if wanted is None:
            os.removexattr(directory, FRONT)
        else:
            os.setxattr(directory, FRONT, wanted)
    finally:
        if group >= 0:
            os.close(group)
        os.close(directory)
