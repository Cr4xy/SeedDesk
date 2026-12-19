"""Record a confirmed READY=1 heartbeat for the active archived root state.

The desktop account's ready-build recorder calls this fixed operation after
READY=1. The service writes only inside /var/lib/seeddesk/root-state-heartbeats
(its dedicated StateDirectory) and never modifies /var/lib/seeddesk/root-states.
"""
from __future__ import annotations

from datetime import datetime, timezone
import errno
import fcntl
import json
import os
from pathlib import Path
import re
import stat
import time

from ...core import (
    APPLIED,
    FAILED,
    GONE,
    MALFORMED,
    NOT_YOURS,
    Operation,
    Refused,
    below,
    lives,
    login_scope,
    read_at,
    target,
    unified_group,
)

CURRENT_ROOT_STATE_ID = "/var/lib/seeddesk/current-root-state-id"
ROOT_STATES = "/var/lib/seeddesk/root-states"
HEARTBEATS_DIR = "/var/lib/seeddesk/root-state-heartbeats"
HEARTBEATS_LOCK = "heartbeats.lock"
HEARTBEATS_FILE = "heartbeats-v1.json"
MAX_HEARTBEAT_BYTES = 128 * 1024
MAX_STATES = 64
HEX64 = re.compile(r"[0-9a-f]{64}\Z")


def _unique_object(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise Refused(FAILED)
        result[key] = value
    return result


def prepare(request):
    """Read and validate the 64-byte lowercase ASCII hex root_state_id."""
    contents = bytearray()
    while len(contents) < 64:
        request.deadline.arm(request.stream)
        chunk = request.stream.recv(64 - len(contents))
        if not chunk:
            raise Refused(MALFORMED)
        contents.extend(chunk)
    try:
        root_state_id = contents.decode("ascii")
    except UnicodeDecodeError as error:
        raise Refused(MALFORMED) from error
    if HEX64.fullmatch(root_state_id) is None:
        raise Refused(MALFORMED)
    return root_state_id


def _check_dir_fd(directory: int, owner: int, *, private: bool = False) -> None:
    info = os.fstat(directory)
    mask = 0o077 if private else 0o022
    if not stat.S_ISDIR(info.st_mode) or info.st_uid != owner or info.st_mode & mask:
        raise Refused(FAILED)


def _open_protected_dir(
    path: Path, *, owner: int = 0, private: bool = False, anchor: Path = Path("/")
) -> int:
    if not path.is_absolute() or ".." in path.parts or not path.is_relative_to(anchor):
        raise Refused(FAILED)
    traverse_flags = os.O_PATH | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC
    leaf_flags = (os.O_RDONLY if private else os.O_PATH) | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC
    components = path.relative_to(anchor).parts
    directory = os.open(anchor, leaf_flags if not components else traverse_flags)
    try:
        _check_dir_fd(directory, owner, private=private and not components)
        for index, component in enumerate(components):
            is_last = index == len(components) - 1
            child = os.open(component, leaf_flags if is_last else traverse_flags, dir_fd=directory)
            os.close(directory)
            directory = child
            _check_dir_fd(directory, owner, private=private and is_last)
        return directory
    except BaseException:
        os.close(directory)
        raise


def _read_protected_at(
    dir_fd: int,
    name: str,
    *,
    max_bytes: int,
    exact_mode: int | None = None,
    forbid_mode: int = 0o022,
    nonempty: bool = False,
    missing_outcome: int | None = GONE,
    read_data: bool = True,
) -> bytes | None:
    try:
        fd = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC, dir_fd=dir_fd)
    except FileNotFoundError as error:
        if missing_outcome is None:
            return None
        raise Refused(missing_outcome) from error
    except OSError as error:
        raise Refused(FAILED) from error
    try:
        with os.fdopen(fd, "rb") as source:
            info = os.fstat(source.fileno())
            if (
                not stat.S_ISREG(info.st_mode)
                or info.st_uid != 0
                or info.st_nlink != 1
                or (exact_mode is not None and stat.S_IMODE(info.st_mode) != exact_mode)
                or (exact_mode is None and info.st_mode & forbid_mode)
                or info.st_size > max_bytes
                or (nonempty and info.st_size <= 0)
            ):
                raise Refused(FAILED)
            if not read_data:
                return b""
            raw = source.read(max_bytes + 1)
    except Refused:
        raise
    except OSError as error:
        raise Refused(FAILED) from error
    if len(raw) > max_bytes:
        raise Refused(FAILED)
    return raw


def _open_verified_dir(path: Path) -> int:
    try:
        return _open_protected_dir(path)
    except FileNotFoundError as error:
        raise Refused(GONE) from error
    except OSError as error:
        raise Refused(FAILED) from error


def _verify_current_root_state(expected_id: str) -> None:
    record_path = Path(CURRENT_ROOT_STATE_ID)
    parent = _open_verified_dir(record_path.parent)
    try:
        raw = _read_protected_at(parent, record_path.name, max_bytes=128, exact_mode=0o644)
    finally:
        os.close(parent)
    if raw == (expected_id + "\n").encode("ascii"):
        return
    if raw == b"pending\n":
        raise Refused(GONE)
    if len(raw) == 65 and raw.endswith(b"\n"):
        try:
            other = raw[:64].decode("ascii")
        except UnicodeDecodeError as error:
            raise Refused(FAILED) from error
        if HEX64.fullmatch(other) is not None:
            raise Refused(GONE)
    raise Refused(FAILED)


def _verify_archived_state_exists(expected_id: str) -> None:
    state_dir = _open_verified_dir(Path(ROOT_STATES) / expected_id)
    try:
        _read_protected_at(state_dir, "state.json", max_bytes=MAX_HEARTBEAT_BYTES, nonempty=True, read_data=False)
    finally:
        os.close(state_dir)


