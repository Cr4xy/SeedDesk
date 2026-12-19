"""Best-effort provenance for dependencies added by explicit host setup.

This file never changes the frozen controller installation record. Native
snapshot operations belong to the package backend; the shared policy is the
before/after difference, preserving earlier recorded versions on upgrades.
"""
from __future__ import annotations
from contextlib import contextmanager, ExitStack
import json
import os
from pathlib import Path
import stat
import subprocess
import sys

import publication
import device_groups as host_device_groups
import lock_context

RECORD = Path('/var/lib/seeddesk/host-dependency-packages-v1.json')
LIMIT = 1024 * 1024
OPERATION_LOCK = "/run/lock/seeddesk-run.lock"
ACCOUNT_RECORD = Path('/usr/lib/seeddesk/spawner/account-v1')


def warning(error):
    print(f"SeedDesk warning: newly installed dependencies could not be recorded: {error}. "
          "Installation continues. Uninstall keeps unrecorded dependencies and prints manual review advice.", file=sys.stderr)


def read(path, backend, *, trusted=lambda uid: uid == 0):
    if path == RECORD:
        parent = publication.directory(path.parent, mode=0o711)
        os.close(parent)
    try:
        fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC)
    except FileNotFoundError:
        return {'version': 1, 'backend': backend.id, 'packages': {}}
    with os.fdopen(fd, 'rb') as source:
        info = os.fstat(source.fileno())
        if not stat.S_ISREG(info.st_mode) or not trusted(info.st_uid) or info.st_mode & 0o077:
            raise ValueError('dependency provenance must be a private root-owned regular file')
        data = source.read(LIMIT + 1)
    if len(data) > LIMIT:
        raise ValueError('dependency provenance is too large')
    record = json.loads(data, object_pairs_hook=host_device_groups.unique_object)
    if (not isinstance(record, dict) or set(record) != {'version', 'backend', 'packages'}
            or type(record['version']) is not int or record['version'] != 1
            or record['backend'] != backend.id or not isinstance(record['packages'], dict)
            or len(record['packages']) > 16384):
        raise ValueError('dependency provenance is damaged or unsupported')
    for name, version in record['packages'].items():
        if (not backend.valid_name(name) or name.startswith('seeddesk-host-')
                or not isinstance(version, str) or not backend.valid_version(version)):
            raise ValueError('dependency provenance has an invalid package')
    return record


def newly_automatic(before, after):
    """Snapshots map every present name to (exact version, automatic mark)."""
    return {name: version for name, (version, automatic) in after.items()
            if name not in before and automatic and not name.startswith('seeddesk-host-')}


def save(path, backend, record, *, trusted=lambda uid: uid == 0):
    parent = publication.directory(path.parent, mode=0o711)
    os.close(parent)
    read(path, backend, trusted=trusted)  # Never overwrite damaged or foreign evidence.
    data = json.dumps(record, sort_keys=True) + '\n'
    if len(data.encode()) > LIMIT:
        raise ValueError('dependency provenance is too large')
    publication.write(path, data.encode(), 0o600)


@contextmanager
def operation_lock(setup_uid):
    # The same typed operation lock serializes setup, launches and uninstall.
    with open_operation_lock(setup_uid=setup_uid) as file:
        with lock_context.held_flock(file, lock_context.LockMode.EXCLUSIVE,
                                    purpose=lock_context.LockPurpose.LAUNCHER_LAUNCH,
                                    on_wait=lambda: print('Waiting for SeedDesk host setup or uninstall.', flush=True)):
            lock_context.publish_exclusive_context(file.fileno(), lock_context.LockPurpose.LAUNCHER_LAUNCH)
            yield


