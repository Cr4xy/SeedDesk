"""Shared kernel identity, bounded protocol and installed-account checks."""
from __future__ import annotations

import array
from dataclasses import dataclass, replace
import errno
import json
import os
from pathlib import Path
import pwd
import re
import select
import socket
import stat
import struct
import sys
import threading
import time
from typing import Callable

CONFIGURATION = "usr/lib/seeddesk/privileged-account-v1.json"
SOCKET_PATH = "/run/seeddesk-privileged/control"
# Clients reach every operation through the root control socket. Operations
# that need no uid 0 run in their own unprivileged units, which receive the
# authenticated connection over these root-only handoff sockets.
SERVICES = {
    "control": SOCKET_PATH,
    "process-io": "/run/seeddesk-privileged/process-io",
    "priority": "/run/seeddesk-privileged/priority",
}
LOGIN_RECORD = "/run/seeddesk/login-session"
BACKGROUND = "/seeddesk-background-work.service"
LEAF = BACKGROUND + "/work"
HIGHEST_NICE, LOWEST_NICE = -10, 19
OOM_FLOOR = 1000
MAX_PROCESSES = 16384
MAX_DOCUMENT = 8 * 1024 * 1024
REQUEST_SECONDS = 1.0
MUTATION_WAIT_SECONDS = 0.25
# Fixed Linux UAPI; the required Python does not export this constant.
SO_PEERPIDFD = 77
HEADER = struct.Struct("<4sB3xiQ")
APPLIED, GONE, NOT_YOURS, BACKGROUND_WORK, MALFORMED, FAILED = range(1, 7)


def read_at(directory: int, name: str, maximum: int = 65536) -> str:
    fd = os.open(name, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=directory)
    with os.fdopen(fd, "rb") as stream:
        contents = stream.read(maximum + 1)
    if len(contents) > maximum:
        raise ValueError("oversized kernel document")
    return contents.decode("utf-8", "replace")


def trusted_metadata(metadata, *, directory: bool = False) -> None:
    expected = stat.S_ISDIR if directory else stat.S_ISREG
    if not expected(metadata.st_mode) or metadata.st_uid != 0 or metadata.st_mode & 0o022:
        raise ValueError("untrusted root record or parent")


def trusted_document(path: str) -> str:
    parent = None
    try:
        if path == LOGIN_RECORD:
            # Opening the protected parent and resolving the leaf against its
            # descriptor also prevents rename/replacement through that parent.
            parent = os.open("/run/seeddesk", os.O_PATH | os.O_DIRECTORY | os.O_CLOEXEC | os.O_NOFOLLOW)
            trusted_metadata(os.fstat(parent), directory=True)
            fd = os.open("login-session", os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW | os.O_NONBLOCK, dir_fd=parent)
        else:
            fd = os.open(path, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW | os.O_NONBLOCK)
        with os.fdopen(fd, "rb") as stream:
            trusted_metadata(os.fstat(stream.fileno()))
            data = stream.read(4097)
        if len(data) > 4096:
            raise ValueError("oversized root record")
        return data.decode()
    finally:
        if parent is not None:
            os.close(parent)


def account_uid() -> int:
    record = json.loads(trusted_document("/" + CONFIGURATION))
    if (set(record) != {"version", "user", "uid"} or type(record["version"]) is not int
            or record["version"] != 1 or type(record["uid"]) is not int
            or not 0 < record["uid"] < 2**32 - 1
            or pwd.getpwnam(record["user"]).pw_uid != record["uid"]
            or pwd.getpwuid(record["uid"]).pw_name != record["user"]):
        raise ValueError("desktop account provenance disagrees with NSS")
    return record["uid"]


def unified_group(document: str) -> str:
    for line in document.splitlines():
        if line.startswith("0::/"):
            return line[3:].strip()
    raise ValueError("no unified process cgroup")


def below(path: str, group: str) -> bool:
    return path == group or path.startswith(group + "/")


