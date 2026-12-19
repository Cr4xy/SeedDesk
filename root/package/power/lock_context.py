"""Package-owned brightness locks and their unchanged advisory context format.

Only host brightness access operations are available here; no gate code is imported.
The kernel flock remains the exclusion authority and is explicitly unlocked.
"""
from __future__ import annotations

from contextlib import contextmanager
from enum import Enum
import errno
import fcntl
import json
import os
from pathlib import Path
import secrets
import threading
import time
from typing import IO, Any, Callable, Iterator

SCHEMA = 1
MAXIMUM_RECORD_BYTES = 16 * 1024

class LockPurpose(str, Enum):
    HOST_BACKLIGHT_ACCESS = "host_backlight_access"
    HOST_DDC_ACCESS = "host_ddc_access"

class LockMode(str, Enum):
    SHARED = "shared"
    EXCLUSIVE = "exclusive"


class LockProvenance(str, Enum):
    EXCLUSIVE_ACQUISITION = "exclusive_acquisition"
    HOLDER_SET_MEMBER = "holder_set_member"
    FORK_INHERITED_PROCESS_TREE_ORIGIN = "fork_inherited_process_tree_origin"


def _require_purpose(purpose: Enum, purpose_type: type[Enum]) -> None:
    if not isinstance(purpose, purpose_type):
        raise TypeError("a cross-process lock requires a typed LockPurpose")


def _acquire_flock(
    descriptor: int,
    mode: LockMode,
    *,
    blocking: bool,
    purpose: Enum,
    purpose_type: type[Enum],
) -> bool:
    _require_purpose(purpose, purpose_type)
    if not isinstance(mode, LockMode):
        raise TypeError("a cross-process flock requires a typed LockMode")
    operation = fcntl.LOCK_SH if mode is LockMode.SHARED else fcntl.LOCK_EX
    if not blocking:
        operation |= fcntl.LOCK_NB
    try:
        fcntl.flock(descriptor, operation)
    except OSError as error:
        if not blocking and error.errno in (errno.EACCES, errno.EAGAIN):
            return False
        raise
    return True


def release_flock(descriptor: int) -> None:
    """End a flock for every copy of its open file description.

    Closing a descriptor does not end the lock while another copy of the
    description is open, and a child that another thread is starting holds a
    copy of every descriptor — `O_CLOEXEC` ones included — from its fork
    until its exec. `LOCK_UN` ends the lock for all of them at once, so call
    this before closing a lock no child is meant to keep, and never for a
    lease a child inherits on purpose: that one ends by close.
    """

    fcntl.flock(descriptor, fcntl.LOCK_UN)


def _write_all(descriptor: int, contents: bytes) -> None:
    written = 0
    while written < len(contents):
        count = os.write(descriptor, contents[written:])
        if count == 0:
            raise OSError(errno.EIO, "lock acquisition context write made no progress")
        written += count


def _process_start_ticks(process_stat: str) -> int:
    terminator = process_stat.rfind(") ")
    if terminator < 0:
        raise RuntimeError("process stat is missing its command terminator")
    fields = process_stat[terminator + 2 :].split()
    if len(fields) <= 19:
        raise RuntimeError("process stat is missing starttime")
    start_ticks = int(fields[19])
    if start_ticks <= 0:
        raise RuntimeError("process stat has an invalid starttime")
    return start_ticks