def installed_account(record=None, *, anchor=Path('/'), owner=0):
    """The installed desktop account's UID, or None before the package has
    installed its record on a fresh host."""
    record = Path(ACCOUNT_RECORD if record is None else record)
    try:
        parent = publication.directory(record.parent, owner=owner, anchor=anchor, create=False)
    except FileNotFoundError:
        return None
    try:
        fd = os.open(record.name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC, dir_fd=parent)
    except FileNotFoundError:
        return None
    finally:
        os.close(parent)
    with os.fdopen(fd, 'rb') as source:
        info = os.fstat(source.fileno())
        if not stat.S_ISREG(info.st_mode) or info.st_uid != owner or info.st_mode & 0o022:
            raise ValueError("SeedDesk's installed account record is not a protected root-owned file.")
        data = source.read(1025)
    fields = data.split(b'\n')
    if (len(data) > 1024 or len(fields) != 4 or fields[0] != b'1' or not fields[1] or fields[3]
            or not fields[2].isdigit() or not fields[2].isascii() or not 0 < int(fields[2]) < 2**32):
        raise ValueError("SeedDesk's installed account record is damaged.")
    return int(fields[2])


def lock_handover(owner, account, installed):
    """Whom to hand an existing lock owned by `owner` to, if anyone. Setup
    gives it to the account it installs for, from root or from the account
    installed before. Anyone else could hold the lock for ever and write the
    acquisition record readers show, so another owner's lock is refused and
    never locked, changed or removed. Without an account only root's is used."""
    if owner == account:
        return None
    if owner == 0 or (account is not None and owner == installed):
        return account
    raise ValueError(f"SeedDesk's operation lock belongs to another account (UID {owner}), so setup "
                     f"cannot use it. Restart the computer, or remove {OPERATION_LOCK} as root, then try again.")


def open_operation_lock(path=None, *, setup_uid):
    """`setup_uid` is the account setup runs and installs for."""
    installed = installed_account()
    path = Path(OPERATION_LOCK if path is None else path)
    parent = os.open(path.parent, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC)
    try:
        info = os.fstat(parent)
        if not stat.S_ISDIR(info.st_mode) or info.st_uid != 0:
            raise ValueError("SeedDesk's operation lock directory is not root-owned.")
        flags = os.O_RDWR | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC
        # Root must not use O_CREAT for an account-created file in sticky /run/lock.
        try:
            fd = os.open(path.name, flags, dir_fd=parent)
        except FileNotFoundError:
            try:
                fd = os.open(path.name, flags | os.O_CREAT | os.O_EXCL, 0o600, dir_fd=parent)
            except FileExistsError:
                fd = os.open(path.name, flags, dir_fd=parent)
        try:
            info = os.fstat(fd)
            if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
                raise ValueError("SeedDesk's operation lock is not a regular file with one link.")
            # Hand the same inode over in place, owner before mode so the
            # account can open it throughout; neither change disturbs a lock
            # already held on it, by old or new SeedDesk.
            handover = lock_handover(info.st_uid, setup_uid, installed)
            if handover is not None:
                os.fchown(fd, handover, -1)
            if stat.S_IMODE(info.st_mode) != 0o600:
                os.fchmod(fd, 0o600)
            expected = info.st_uid if handover is None else handover
            info = os.fstat(fd)
            if info.st_uid != expected or stat.S_IMODE(info.st_mode) != 0o600:
                raise ValueError("SeedDesk's operation lock did not become private to the desktop account.")
        except BaseException:
            os.close(fd)
            raise
        return os.fdopen(fd, 'r+b')
    finally:
        os.close(parent)


@contextmanager
def transaction(backend, path=RECORD, *, setup_uid=None, operation_locked=False, exclude=()):
    """Record new dependencies; an existing operation-lock holder must not relock.

    Exclude explicit provider replacements whose separate provenance owns their
    reversal. Their newly resolved automatic dependencies still qualify.
    """
    with ExitStack() as stack:
        before = record = None
        if not operation_locked:
            stack.enter_context(operation_lock(setup_uid))
        try:
            record = read(path, backend)
            before = backend.package_snapshot()
        except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as error:
            warning(error)
        try:
            yield
        finally:
            # A failed native transaction may have installed some dependencies.
            # Only the backend's completed installed observations qualify.
            if before is not None:
                try:
                    added = newly_automatic(before, backend.package_snapshot())
                    record['packages'].update({name: version for name, version in added.items()
                                               if name not in exclude})
                    save(path, backend, record)
                except (OSError, ValueError, RuntimeError, subprocess.SubprocessError) as error:
                    warning(error)
