"""Fixed cpuset mechanism. CPU choice, reserve size and timing stay in broker.

Only this package names partitions. Incoming processes require account uids;
release operates on the recorded group's members, including children born
there after sudo. No request contains a destination, path or account.
"""
from __future__ import annotations

from contextlib import ExitStack, contextmanager
from types import SimpleNamespace
import errno
import json
import os
import re
import stat
import struct
import sys

from ...core import (APPLIED, BACKGROUND, BACKGROUND_WORK, FAILED, GONE,
                     MALFORMED, NOT_YOURS, Deadline, Refused, below, lives, login_scope,
                     own_uids, read_at, stat_fields, target,
                     unified_group)

CGROUP = "/sys/fs/cgroup"
PROCS = "/proc"
STATE = "/run/seeddesk-privileged/dedicated-cores"
CPU_SYSFS = "/sys/devices/system/cpu"
ROLLBACK_SECONDS = 1.0
PREFIX = "seeddesk-dedicated-cores-"
MAX_CPUS = 4096
MAX_RECORDS = 4096
MAX_RECORD_BYTES = 65536
MAX_STATE_BYTES = 4 * 1024 * 1024
MAX_PROCESSES = 16384
PENDING = 9


def number(group):
    match = re.fullmatch(r"/" + PREFIX + r"([1-9][0-9]{0,19})", group)
    return int(match[1]) if match and int(match[1]) < 2**64 else None


def account_slice(uid):
    # The unit mounts system.slice, init.scope and machine.slice read-only,
    # so only processes from the account's own slice can be returned later.
    return f"/user.slice/user-{uid}.slice"


def group_name(handle):
    if not 0 < handle < 2**64:
        raise Refused(MALFORMED)
    return "/" + PREFIX + str(handle)


@contextmanager
def directory(group):
    components = group.split("/")[1:]
    if group != "/" and (not group.startswith("/") or any(not part or part in (".", "..") for part in components)):
        raise Refused(MALFORMED)
    fd = os.open(CGROUP, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC | os.O_NOFOLLOW)
    try:
        for part in ([] if group == "/" else components):
            child = os.open(part, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC | os.O_NOFOLLOW, dir_fd=fd)
            os.close(fd)
            fd = child
        yield fd
    finally:
        os.close(fd)


def root_owned(fd):
    return os.fstat(fd).st_uid == 0


def identity(fd):
    metadata = os.fstat(fd)
    return [metadata.st_dev, metadata.st_ino]


def write(fd, name, contents, deadline):
    deadline.remaining()
    target_fd = os.open(name, os.O_WRONLY | os.O_CLOEXEC | os.O_NOFOLLOW, dir_fd=fd)
    try:
        data = contents.encode()
        if os.write(target_fd, data) != len(data):
            raise OSError(errno.EIO, "short cgroup write")
    finally:
        os.close(target_fd)


def cpu_list(document):
    cpus = set()
    for word in document.strip().split(","):
        if not word:
            if document.strip():
                raise ValueError("invalid CPU list")
            return cpus
        fields = word.split("-")
        if len(fields) > 2 or any(not field.isascii() or not field.isdecimal() for field in fields):
            raise ValueError("invalid CPU list")
        first, last = int(fields[0]), int(fields[-1])
        if last < first or last >= 2**32 or last - first >= MAX_CPUS:
            raise ValueError("oversized CPU range")
        cpus.update(range(first, last + 1))
        if len(cpus) > MAX_CPUS:
            raise ValueError("oversized CPU list")
    return cpus


def format_cpus(cpus):
    return ",".join(str(cpu) for cpu in sorted(cpus))


def read_cpus(group, name="cpuset.cpus.effective"):
    with directory(group) as fd:
        return cpu_list(read_at(fd, name))


