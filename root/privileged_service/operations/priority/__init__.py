"""Fixed priority operation."""
from __future__ import annotations

import os

from ...core import (
    APPLIED, BACKGROUND, BACKGROUND_WORK, FAILED, GONE, HIGHEST_NICE, LOWEST_NICE,
    MALFORMED, NOT_YOURS, Operation, below, lives, own_uids, read_at, stat_fields,
    target, unified_group,
)

MAX_PRIORITY_THREADS = 4096


def priority(fd: int, uid: int, start: int, nice: int, deadline=None) -> int:
    if not HIGHEST_NICE <= nice <= LOWEST_NICE:
        return MALFORMED
    pid, directory = target(fd, uid, start)
    try:
        if below(unified_group(read_at(directory, "cgroup")), BACKGROUND):
            return BACKGROUND_WORK
        # Deliberately account-wide: user services and parallel logins remain
        # eligible. Both passes and ESRCH handling preserve the old endpoint.
        tasks = os.open("task", os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC, dir_fd=directory)
        try:
            for _ in range(2):
                names = []
                # scandir(fd) duplicates the open directory description and
                # advances its offset. Rewind so the second pass is complete.
                os.lseek(tasks, 0, os.SEEK_SET)
                with os.scandir(tasks) as entries:
                    for entry in entries:
                        if deadline is not None:
                            deadline.remaining()
                        if entry.name.isascii() and entry.name.isdecimal():
                            names.append(entry.name)
                            if len(names) > MAX_PRIORITY_THREADS:
                                return FAILED
                for name in names:
                    if deadline is not None:
                        deadline.remaining()
                    if not lives(fd):
                        return GONE
                    thread = None
                    try:
                        thread = os.open(name, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC | os.O_NOFOLLOW, dir_fd=tasks)
                        if not own_uids(read_at(thread, "status"), uid):
                            return NOT_YOURS
                        before = stat_fields(read_at(thread, "stat"))
                        if before[2] in ("Z", "X", "x") or not lives(fd):
                            continue
                        if deadline is not None:
                            deadline.remaining()
                        os.setpriority(os.PRIO_PROCESS, int(name), nice)
                        after = stat_fields(read_at(thread, "stat"))
                        if after[0] != before[0]:
                            return GONE
                        if after[2] in ("Z", "X", "x"):
                            continue
                    except ProcessLookupError:
                        continue
                    except FileNotFoundError:
                        continue
                    finally:
                        if thread is not None:
                            os.close(thread)
                    if not lives(fd):
                        return GONE
            return APPLIED if lives(fd) else GONE
        finally:
            os.close(tasks)
    finally:
        os.close(directory)


def handle(request):
    return priority(request.fds[0], request.uid, request.start, request.nice, request.deadline), b""


OPERATION = Operation(3, handle, descriptors=(1,), nice=True, start=True, mutation=True,
                      service="priority")