def login_scope(uid: int) -> str:
    scope = trusted_document(LOGIN_RECORD).strip()
    pattern = rf"/sys/fs/cgroup/user\.slice/user-{uid}\.slice/session-[A-Za-z0-9]+\.scope"
    if not re.fullmatch(pattern, scope):
        raise ValueError("no adopted login of the installed account")
    # This root record is published only after the spawner's (or legacy broker's) logind verification.
    # Existence prevents a retained record granting access after scope retirement.
    fd = os.open(scope, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC | os.O_NOFOLLOW)
    os.close(fd)
    return scope.removeprefix("/sys/fs/cgroup")


def stat_fields(document: str) -> tuple[int, int, str]:
    fields = document.rsplit(")", 1)[1].split()
    return int(fields[19]), int(fields[39]) if len(fields) > 39 else 0, fields[0]


def own_uids(document: str, uid: int) -> bool:
    for line in document.splitlines():
        if line.startswith("Uid:"):
            fields = line.split()[1:]
            return len(fields) == 4 and all(int(value) == uid for value in fields[:3])
    return False


def pidfd_pid(fd: int) -> int:
    # A numeric FD is local to the service, never supplied as a process number.
    # Validate the kernel object before deriving its PID in this PID namespace.
    if os.readlink(f"/proc/self/fd/{fd}") != "anon_inode:[pidfd]":
        raise ValueError("target descriptor is not a pidfd")
    for line in Path(f"/proc/self/fdinfo/{fd}").read_text().splitlines():
        if line.startswith("Pid:"):
            pid = int(line.split()[1])
            if pid > 1:
                return pid
            raise ProcessLookupError(errno.ESRCH, "target ended")
    raise ValueError("pidfd has no process identity")


def lives(fd: int) -> bool:
    poll = select.poll()
    poll.register(fd, select.POLLIN)
    return not poll.poll(0)


class Refused(Exception):
    def __init__(self, outcome: int):
        self.outcome = outcome


def target(fd: int, uid: int, expected_start: int) -> tuple[int, int]:
    pid = pidfd_pid(fd)
    if not lives(fd):
        raise Refused(GONE)
    directory = os.open(f"/proc/{pid}", os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC | os.O_NOFOLLOW)
    try:
        start, _, state = stat_fields(read_at(directory, "stat"))
        if state in ("Z", "X", "x") or (expected_start and start != expected_start) or not lives(fd):
            raise Refused(GONE)
        status = read_at(directory, "status")
        if not own_uids(status, uid):
            raise Refused(NOT_YOURS)
        if not any(line == f"Tgid:\t{pid}" for line in status.splitlines()):
            raise Refused(MALFORMED)
        return pid, directory
    except BaseException:
        os.close(directory)
        raise


def peer_credentials(stream: socket.socket) -> tuple[int, int, int]:
    # pid_t is signed; uid_t and gid_t are unsigned, including high NSS IDs.
    return struct.unpack("iII", stream.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))


def peer_pidfd(stream: socket.socket) -> int:
    descriptor = stream.getsockopt(socket.SOL_SOCKET, SO_PEERPIDFD)
    try:
        os.set_inheritable(descriptor, False)
    except BaseException:
        os.close(descriptor)
        raise
    return descriptor


class Deadline:
    """One budget from accept through reads, mutation and the final response."""
    def __init__(self, seconds=REQUEST_SECONDS, clock=None):
        self.clock = clock or time.monotonic
        self.ends = self.clock() + seconds

    def remaining(self):
        remaining = self.ends - self.clock()
        if remaining <= 0:
            raise Refused(FAILED)
        return remaining

    def arm(self, stream):
        stream.settimeout(self.remaining())

    def extend(self, seconds):
        """Give an operation that declared a longer budget that budget, from now."""
        self.ends = max(self.ends, self.clock() + seconds)


@dataclass(frozen=True)
class Request:
    uid: int
    peer_pid: int
    peer_uid: int
    stream: socket.socket | None
    fds: list[int]
    nice: int
    start: int
    deadline: Deadline
    cached: dict[int, bytes]
    prepared: object = None
    peer_fd: int | None = None


@dataclass(frozen=True)
class Operation:
    code: int
    handle: Callable[[Request], tuple[int, bytes]]
    descriptors: tuple[int, ...] = (0,)
    nice: bool = False
    start: bool = False
    mutation: bool = False
    sample: Callable[[], bytes] | None = None
    unavailable: Callable[[], bytes] | None = None
    prepare: Callable[[Request], object] | None = None
    peer_identity: bool = False
    service: str = "control"
    # The whole request's budget once its operation is known; only fixed
    # operations that must read many kernel records declare more.
    seconds: float = REQUEST_SECONDS


