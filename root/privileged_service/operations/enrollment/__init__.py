"""Fixed enrollment operation."""
from __future__ import annotations

import os
import stat

from ...core import (
    APPLIED, FAILED, GONE, LEAF, NOT_YOURS, OOM_FLOOR,
    Operation, Refused, lives, login_scope, own_uids,
    pidfd_pid, read_at, target, unified_group,
)


def enroll(fd: int, uid: int, peer_pid: int, peer_uid: int, peer_fd: int | None = None, deadline=None) -> int:
    pid, directory = target(fd, uid, 0)
    try:
        # Every caller may enroll only itself, bound to the accepted connection.
        if (peer_uid != uid or peer_fd is None or not lives(peer_fd)
                or pidfd_pid(peer_fd) != pid or pid != peer_pid or not lives(peer_fd)):
            return NOT_YOURS
        # The person explicitly retained account-wide self-enrollment: SSH,
        # external-terminal gates and parallel logins use this endpoint too.
        # The account broker's adopted login remains the service's lifetime context.
        login_scope(uid)
        # Pin the proc attribute before the numeric cgroup write. A recycled
        # PID never retargets this OOM descriptor to another process.
        oom = os.open("oom_score_adj", os.O_RDWR | os.O_CLOEXEC | os.O_NOFOLLOW, dir_fd=directory)
        try:
            if not lives(fd) or not own_uids(read_at(directory, "status"), uid):
                return GONE
            if deadline is not None:
                deadline.remaining()
            move_background(pid)
            if unified_group(read_at(directory, "cgroup")) != LEAF or not lives(fd):
                return GONE
            os.write(oom, str(OOM_FLOOR).encode())
            os.lseek(oom, 0, os.SEEK_SET)
            if int(os.read(oom, 32)) != OOM_FLOOR:
                return FAILED
            return APPLIED if lives(fd) else GONE
        finally:
            os.close(oom)
    finally:
        os.close(directory)


def move_background(pid: int) -> None:
    members = os.open("/sys/fs/cgroup" + LEAF + "/cgroup.procs", os.O_WRONLY | os.O_CLOEXEC | os.O_NOFOLLOW)
    try:
        metadata = os.fstat(members)
        if metadata.st_uid != 0 or metadata.st_mode & 0o022:
            raise Refused(FAILED)
        os.write(members, f"{pid}\n".encode())
    finally:
        os.close(members)


def handle(request):
    result = enroll(request.fds[0], request.uid, request.peer_pid, request.peer_uid,
                    peer_fd=request.peer_fd, deadline=request.deadline)
    return result, b""


OPERATION = Operation(2, handle, descriptors=(1,), mutation=True,
                      peer_identity=True)