def masks(request):
    def receive(length):
        contents = bytearray()
        while len(contents) < length:
            request.deadline.arm(request.stream)
            chunk = request.stream.recv(length - len(contents))
            if not chunk:
                raise Refused(MALFORMED)
            contents.extend(chunk)
        return contents
    result = []
    for _ in range(3):
        count, = struct.unpack("<I", receive(4))
        if count > MAX_CPUS:
            raise Refused(MALFORMED)
        values = struct.unpack("<" + "I" * count, receive(count * 4))
        if list(values) != sorted(set(values)):
            raise Refused(MALFORMED)
        result.append(set(values))
    request.deadline.remaining()
    return result


def state_directory():
    fd = os.open(STATE, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC | os.O_NOFOLLOW)
    metadata = os.fstat(fd)
    if not root_owned(fd) or metadata.st_mode & 0o077:
        os.close(fd)
        raise ValueError("unprotected dedication records")
    return fd


def records(uid, deadline):
    result = {}
    total = 0
    fd = state_directory()
    try:
        for name in os.listdir(fd):
            deadline.remaining()
            if not re.fullmatch(r"[1-9][0-9]{0,19}\.json", name):
                continue
            if len(result) >= MAX_RECORDS:
                raise ValueError("too many dedication records")
            record_fd = os.open(name, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=fd)
            with os.fdopen(record_fd, "rb") as stream:
                metadata = os.fstat(stream.fileno())
                if not root_owned(stream.fileno()) or not stat.S_ISREG(metadata.st_mode) or metadata.st_mode & 0o077:
                    raise ValueError("unprotected dedication record")
                data = stream.read(MAX_RECORD_BYTES + 1)
            total += len(data)
            if len(data) > MAX_RECORD_BYTES or total > MAX_STATE_BYTES:
                raise ValueError("oversized dedication state")
            record = json.loads(data)
            handle = int(name[:-5])
            if (record.get("version") != 1 or record.get("uid") != uid
                    or record.get("handle") != handle or not 0 < handle < 2**64
                    or not isinstance(record.get("origin"), str)
                    or any(not isinstance(record.get(key), list) or len(record[key]) != 2 for key in ("group_identity", "origin_identity"))):
                raise ValueError("invalid dedication provenance")
            result[handle] = record
    finally:
        os.close(fd)
    return result


def publish(record, deadline):
    data = (json.dumps(record, sort_keys=True) + "\n").encode()
    existing = records(record["uid"], deadline)
    existing.pop(record["handle"], None)
    total = sum(len((json.dumps(item, sort_keys=True) + "\n").encode()) for item in existing.values())
    if len(data) > MAX_RECORD_BYTES or total + len(data) > MAX_STATE_BYTES or len(existing) >= MAX_RECORDS:
        raise ValueError("oversized dedication record")
    fd = state_directory()
    temporary = None
    try:
        # One crash leftover, replaced under the service's mutation lock.
        temporary = ".pending"
        out = os.open(temporary, os.O_WRONLY | os.O_CREAT | os.O_TRUNC | os.O_CLOEXEC | os.O_NOFOLLOW | os.O_NONBLOCK, 0o600, dir_fd=fd)
        with os.fdopen(out, "wb") as stream:
            if not root_owned(stream.fileno()) or not stat.S_ISREG(os.fstat(stream.fileno()).st_mode):
                raise ValueError("invalid pending dedication record")
            os.fchmod(stream.fileno(), 0o600)
            stream.write(data)
        deadline.remaining()
        os.replace(temporary, str(record["handle"]) + ".json", src_dir_fd=fd, dst_dir_fd=fd)
        temporary = None
    finally:
        if temporary is not None:
            os.unlink(temporary, dir_fd=fd)
        os.close(fd)


def forget(handle):
    fd = state_directory()
    try:
        try:
            os.unlink(str(handle) + ".json", dir_fd=fd)
        except FileNotFoundError:
            pass
    finally:
        os.close(fd)


def partitions(deadline):
    result = {}
    with directory("/") as root:
        for name in os.listdir(root):
            handle = number("/" + name)
            if handle is None:
                continue
            deadline.remaining()
            if len(result) >= MAX_RECORDS:
                raise ValueError("too many dedication groups")
            with directory("/" + name) as fd:
                if not root_owned(fd):
                    raise Refused(NOT_YOURS)
                state = read_at(fd, "cpuset.cpus.partition").strip()
                if state not in ("root", "member"):
                    raise Refused(FAILED)
                result[handle] = cpu_list(read_at(fd, "cpuset.cpus.effective")) if state == "root" else set()
    return result


