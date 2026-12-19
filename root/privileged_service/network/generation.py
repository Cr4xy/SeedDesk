"""One fixed desktop group; only the socket caller may leave the login scope."""
from __future__ import annotations

import os
import stat
import sys

from ..core import (APPLIED, GONE, NOT_YOURS, Refused, login_scope,
                    read_at, stat_fields, target, unified_group)
from ..operations.dedicated_cores.engine import move
from . import groups

NAME = "seeddesk-generation"


def caller(request, expected_start=0):
    if request.peer_uid != request.uid or request.peer_fd is None:
        raise Refused(NOT_YOURS)
    pid, proc = target(request.peer_fd, request.uid, expected_start)
    try:
        if pid != request.peer_pid:
            raise Refused(GONE)
        scope = login_scope(request.uid)
        if unified_group(read_at(proc, "cgroup")) != scope:
            # Never move an application, another login, or any descendant.
            raise Refused(NOT_YOURS)
        start = stat_fields(read_at(proc, "stat"))[0]
        return scope, start
    finally:
        os.close(proc)


def prepare(request):
    return caller(request)


def create(scope):
    session = os.open(groups.ROOT + scope,
                      os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC | os.O_NOFOLLOW)
    group = -1
    created = False
    try:
        groups.cgroup_directory(session)
        if read_at(session, "cgroup.subtree_control").strip():
            raise ValueError("login scope has enabled subtree controllers")
        try:
            os.mkdir(NAME, 0o755, dir_fd=session)
            created = True
        except FileExistsError:
            pass
        group = os.open(NAME, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC | os.O_NOFOLLOW,
                        dir_fd=session)
        groups.cgroup_directory(group)
        if created:
            # The packaged service has a strict umask. Never repair an
            # existing object's permissions or enable any controller.
            os.fchmod(group, 0o755)
        if stat.S_IMODE(os.fstat(group).st_mode) != 0o755:
            raise ValueError("desktop group must have mode 0755")
        if (read_at(group, "cgroup.subtree_control").strip()
                or read_at(group, "cgroup.type").strip() != "domain"):
            raise ValueError("desktop group has incompatible controllers or type")
        result, group = group, -1
        return result
    except BaseException:
        if created:
            try:
                os.rmdir(NAME, dir_fd=session)
            except OSError:
                pass
        raise
    finally:
        if group >= 0:
            os.close(group)
        os.close(session)


def join(request):
    scope, start = request.prepared
    # Revalidate after waiting for the mutation lock and before creating
    # anything. The peer pidfd is owned by the request until dispatch ends.
    if caller(request, start) != (scope, start):
        raise Refused(GONE)
    group = create(scope)
    proc = None
    try:
        pid, proc = target(request.peer_fd, request.uid, start)
        if pid != request.peer_pid or login_scope(request.uid) != scope:
            raise Refused(GONE)
        # The common checked mover checks UID, source, start ticks and pidfd
        # liveness around cgroup.procs. Its numeric-PID window still applies;
        # no writable root-open descriptor crosses back to the account.
        move(request.peer_fd, proc, scope + "/" + NAME, request.deadline,
             source=scope, uid=request.uid, destination_fd=group)
        return APPLIED, b"", []
    except (OSError, ValueError, Refused) as error:
        print(f"SeedDesk desktop group move refused for caller PID {request.peer_pid}: {error}",
              file=sys.stderr)
        raise
    finally:
        if proc is not None:
            os.close(proc)
        os.close(group)
