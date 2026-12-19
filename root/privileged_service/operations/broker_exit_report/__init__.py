"""Fixed broker exit record: which programs held the seat's devices when it ended.

The login's supervisor asks once its broker ended abnormally. The scan runs in
the read-only process-io unit; this root service only keeps the bounded
record under /var/lib/seeddesk/crashes and answers with it. The request names
the broker only as the record's label: the record is the seat's state, and
the caller must be the desktop account inside its recorded login.
"""
from __future__ import annotations

import array
import json
import os
import socket
import stat
import struct
import time

from ...core import (APPLIED, FAILED, HEADER, MALFORMED, NOT_YOURS, SERVICES, Operation,
                     Refused, below, login_scope, unified_group)

DIRECTORY = "/var/lib/seeddesk/crashes"
MAX_BYTES = 131072
MAX_HOLDERS = 512
MAX_RECORDS = 32
RETENTION_SECONDS = 30 * 86400
SEAT_HOLDERS = 7
PAYLOAD = struct.Struct("<iB")


def prepare(request):
    """The exit's status and whether the watchdog ended it, as the supervisor saw it."""
    contents = bytearray()
    while len(contents) < PAYLOAD.size:
        request.deadline.arm(request.stream)
        chunk = request.stream.recv(PAYLOAD.size - len(contents))
        if not chunk:
            raise Refused(MALFORMED)
        contents.extend(chunk)
    status, watchdog = PAYLOAD.unpack(contents)
    if watchdog not in (0, 1):
        raise Refused(MALFORMED)
    return status, bool(watchdog)


def seat_holders(deadline) -> tuple[list[dict], bool]:
    """Ask the process-io unit for the seat's device holders."""
    ours, theirs = socket.socketpair(socket.AF_UNIX, socket.SOCK_STREAM)
    try:
        with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as handoff:
            deadline.arm(handoff)
            handoff.connect(SERVICES["process-io"])
            header = HEADER.pack(b"SDV1", SEAT_HOLDERS, 0, 0)
            handoff.sendmsg([header], [(socket.SOL_SOCKET, socket.SCM_RIGHTS,
                                        array.array("i", [theirs.fileno()]).tobytes())])
        theirs.close()
        answer = bytearray()
        while len(answer) <= MAX_BYTES:
            deadline.arm(ours)
            chunk = ours.recv(65536)
            if not chunk:
                break
            answer.extend(chunk)
    finally:
        ours.close()
        theirs.close()
    if len(answer) > MAX_BYTES or not answer or answer[0] != APPLIED:
        raise Refused(FAILED)
    document = json.loads(answer[1:])
    holders = document["holders"]
    if type(document["complete"]) is not bool or type(holders) is not list or len(holders) > MAX_HOLDERS:
        raise Refused(FAILED)
    return holders, document["complete"]


def quoted(text) -> str:
    output = []
    for byte in str(text).encode("utf-8", "replace")[:64]:
        if byte in b'"\\':
            output.append("\\" + chr(byte))
        elif 32 <= byte <= 126:
            output.append(chr(byte))
        else:
            output.append("?")
    return '"' + "".join(output) + '"'


def render(pid, uid, status, watchdog, holders, complete) -> bytes:
    """The record root's spawner kept: schema 1, exactly as before."""
    signal = status & 127
    code = (status >> 8) & 255 if signal == 0 else None
    entries = []
    for holder in holders[:MAX_HOLDERS]:
        if (type(holder.get("pid")) is not int or type(holder.get("uid")) is not int
                or holder.get("device_kind") not in ("drm", "input")):
            raise Refused(FAILED)
        entries.append('{"pid":%d,"uid":%d,"name":%s,"device_kind":%s}' % (
            holder["pid"], holder["uid"], quoted(holder.get("name", "")), quoted(holder["device_kind"])))
    output = ('{"schema":1,"pid":%d,"uid":%d,"status":%s,"signal":%d,"watchdog":%s,'
              '"holders_complete":%s,"device_holders":[%s]}\n') % (
        pid, uid, "null" if code is None else code, signal, "true" if watchdog else "false",
        "true" if complete and len(holders) <= MAX_HOLDERS else "false", ",".join(entries))
    data = output.encode("ascii")
    if len(data) > MAX_BYTES:
        raise Refused(FAILED)
    return data


def retain(directory: int, keep: int, now: float) -> None:
    records = []
    for name in os.listdir(directory)[:4097]:
        if not name.startswith(("account-exit-", ".account-exit-")):
            continue
        metadata = os.stat(name, dir_fd=directory, follow_symlinks=False)
        if metadata.st_uid == 0 and stat.S_ISREG(metadata.st_mode):
            records.append((metadata.st_mtime, name))
    records.sort()
    excess = max(0, len(records) - keep)
    for index, (modified, name) in enumerate(records):
        if index < excess or now - modified > RETENTION_SECONDS:
            os.unlink(name, dir_fd=directory)


def publish(data: bytes, uid: int, pid: int) -> None:
    directory = os.open(DIRECTORY, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC | os.O_NOFOLLOW)
    try:
        metadata = os.fstat(directory)
        if metadata.st_uid != 0 or metadata.st_mode & 0o077:
            raise Refused(FAILED)
        retain(directory, MAX_RECORDS - 1, time.time())
        nonce = os.urandom(8).hex()
        name = f"account-exit-{uid}-{pid}-{nonce}"
        staged = "." + name
        fd = os.open(staged, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_CLOEXEC | os.O_NOFOLLOW, 0o600,
                     dir_fd=directory)
        try:
            with os.fdopen(fd, "wb") as record:
                os.fchmod(record.fileno(), 0o600)
                record.write(data)
                record.flush()
                os.fsync(record.fileno())
            os.rename(staged, name, src_dir_fd=directory, dst_dir_fd=directory)
            os.fsync(directory)
        except BaseException:
            try:
                os.unlink(staged, dir_fd=directory)
            except OSError:
                pass
            raise
    finally:
        os.close(directory)


def handle(request):
    if request.peer_uid != request.uid:
        raise Refused(NOT_YOURS)
    pid = request.start
    if not 1 < pid < 2**22:
        raise Refused(MALFORMED)
    scope = login_scope(request.uid)
    with open(f"/proc/{request.peer_pid}/cgroup", encoding="ascii") as document:
        group = unified_group(document.read(4096))
    if not below(group, scope):
        raise Refused(NOT_YOURS)
    status, watchdog = request.prepared
    holders, complete = seat_holders(request.deadline)
    data = render(pid, request.uid, status, watchdog, holders, complete)
    publish(data, request.uid, pid)
    return APPLIED, data


OPERATION = Operation(6, handle, start=True, prepare=prepare, seconds=10)