def prepare_request(request, operation):
    """Finish client-controlled reads before dispatch acquires a mutation lock.

    Handlers have no stream capability. Their payload is owned prepared
    data; the peer pidfd is a separately owned kernel identity, not a socket.
    """
    request.deadline.remaining()
    prepared = operation.prepare(request) if operation.prepare is not None else None
    request.deadline.remaining()
    return replace(request, stream=None, prepared=prepared)


def collect(ancillary, flags: int, fds: list[int]) -> None:
    """Own every received descriptor before refusing a malformed message."""
    foreign = False
    for level, kind, contents in ancillary:
        if level != socket.SOL_SOCKET or kind != socket.SCM_RIGHTS:
            foreign = True
            continue
        descriptors = array.array("i")
        descriptors.frombytes(contents[:len(contents) - len(contents) % descriptors.itemsize])
        fds.extend(descriptors)
    if foreign or flags & (socket.MSG_CTRUNC | socket.MSG_TRUNC):
        raise Refused(MALFORMED)


def decode(data: bytes, fds: list[int], operations: dict[int, Operation]) -> tuple[int, int, int, list[int]]:
    magic, operation, nice, start = HEADER.unpack(data)
    specification = operations.get(operation)
    if (magic != b"SDV1" or data[5:8] != b"\0\0\0" or specification is None
            or len(fds) not in specification.descriptors
            or (not specification.nice and nice)
            or (not specification.start and start)):
        raise Refused(MALFORMED)
    return operation, nice, start, fds


def receive(stream: socket.socket, operations: dict[int, Operation], deadline=None) -> tuple[int, int, int, list[int]]:
    deadline = deadline or Deadline()
    deadline.arm(stream)
    data, ancillary, flags, _ = stream.recvmsg(HEADER.size, socket.CMSG_SPACE(4 * 4), socket.MSG_CMSG_CLOEXEC)
    fds = []
    try:
        collect(ancillary, flags, fds)
        while len(data) < HEADER.size:
            deadline.arm(stream)
            chunk = stream.recv(HEADER.size - len(data))
            if not chunk:
                raise Refused(MALFORMED)
            data += chunk
        deadline.remaining()
        return decode(data, fds, operations)
    except BaseException:
        for fd in fds:
            os.close(fd)
        raise


def take_handoff(handoff: socket.socket, deadline: Deadline) -> tuple[socket.socket, bytes, list[int]]:
    """Receive the control service's header, client connection and target FDs.

    The control service already authenticated the client and validated the
    header; the receiving service repeats both checks on what it received.
    """
    deadline.arm(handoff)
    data, ancillary, flags, _ = handoff.recvmsg(HEADER.size, socket.CMSG_SPACE(4 * 5), socket.MSG_CMSG_CLOEXEC)
    fds = []
    try:
        collect(ancillary, flags, fds)
        if len(data) != HEADER.size or not fds:
            raise Refused(MALFORMED)
        stream = socket.socket(fileno=fds[0])
        fds.pop(0)
        if stream.family != socket.AF_UNIX or stream.type != socket.SOCK_STREAM:
            stream.close()
            raise Refused(MALFORMED)
        return stream, data, fds
    except BaseException:
        for fd in fds:
            os.close(fd)
        raise


def io_values(document: str) -> dict:
    values = dict(read_bytes=0, write_bytes=0, cancelled_write_bytes=0)
    for line in document.splitlines():
        name, _, value = line.partition(":")
        if name in values and value.strip().isascii() and value.strip().isdecimal():
            values[name] = min(int(value), 2**64 - 1)
    return values


def close_stream(stream) -> None:
    try:
        stream.shutdown(socket.SHUT_RDWR)
    except OSError:
        pass
    stream.close()


def try_refuse(stream, outcome: int) -> None:
    """Send one nonblocking refusal byte; a silent peer must not keep a slot."""
    try:
        stream.setblocking(False)
        stream.send(bytes([outcome]))
    except OSError:
        pass