def topology(available, held, deadline):
    """The same effective whole SMT cores CoreMap uses, excluding other owners."""
    machine = available | set().union(*held.values())
    if not machine or len(machine) > MAX_CPUS:
        raise Refused(MALFORMED)
    cores = set()
    for cpu in sorted(machine):
        deadline.remaining()
        fd = os.open(f"{CPU_SYSFS}/cpu{cpu}/topology", os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC | os.O_NOFOLLOW)
        try:
            siblings = frozenset(cpu_list(read_at(fd, "thread_siblings_list")) & machine)
        finally:
            os.close(fd)
        if cpu not in siblings or any(siblings & core and siblings != core for core in cores):
            raise Refused(MALFORMED)
        cores.add(siblings)
    reserve = min((len(cores) + 3) // 4, len(cores) // 2)
    return cores, reserve


def core_count(cpus, cores):
    if any(core & cpus and not core <= cpus for core in cores):
        raise Refused(MALFORMED)
    if cpus - set().union(*cores):
        raise Refused(MALFORMED)
    return sum(core <= cpus for core in cores)


def background_plan(cpus, available, held, deadline):
    cores, reserve = topology(available, held, deadline)
    if not cpus or not cpus <= available:
        raise Refused(MALFORMED)
    # No caller can arbitrarily narrow background work, nor expand it onto
    # the desktop reserve. Only which reserve cores move remains broker policy.
    if core_count(available - cpus, cores) != reserve:
        raise Refused(MALFORMED)
    core_count(cpus, cores)


def division(cpus, between, settled, old_handle, deadline):
    available = read_cpus("/")
    held = partitions(deadline)
    old = held.get(old_handle, set())
    available |= old
    cores, reserve = topology(available, held, deadline)
    dedicated = cpus | set().union(*(mask for handle, mask in held.items() if handle != old_handle))
    ceiling = min(len(cores) // 2, max(0, len(cores) - reserve - 1))
    if core_count(dedicated, cores) > ceiling:
        raise Refused(MALFORMED)
    # The root effective list already excludes partitions belonging to other
    # components. Never allocate their CPUs or all of the root's remaining CPUs.
    if (not cpus or not cpus <= available or not available - cpus
            or not between or not settled or not between <= available - old - cpus
            or not settled <= available - cpus):
        raise Refused(MALFORMED)
    core_count(cpus, cores)
    background_plan(settled, available - cpus, held | {old_handle: cpus}, deadline)
    if between != settled - old:
        raise Refused(MALFORMED)
    return held


def confine(cpus, deadline):
    if not cpus or not cpus <= read_cpus("/"):
        raise Refused(MALFORMED)
    with directory(BACKGROUND) as fd:
        write(fd, "cpuset.cpus", format_cpus(cpus), deadline)
        if cpu_list(read_at(fd, "cpuset.cpus.effective")) != cpus:
            raise Refused(FAILED)


def set_partition(fd, cpus, deadline):
    write(fd, "cpuset.cpus", format_cpus(cpus), deadline)
    write(fd, "cpuset.cpus.partition", "root", deadline)
    if read_at(fd, "cpuset.cpus.partition").strip() != "root" or cpu_list(read_at(fd, "cpuset.cpus.effective")) != cpus:
        raise Refused(FAILED)


def move(pidfd, proc, destination, deadline, source=None, uid=None, destination_fd=None, written=None):
    if not lives(pidfd):
        raise Refused(GONE)
    before = stat_fields(read_at(proc, "stat"))[0]
    if uid is not None and not own_uids(read_at(proc, "status"), uid):
        raise Refused(NOT_YOURS)
    if source is not None and unified_group(read_at(proc, "cgroup")) != source:
        raise Refused(GONE)
    # pidfd identity is checked immediately before and after the numeric
    # kernel interface. The accepted numeric-ID window still applies.
    from ...core import pidfd_pid
    pid = pidfd_pid(pidfd)
    def transfer(fd):
        if not lives(pidfd):
            raise Refused(GONE)
        if uid is not None and not own_uids(read_at(proc, "status"), uid):
            raise Refused(NOT_YOURS)
        write(fd, "cgroup.procs", str(pid), deadline)
        if written is not None:
            written()
    if destination_fd is None:
        with directory(destination) as fd:
            transfer(fd)
    else:
        transfer(destination_fd)
    if not lives(pidfd):
        raise Refused(GONE)
    if stat_fields(read_at(proc, "stat"))[0] != before:
        raise Refused(GONE)
    if unified_group(read_at(proc, "cgroup")) != destination:
        # An ending task can remain listed despite a successful kernel write.
        # Release will observe it again and wait; a new dedication must fail.
        if uid is not None:
            raise Refused(GONE)


def descendants(pid, deadline):
    children = {}
    count = 0
    with os.scandir(PROCS) as entries:
        for entry in entries:
            deadline.remaining()
            if not entry.name.isascii() or not entry.name.isdecimal():
                continue
            count += 1
            if count > MAX_PROCESSES:
                raise Refused(FAILED)
            try:
                fd = os.open(entry.path, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC | os.O_NOFOLLOW)
                try:
                    fields = read_at(fd, "stat").rsplit(")", 1)[1].split()
                    children.setdefault(int(fields[1]), []).append(int(entry.name))
                finally:
                    os.close(fd)
            except (OSError, ValueError, IndexError):
                continue
    result, seen, pending = [], {pid}, [pid]
    while pending:
        for child in children.get(pending.pop(), ()):
            if child not in seen:
                seen.add(child)
                result.append(child)
                pending.append(child)
    return result


def follow(pid, uid, group, deadline):
    pidfd = None
    proc = None
    moved = False
    def written():
        nonlocal moved
        moved = True
    try:
        pidfd = os.pidfd_open(pid, 0)
        _, proc = target(pidfd, uid, 0)
        origin = unified_group(read_at(proc, "cgroup"))
        if below(origin, BACKGROUND) or number(origin) is not None or not below(origin, account_slice(uid)):
            return
        move(pidfd, proc, group, deadline, origin, uid, written=written)
    except (OSError, Refused):
        if moved:
            # A post-write refusal detects an uncertain move; abort apply.
            raise
        # Preserve the old two-pass descendant handling: an ending child or
        # one the kernel will not move keeps running where it already was.
        deadline.remaining()
        return
    finally:
        if proc is not None:
            os.close(proc)
        if pidfd is not None:
            os.close(pidfd)


def checked_group(handle, record):
    group = group_name(handle)
    with directory(group) as fd:
        if not root_owned(fd) or identity(fd) != record["group_identity"]:
            raise Refused(NOT_YOURS)
    return group


def apply(request):
    cpus, between, settled = request.prepared
    scope = login_scope(request.uid)
    pid, proc = target(request.fds[0], request.uid, request.start)
    try:
        origin = unified_group(read_at(proc, "cgroup"))
        if below(origin, BACKGROUND):
            raise Refused(BACKGROUND_WORK)
        old_handle = number(origin)
        if old_handle is None and not below(origin, account_slice(request.uid)):
            raise Refused(NOT_YOURS)
        existing = records(request.uid, request.deadline)
        held = division(cpus, between, settled, old_handle, request.deadline)
        if old_handle is not None:
            record = existing.get(old_handle)
            if record is None:
                raise Refused(NOT_YOURS)
            group = checked_group(old_handle, record)
            handle = old_handle
        else:
            if len(existing) >= MAX_RECORDS:
                raise Refused(FAILED)
            with directory(origin) as fd:
                origin_identity = identity(fd)
            handle = next((value for value in range(1, MAX_RECORDS + 1) if value not in existing and value not in held), None)
            if handle is None:
                raise Refused(FAILED)
            group = group_name(handle)
            with directory("/") as root:
                os.mkdir(group[1:], 0o755, dir_fd=root)
            with directory(group) as fd:
                # The unit's 0077 umask protects records, but these kernel
                # directories retain the broker's read-only account access.
                os.fchmod(fd, 0o755)
                group_identity = identity(fd)
            record = dict(version=1, uid=request.uid, handle=handle, origin=origin,
                          origin_identity=origin_identity, group_identity=group_identity,
                          scope=scope, pid=pid, start=request.start)
            # Publish before any cpuset or process mutation. A crash or failed
            # rollback retains enough authority to release the fixed group.
            try:
                publish(record, request.deadline)
            except BaseException:
                with directory("/") as root:
                    os.rmdir(group[1:], dir_fd=root)
                raise
        before = read_cpus(BACKGROUND, "cpuset.cpus")
        old_cpus = held.get(old_handle, set())
        try:
            confine(between, request.deadline)
            with directory(group) as fd:
                set_partition(fd, cpus, request.deadline)
            if old_handle is None:
                move(request.fds[0], proc, group, request.deadline, origin, request.uid)
                for _ in range(2):
                    for child in descendants(pid, request.deadline):
                        follow(child, request.uid, group, request.deadline)
            try:
                confine(settled, request.deadline)
            except (OSError, Refused):
                print("Dedicated-core partition stands; background work retains the narrower CPU list", file=sys.stderr)
            request.deadline.remaining()
            return APPLIED, struct.pack("<Q", handle)
        except (OSError, Refused, ValueError):
            # Rollback has its own short fixed budget, even after the request
            # expired. A failed rollback retains its protected cleanup record.
            rollback = SimpleNamespace(uid=request.uid, deadline=Deadline(
                ROLLBACK_SECONDS, clock=request.deadline.clock))
            try:
                if old_handle is None:
                    release_record(record, rollback, None)
                else:
                    with directory(group) as fd:
                        set_partition(fd, old_cpus, rollback.deadline)
                confine(before, rollback.deadline)
            except (OSError, Refused, ValueError):
                pass
            raise
    finally:
        os.close(proc)


@contextmanager
def destination(record, uid):
    origin = record["origin"]
    with ExitStack() as opened:
        try:
            fd = opened.enter_context(directory(origin))
        except FileNotFoundError:
            fd = None
        if fd is not None and identity(fd) == record["origin_identity"]:
            yield origin, fd
            return
        account = account_slice(uid)
        current = origin.rsplit("/", 1)[0]
        while below(current, account):
            try:
                fd = opened.enter_context(directory(current))
            except FileNotFoundError:
                current = current.rsplit("/", 1)[0]
                continue
            yield current, fd
            return
        scope = login_scope(uid)
        fd = opened.enter_context(directory(scope))
        yield scope, fd


def release_record(record, request, settled):
    handle = record["handle"]
    group = checked_group(handle, record)
    with destination(record, request.uid) as (destination_group, destination_fd), directory(group) as fd:
        members = read_at(fd, "cgroup.procs").splitlines()
        if len(members) > MAX_PROCESSES:
            raise Refused(FAILED)
        for name in members:
            # Leave time for the bounded pending reply instead of consuming
            # the entire request on a large group. The next pass resumes from
            # the kernel's remaining membership list.
            if request.deadline.remaining() < 0.05:
                return PENDING
            if not name.isascii() or not name.isdecimal():
                raise Refused(FAILED)
            pidfd = None
            proc = None
            try:
                pidfd = os.pidfd_open(int(name), 0)
                proc = os.open(f"{PROCS}/{int(name)}", os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC | os.O_NOFOLLOW)
                # This is a group operation: root/mixed-uid children born in
                # this validated group return too. A caller chooses no PID.
                move(pidfd, proc, destination_group, request.deadline, group, destination_fd=destination_fd)
            except ProcessLookupError:
                continue
            except FileNotFoundError:
                if proc is not None and pidfd is not None and lives(pidfd):
                    return PENDING
                continue
            except Refused as error:
                if error.outcome != GONE:
                    raise
            except OSError as error:
                if error.errno in (errno.ENOENT, errno.ENODEV):
                    return PENDING
                raise
            finally:
                if proc is not None:
                    os.close(proc)
                if pidfd is not None:
                    os.close(pidfd)
        if read_at(fd, "cgroup.procs").strip() or "populated 1" in read_at(fd, "cgroup.events").splitlines():
            return PENDING
        write(fd, "cpuset.cpus.partition", "member", request.deadline)
    with directory("/") as root:
        try:
            os.rmdir(group[1:], dir_fd=root)
        except OSError as error:
            if error.errno in (errno.EBUSY, errno.ENOTEMPTY):
                return PENDING
            raise
    forget(handle)
    if settled is not None:
        try:
            confine(settled, request.deadline)
        except (OSError, Refused):
            print("Dedicated cores returned; background work retains the narrower CPU list", file=sys.stderr)
    return APPLIED


def release(request):
    cpus, between, settled = request.prepared
    if cpus:
        raise Refused(MALFORMED)
    login_scope(request.uid)
    record = records(request.uid, request.deadline).get(request.start)
    if record is None:
        # An earlier bounded pass may have removed the group before its
        # final background write was refused. Retrying still restores it.
        with directory("/") as root:
            try:
                os.stat(group_name(request.start)[1:], dir_fd=root, follow_symlinks=False)
            except FileNotFoundError:
                background_plan(settled, read_cpus("/"), partitions(request.deadline), request.deadline)
                confine(settled, request.deadline)
                return APPLIED, b""
        raise Refused(NOT_YOURS)
    group = checked_group(request.start, record)
    held = read_cpus(group)
    available = read_cpus("/") | held
    if not between or not between <= available - held or not settled or not settled <= available:
        raise Refused(MALFORMED)
    remaining = partitions(request.deadline)
    remaining.pop(request.start, None)
    background_plan(settled, available, remaining, request.deadline)
    if between != settled - held:
        raise Refused(MALFORMED)
    confine(between, request.deadline)
    return release_record(record, request, settled), b""


def cleanup_record(request):
    handle = request.start
    group = group_name(handle)
    existing = records(request.uid, request.deadline)
    if handle in existing:
        checked_group(handle, existing[handle])
        return existing[handle]
    # Transition recovery recognizes only the former root broker's exact
    # fixed name class. Account programs cannot create top-level cgroups.
    with directory(group) as fd:
        if not root_owned(fd):
            raise Refused(NOT_YOURS)
        group_identity = identity(fd)
    scope = login_scope(request.uid)
    with directory(scope) as fd:
        origin_identity = identity(fd)
    record = dict(version=1, uid=request.uid, handle=handle, origin=scope,
                  origin_identity=origin_identity, group_identity=group_identity,
                  scope=scope, pid=0, start=0)
    publish(record, request.deadline)
    return record


def return_group(request):
    try:
        record = cleanup_record(request)
    except FileNotFoundError:
        forget(request.start)
        return APPLIED, b""
    return release_record(record, request, None), b""


def recover(request):
    group = group_name(request.start)
    existing = records(request.uid, request.deadline)
    try:
        with directory(group) as fd:
            if not root_owned(fd) or (request.start in existing and identity(fd) != existing[request.start]["group_identity"]):
                raise Refused(NOT_YOURS)
            write(fd, "cgroup.kill", "1", request.deadline)
            if "populated 1" in read_at(fd, "cgroup.events").splitlines():
                return PENDING, b""
            write(fd, "cpuset.cpus.partition", "member", request.deadline)
        with directory("/") as root:
            try:
                os.rmdir(group[1:], dir_fd=root)
            except OSError as error:
                if error.errno in (errno.EBUSY, errno.ENOTEMPTY):
                    return PENDING, b""
                raise
    except FileNotFoundError:
        pass
    forget(request.start)
    return APPLIED, b""


def background(request):
    cpus, unused, other = request.prepared
    if unused or other:
        raise Refused(MALFORMED)
    login_scope(request.uid)
    background_plan(cpus, read_cpus("/"), partitions(request.deadline), request.deadline)
    confine(cpus, request.deadline)
    return APPLIED, b""