def _acquisition_context(
    purpose: Enum,
    mode: LockMode,
    provenance: LockProvenance,
    *,
    process_id: int | None = None,
    purpose_type: type[Enum],
) -> dict[str, object]:
    _require_purpose(purpose, purpose_type)
    if not isinstance(mode, LockMode) or not isinstance(provenance, LockProvenance):
        raise TypeError("lock context requires typed mode and provenance")
    pid = os.getpid() if process_id is None else process_id
    if pid <= 0:
        raise ValueError("lock acquisition PID must be positive")
    process_directory = Path("/proc") / str(pid)
    process_metadata = process_directory.stat()
    executable_metadata = (process_directory / "exe").stat()
    start_ticks = _process_start_ticks(
        (process_directory / "stat").read_text(encoding="utf-8")
    )
    current = pid == os.getpid()
    context: dict[str, object] = {
        "schema": SCHEMA,
        "purpose": purpose.value,
        "mode": mode.value,
        "provenance": provenance.value,
        "acquired_unix_ms": time.time_ns() // 1_000_000,
        "nonce": secrets.token_hex(16),
        "uid": process_metadata.st_uid,
        "pid": pid,
        "tid": threading.get_native_id() if current else pid,
        "start_ticks": start_ticks,
        "executable_device": executable_metadata.st_dev,
        "executable_inode": executable_metadata.st_ino,
    }
    _validate_context(context, purpose_type=purpose_type)
    return context


def _validate_context(context: dict[str, object], *, purpose_type: type[Enum]) -> None:
    expected = {
        "schema",
        "purpose",
        "mode",
        "provenance",
        "acquired_unix_ms",
        "nonce",
        "uid",
        "pid",
        "tid",
        "start_ticks",
        "executable_device",
        "executable_inode",
    }
    if set(context) != expected:
        raise ValueError("lock acquisition context has unexpected fields")
    purpose_type(str(context["purpose"]))
    LockMode(str(context["mode"]))
    LockProvenance(str(context["provenance"]))
    nonce = context["nonce"]
    positive_u32 = ("pid", "tid")
    positive_u64 = ("acquired_unix_ms", "start_ticks")
    nonnegative_u64 = ("executable_device", "executable_inode")
    if (
        type(context["schema"]) is not int
        or context["schema"] != SCHEMA
        or not isinstance(nonce, str)
        or len(nonce) != 32
        or any(character not in "0123456789abcdef" for character in nonce)
        or any(
            type(context[field]) is not int
            or not 0 < int(context[field]) <= 0xFFFF_FFFF
            for field in positive_u32
        )
        or type(context["uid"]) is not int
        or not 0 <= int(context["uid"]) <= 0xFFFF_FFFF
        or any(
            type(context[field]) is not int
            or not 0 < int(context[field]) <= 0xFFFF_FFFF_FFFF_FFFF
            for field in positive_u64
        )
        or any(
            type(context[field]) is not int
            or not 0 <= int(context[field]) <= 0xFFFF_FFFF_FFFF_FFFF
            for field in nonnegative_u64
        )
    ):
        raise ValueError("lock acquisition context is invalid")


def _encoded_context(context: dict[str, object], *, purpose_type: type[Enum]) -> bytes:
    _validate_context(context, purpose_type=purpose_type)
    encoded = json.dumps(context, separators=(",", ":"), sort_keys=True).encode("utf-8") + b"\n"
    if len(encoded) > MAXIMUM_RECORD_BYTES:
        raise ValueError("lock acquisition context exceeds its byte limit")
    return encoded


def _publish_exclusive_context(
    descriptor: int,
    purpose: Enum,
    *,
    process_id: int | None = None,
    provenance: LockProvenance = LockProvenance.EXCLUSIVE_ACQUISITION,
    purpose_type: type[Enum],
) -> dict[str, object]:
    if provenance not in (
        LockProvenance.EXCLUSIVE_ACQUISITION,
        LockProvenance.FORK_INHERITED_PROCESS_TREE_ORIGIN,
    ):
        raise ValueError("exclusive lock files require exclusive or inherited provenance")
    context = _acquisition_context(
        purpose,
        LockMode.EXCLUSIVE,
        provenance,
        process_id=process_id,
        purpose_type=purpose_type,
    )
    encoded = _encoded_context(context, purpose_type=purpose_type)
    os.ftruncate(descriptor, 0)
    os.lseek(descriptor, 0, os.SEEK_SET)
    _write_all(descriptor, encoded)
    return context


