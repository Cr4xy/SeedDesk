"""Linux POSIX ACL planning; no subprocess, libacl dependency or other-user grant."""
from __future__ import annotations

import errno
import os
import struct
from ...core import FAILED, Refused

ATTRIBUTE = 'system.posix_acl_access'
UNDEFINED = 0xffffffff
USER_OBJ, USER, GROUP_OBJ, GROUP, MASK, OTHER = 1, 2, 4, 8, 16, 32
MAX_ACL = 4096


def decode(blob, mode):
    if blob is None:
        return [(USER_OBJ, (mode >> 6) & 7, UNDEFINED),
                (GROUP_OBJ, (mode >> 3) & 7, UNDEFINED), (OTHER, mode & 7, UNDEFINED)]
    if len(blob) < 28 or len(blob) > MAX_ACL or (len(blob) - 4) % 8 or struct.unpack_from('<I', blob)[0] != 2:
        raise ValueError('invalid kernel ACL')
    entries = list(struct.iter_unpack('<HHI', blob[4:]))
    keys = [(tag, identifier) for tag, _, identifier in entries]
    if keys != sorted(set(keys)):
        raise ValueError('unordered or duplicate ACL')
    for tag, permissions, identifier in entries:
        if permissions > 7 or tag not in (USER_OBJ, USER, GROUP_OBJ, GROUP, MASK, OTHER):
            raise ValueError('invalid ACL entry')
        if (tag in (USER, GROUP)) == (identifier == UNDEFINED):
            raise ValueError('invalid ACL identity')
    tags = [tag for tag, _, _ in entries]
    if any(tags.count(tag) != 1 for tag in (USER_OBJ, GROUP_OBJ, OTHER)) or tags.count(MASK) > 1:
        raise ValueError('incomplete ACL')
    if any(tag in (USER, GROUP) for tag in tags) and MASK not in tags:
        raise ValueError('named ACL has no mask')
    return entries


def encode(entries):
    return struct.pack('<I', 2) + b''.join(struct.pack('<HHI', *entry) for entry in sorted(entries, key=lambda item: (item[0], item[2])))


def mask_of(entries):
    return next((permissions for tag, permissions, _ in entries if tag == MASK), 7)


def grant(blob, mode, uid):
    entries = decode(blob, mode)
    mask = mask_of(entries)
    previous = next((permissions & mask for tag, permissions, identifier in entries
                     if tag == USER and identifier == uid), None)
    if previous is not None and previous & 6 == 6:
        return blob
    # Before raising the mask, materialize every other group-class entry's
    # *effective* permissions. Otherwise dormant rights would become active.
    result = []
    for tag, permissions, identifier in entries:
        if tag == MASK or (tag == USER and identifier == uid):
            continue
        if tag in (USER, GROUP_OBJ, GROUP):
            permissions &= mask
        result.append((tag, permissions, identifier))
    result.extend([(USER, (previous or 0) | 6, uid), (MASK, mask | 6, UNDEFINED)])
    return encode(result)


def withdraw_changed(blob, mode, uid, before, before_mode, expected):
    """Respect intervening administrator/udev edits instead of replaying them.

    Only our own unchanged named entry is withdrawn. Other entries and their
    current effective permissions stay untouched. An administrator's changed
    named user entry is left alone as well.
    """
    entries = decode(blob, mode)
    old = decode(before, before_mode)
    ours = next((entry for entry in decode(expected, mode) if entry[0] == USER and entry[2] == uid), None)
    current = next((entry for entry in entries if entry[0] == USER and entry[2] == uid), None)
    if current != ours or current is None:
        return blob
    result = [entry for entry in entries if entry != current]
    prior = next((entry for entry in old if entry[0] == USER and entry[2] == uid), None)
    if prior is not None:
        result.append((USER, prior[1] & mask_of(old) & mask_of(entries), uid))
    return encode(result)


def read(path):
    try:
        blob = os.getxattr(path, ATTRIBUTE)
    except OSError as error:
        if error.errno == errno.ENODATA:
            return None
        raise
    if len(blob) > MAX_ACL:
        raise ValueError('oversized kernel ACL')
    return blob


def write(path, blob, mode):
    # A three-entry ACL is interpreted by the kernel as chmod plus removing
    # the extended ACL. This restores an originally absent ACL AND its mode
    # with one pinned-inode operation; removexattr alone loses the old mask.
    os.setxattr(path, ATTRIBUTE, blob if blob is not None else encode(decode(None, mode)))


def write_if_unchanged(path, blob, mode, previous, previous_mode):
    # POSIX xattrs have no compare-and-swap. Refuse an observed intervening
    # edit; the final check-to-setxattr race with external writers remains.
    if os.stat(path).st_mode & 0o777 != previous_mode or read(path) != previous:
        raise Refused(FAILED)
    write(path, blob, mode)


def canonical(blob, mode):
    entries = decode(blob, mode)
    if any(tag in (USER, GROUP) for tag, _, _ in entries):
        return blob, mode
    permissions = {tag: value for tag, value, _ in entries}
    return None, ((permissions[USER_OBJ] << 6)
                  | ((permissions[GROUP_OBJ] & mask_of(entries)) << 3) | permissions[OTHER])
