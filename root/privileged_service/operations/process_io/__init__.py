"""Fixed process io operation."""
from __future__ import annotations

import os
import struct

from ...core import (
    APPLIED, BACKGROUND, FAILED, GONE, NOT_YOURS, Operation, Refused, below, io_values,
    lives, login_scope, read_at, stat_fields, target, unified_group,
)


def process_io(fd: int, uid: int, start: int) -> bytes:
    _, directory = target(fd, uid, start)
    try:
        group = unified_group(read_at(directory, "cgroup"))
        if not below(group, BACKGROUND) and not below(group, login_scope(uid)):
            raise Refused(NOT_YOURS)
        document = read_at(directory, "io")
        # Unlike the census's missing-byte/observed-wait entry, the fresh
        # counter operation explicitly reports an unreadable/malformed file.
        for name in ("read_bytes", "write_bytes"):
            value = next((line.partition(":")[2].strip() for line in document.splitlines()
                          if line.startswith(name + ":")), "")
            if not value.isascii() or not value.isdecimal() or int(value) >= 2**64:
                raise Refused(FAILED)
        values = io_values(document)
        observed_start = stat_fields(read_at(directory, "stat"))[0]
        if not lives(fd) or (start and observed_start != start):
            raise Refused(GONE)
        return struct.pack("<QQQQ", observed_start, values["read_bytes"], values["write_bytes"], values["cancelled_write_bytes"])
    finally:
        os.close(directory)


def handle(request):
    return APPLIED, process_io(request.fds[0], request.uid, request.start)


OPERATION = Operation(5, handle, descriptors=(1,), start=True, service="process-io")