def bind_purpose(purpose_type: type[Enum]) -> dict[str, Any]:
    """Return lock helpers bound to a caller's own closed LockPurpose allowlist."""

    if not (
        isinstance(purpose_type, type)
        and issubclass(purpose_type, Enum)
        and issubclass(purpose_type, str)
        and purpose_type is not Enum
    ):
        raise TypeError("purpose_type must be a concrete str Enum subclass")

    def acquire_flock(descriptor: int, mode: LockMode, *, blocking: bool, purpose: Enum) -> bool:
        """Acquire a flock, or return False for a contended nonblocking offer."""
        return _acquire_flock(descriptor, mode, blocking=blocking, purpose=purpose, purpose_type=purpose_type)

    @contextmanager
    def held_flock(
        file: int | IO[Any],
        mode: LockMode,
        *,
        purpose: Enum,
        blocking: bool = True,
        on_wait: Callable[[], None] | None = None,
    ) -> Iterator[bool]:
        """Hold a typed flock for the block, and unlock it explicitly on leaving.

        A flock belongs to the open file description, not to the descriptor.
        Whenever another thread starts a child — `subprocess`, `multiprocessing`,
        `os.fork` — that child holds a copy of every descriptor of this process
        between its fork and its exec, `O_CLOEXEC` ones included. A lock released
        only by closing our descriptor stays held in that copy for as long as the
        window lasts, and a contender meanwhile finds it taken. Leaving this block
        therefore sends `LOCK_UN`, which ends the lock for every copy, before the
        caller closes the descriptor; the descriptor itself stays the caller's.

        Use it for every lock no child is meant to keep. A lease a child inherits
        on purpose must not come here: unlocking would end the child's lease too.

        Yields whether the lock is held. A blocking acquisition always holds it;
        a contended nonblocking offer yields False and releases nothing. With
        `on_wait`, a blocking acquisition first offers, calls `on_wait()` once if
        the offer was contended, and then waits in the kernel.
        """
        descriptor = file if isinstance(file, int) else file.fileno()
        if blocking and on_wait is not None:
            held = acquire_flock(descriptor, mode, blocking=False, purpose=purpose)
            if not held:
                on_wait()
                held = acquire_flock(descriptor, mode, blocking=True, purpose=purpose)
        else:
            held = acquire_flock(descriptor, mode, blocking=blocking, purpose=purpose)
        try:
            yield held
        finally:
            if held:
                release_flock(descriptor)

    def acquisition_context(
        purpose: Enum, mode: LockMode, provenance: LockProvenance, *, process_id: int | None = None
    ) -> dict[str, object]:
        return _acquisition_context(purpose, mode, provenance, process_id=process_id, purpose_type=purpose_type)

    def validate_context(context: dict[str, object]) -> None:
        _validate_context(context, purpose_type=purpose_type)

    def encoded_context(context: dict[str, object]) -> bytes:
        return _encoded_context(context, purpose_type=purpose_type)

    def publish_exclusive_context(
        descriptor: int,
        purpose: Enum,
        *,
        process_id: int | None = None,
        provenance: LockProvenance = LockProvenance.EXCLUSIVE_ACQUISITION,
    ) -> dict[str, object]:
        """Replace an already-held exclusive lock file's advisory record."""
        return _publish_exclusive_context(
            descriptor, purpose, process_id=process_id, provenance=provenance, purpose_type=purpose_type
        )

    return {
        "SCHEMA": SCHEMA,
        "MAXIMUM_RECORD_BYTES": MAXIMUM_RECORD_BYTES,
        "LockMode": LockMode,
        "LockProvenance": LockProvenance,
        "acquire_flock": acquire_flock,
        "release_flock": release_flock,
        "held_flock": held_flock,
        "acquisition_context": acquisition_context,
        "validate_context": validate_context,
        "encoded_context": encoded_context,
        "publish_exclusive_context": publish_exclusive_context,
    }


globals().update(bind_purpose(LockPurpose))