def activated_listener(expected_path: str, *, missing_error: str, endpoint_error: str) -> socket.socket:
    if os.environ.get("LISTEN_PID") != str(os.getpid()) or os.environ.get("LISTEN_FDS") != "1":
        raise ValueError(missing_error)
    listener = socket.socket(fileno=3)
    if listener.getsockname() != expected_path:
        listener.close()
        raise ValueError(endpoint_error)
    return listener


def accept_client(listener, uid, workers, stop, worker_target, worker_args, *,
                  accept_error: str, refuse_error: str, reraise_emfile: bool = False,
                  read_credentials=peer_credentials) -> None:
    try:
        stream, _ = listener.accept()
    except OSError as error:
        print(f"{accept_error}: {error}", file=sys.stderr)
        # Restart frees this process's descriptor table. System-wide ENFILE
        # instead needs capacity elsewhere; restarting repeatedly could exhaust
        # systemd's start limit while the host is still recovering.
        if reraise_emfile and error.errno == errno.EMFILE:
            raise
        stop.wait(0.05)
        return
    deadline = Deadline()
    claimed = False
    try:
        credentials = read_credentials(stream)
        if credentials[1] not in (0, uid) or credentials[0] <= 1:
            stream.setblocking(False)
            stream.send(bytes([NOT_YOURS]))
            return
        if not workers.acquire(blocking=False):
            stream.setblocking(False)
            stream.send(bytes([FAILED]))
            return
        claimed = True
        worker = threading.Thread(target=worker_target, args=worker_args(stream, credentials, deadline), daemon=True)
        worker.start()
    except (OSError, ValueError, RuntimeError, struct.error) as error:
        print(f"{refuse_error}: {error}", file=sys.stderr)
        if claimed:
            workers.release()
    else:
        # The worker owns both connection and slot only after start succeeded.
        stream = None
    finally:
        if stream is not None:
            close_stream(stream)


def dispatch_request(stream, uid, credentials, cached, mutation, workers, deadline, operations, *,
                     send_reply, service="control", received=None, on_delegate=None,
                     always_lock=False, with_descriptors=False, extra_errors=(),
                     gone_errors=(ProcessLookupError, FileNotFoundError), refusal_log=None,
                     read_request=receive, read_peer_pidfd=peer_pidfd, prepare=prepare_request) -> None:
    fds, outgoing, peer_fd, delegated = [], [], None, False
    try:
        pid, peer_uid, _ = credentials
        operation, nice, start, fds = received if received is not None else read_request(stream, operations, deadline)
        specification = operations[operation]
        if specification.seconds > REQUEST_SECONDS:
            deadline.extend(specification.seconds)
        if on_delegate is not None and specification.service != service:
            on_delegate(stream, operation, nice, start, fds, specification.service, deadline)
            delegated = True
            return
        if specification.peer_identity:
            peer_fd = read_peer_pidfd(stream)
        request = prepare(Request(uid, pid, peer_uid, stream, fds, nice, start,
                                  deadline, cached, peer_fd=peer_fd), specification)
        if always_lock or specification.mutation:
            if not mutation.acquire(timeout=min(MUTATION_WAIT_SECONDS, deadline.remaining())):
                raise Refused(FAILED)
            try:
                deadline.remaining()
                reply = specification.handle(request)
            finally:
                mutation.release()
        else:
            deadline.remaining()
            reply = specification.handle(request)
        result, payload, outgoing = reply if with_descriptors else (*reply, [])
        send_reply(stream, result, payload, outgoing, deadline)
    except (Refused, OSError, ValueError, IndexError, KeyError, *extra_errors) as error:
        outcome = error.outcome if isinstance(error, Refused) else GONE if isinstance(error, gone_errors) else FAILED
        if refusal_log is not None:
            print(f"{refusal_log}: {error}", file=sys.stderr)
        try_refuse(stream, outcome)
    finally:
        try:
            for fd in (*fds, *outgoing, *([peer_fd] if peer_fd is not None else [])):
                try:
                    os.close(fd)
                except OSError:
                    pass
        finally:
            try:
                # Shutting down a delegated connection would also end the
                # receiving service's reply; only this copy is closed.
                stream.close() if delegated else close_stream(stream)
            finally:
                workers.release()
