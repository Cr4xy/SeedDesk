"""Fixed probe operation."""
from __future__ import annotations

import os
from ...core import (
    APPLIED, FAILED, LEAF, Operation, Refused, login_scope,
)
import stat
import struct


def probe(uid):
    login_scope(uid)
    members = os.open("/sys/fs/cgroup" + LEAF + "/cgroup.procs", os.O_WRONLY | os.O_CLOEXEC | os.O_NOFOLLOW)
    try:
        metadata = os.fstat(members)
        if metadata.st_uid != 0 or metadata.st_mode & 0o022:
            raise Refused(FAILED)
    finally:
        os.close(members)
    return struct.pack("<I", uid)


def handle(request):
    return APPLIED, probe(request.uid)


OPERATION = Operation(1, handle)