def _read_heartbeats(dir_fd: int) -> dict[str, dict[str, str]]:
    raw = _read_protected_at(
        dir_fd, HEARTBEATS_FILE, max_bytes=MAX_HEARTBEAT_BYTES, forbid_mode=0o077, missing_outcome=None
    )
    if raw is None:
        return {}
    try:
        document = json.loads(raw, object_pairs_hook=_unique_object)
    except ValueError as error:
        raise Refused(FAILED) from error
    if (
        not isinstance(document, dict)
        or set(document) != {"version", "states"}
        or type(document["version"]) is not int
        or document["version"] != 1
        or not isinstance(document["states"], dict)
        or len(document["states"]) > MAX_STATES
    ):
        raise Refused(FAILED)
    states: dict[str, dict[str, str]] = {}
    for key, entry in document["states"].items():
        if (
            not isinstance(key, str)
            or HEX64.fullmatch(key) is None
            or not isinstance(entry, dict)
            or set(entry) != {"first_ran_at", "last_ran_at"}
            or not isinstance(entry["first_ran_at"], str)
            or not isinstance(entry["last_ran_at"], str)
            or not entry["first_ran_at"]
            or not entry["last_ran_at"]
        ):
            raise Refused(FAILED)
        states[key] = {
            "first_ran_at": entry["first_ran_at"],
            "last_ran_at": entry["last_ran_at"],
        }
    return states


def _write_heartbeats(dir_fd: int, states: dict[str, dict[str, str]]) -> None:
    payload = (
        json.dumps({"version": 1, "states": states}, sort_keys=True, separators=(",", ":")) + "\n"
    ).encode("utf-8")
    if len(payload) > MAX_HEARTBEAT_BYTES:
        raise Refused(FAILED)
    staged = "." + HEARTBEATS_FILE + "." + os.urandom(16).hex()
    fd = os.open(
        staged,
        os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW | os.O_CLOEXEC,
        0o600,
        dir_fd=dir_fd,
    )
    try:
        with os.fdopen(fd, "wb") as output:  # atomic-write: exempt unpublished create-new inode
            os.fchmod(output.fileno(), 0o600)
            output.write(payload)
            output.flush()
            os.fsync(output.fileno())
        os.rename(staged, HEARTBEATS_FILE, src_dir_fd=dir_fd, dst_dir_fd=dir_fd)
        os.fsync(dir_fd)
    except BaseException:
        try:
            os.unlink(staged, dir_fd=dir_fd)
        except OSError:
            pass
        raise


def _acquire_lock(dir_fd: int, deadline) -> int:
    fd = os.open(
        HEARTBEATS_LOCK,
        os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW | os.O_CLOEXEC,
        0o600,
        dir_fd=dir_fd,
    )
    try:
        info = os.fstat(fd)
        if not stat.S_ISREG(info.st_mode) or info.st_uid != 0 or info.st_nlink != 1:
            raise Refused(FAILED)
        if stat.S_IMODE(info.st_mode) != 0o600:
            os.fchmod(fd, 0o600)
        while True:
            try:
                fcntl.flock(fd, fcntl.LOCK_EX | fcntl.LOCK_NB)
                return fd
            except OSError as error:
                if error.errno not in (errno.EAGAIN, errno.EWOULDBLOCK):
                    raise Refused(FAILED) from error
                remaining = deadline.remaining()
                # sleep: exempt deadline-bounded non-blocking flock retry on heartbeats.lock
                time.sleep(min(0.02, remaining))
    except BaseException:
        os.close(fd)
        raise


def record_heartbeat(root_state_id: str, deadline) -> None:
    _verify_current_root_state(root_state_id)
    _verify_archived_state_exists(root_state_id)
    try:
        dir_fd = _open_protected_dir(Path(HEARTBEATS_DIR), private=True)
    except OSError as error:
        raise Refused(FAILED) from error
    try:
        lock_fd = _acquire_lock(dir_fd, deadline)
        try:
            # Re-verify active root state and archive once under heartbeats.lock.
            _verify_current_root_state(root_state_id)
            _verify_archived_state_exists(root_state_id)
            states = _read_heartbeats(dir_fd)
            now = datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
            existing = states.get(root_state_id)
            first_ran = existing["first_ran_at"] if existing is not None else now
            states[root_state_id] = {"first_ran_at": first_ran, "last_ran_at": now}
            if len(states) > MAX_STATES:
                raise Refused(FAILED)
            _write_heartbeats(dir_fd, states)
        finally:
            try:
                fcntl.flock(lock_fd, fcntl.LOCK_UN)
            finally:
                os.close(lock_fd)
    finally:
        os.close(dir_fd)


def handle(request):
    if request.peer_uid != request.uid:
        raise Refused(NOT_YOURS)
    if request.peer_fd is None or not lives(request.peer_fd):
        raise Refused(GONE)
    pid, proc = target(request.peer_fd, request.uid, 0)
    try:
        if pid != request.peer_pid or not lives(request.peer_fd):
            raise Refused(NOT_YOURS)
        scope = login_scope(request.uid)
        group = unified_group(read_at(proc, "cgroup"))
        if not below(group, scope) or not lives(request.peer_fd):
            raise Refused(NOT_YOURS)
    finally:
        os.close(proc)
    record_heartbeat(request.prepared, request.deadline)
    return APPLIED, b""


OPERATION = Operation(
    8,
    handle,
    descriptors=(0,),
    nice=False,
    start=False,
    mutation=False,
    prepare=prepare,
    peer_identity=True,
    seconds=10,
)
