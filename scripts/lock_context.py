#!/usr/bin/env python3
"""Typed cross-process locks and advisory acquisition context for scripts."""

from __future__ import annotations

import argparse
from contextlib import contextmanager
from enum import Enum
import errno
import fcntl
from itertools import islice
import json
import os
from pathlib import Path
import secrets
import stat
import struct
import sys
import threading
import time
from typing import IO, Any, Callable, Iterator


SCHEMA = 1
MAXIMUM_RECORD_BYTES = 16 * 1024
MAXIMUM_HOLDER_RECORDS = 256
MAXIMUM_HOLDER_DIRECTORY_ENTRIES = 1024
SLOT_RECORD_BASE = 4096
SLOT_RECORD_STRIDE = MAXIMUM_RECORD_BYTES + 4
LOCK_CONTENDED_EXIT = 75


class LockPurpose(str, Enum):
    """Closed cross-language catalog of SeedDesk lock purposes."""

    GENERATION_BUNDLE_READ = "generation_bundle_read"
    GENERATION_BUNDLE_CLEANUP = "generation_bundle_cleanup"

    ACCEPTANCE_BUILD_LANE = "acceptance_build_lane"
    ACCEPTANCE_BUILD_LANE_CLEANUP = "acceptance_build_lane_cleanup"
    ACCEPTANCE_GATE_SLOT = "acceptance_gate_slot"
    ACCEPTANCE_CPU_WORK = "acceptance_cpu_work"
    ACCEPTANCE_CPU_QUEUE = "acceptance_cpu_queue"
    ACCOUNT_SOCKET_PREPARATION = "account_socket_preparation"
    APPEARANCE_PREFERENCES_RECOVERY = "appearance_preferences_recovery"
    APPEARANCE_PREFERENCES_WRITE = "appearance_preferences_write"
    APPEARANCE_IMPORT_SCRATCH = "appearance_import_scratch"
    ASSET_REPOSITORY_CONFIGURATION_WRITE = "app_repository_configuration_write"
    ASSET_REPOSITORY_STATUS_WRITE = "app_repository_status_write"
    ASSET_REPOSITORY_CLONE_MAINTENANCE = "app_repository_clone_maintenance"
    ASSET_REPOSITORY_HOLDS_CHANGE = "app_repository_holds_change"
    ASSET_REPOSITORY_INSTALLATION = "app_repository_installation"
    ASSET_REPOSITORY_BUILDER = "app_repository_builder"
    ATTACHMENT_BUNDLE_CREATION = "attachment_bundle_creation"
    ATTACHMENT_BUNDLE_JANITOR = "attachment_bundle_janitor"
    ATTACHMENT_BUNDLE_PUBLICATION_CLEANUP = "attachment_bundle_publication_cleanup"
    ATTACHMENT_BUNDLE_STAGE_CLEANUP = "attachment_bundle_stage_cleanup"
    ATTACHMENT_BUNDLE_WRITER = "attachment_bundle_writer"
    ATTACHMENT_FILE_CREATION = "attachment_file_creation"
    ATTACHMENT_FILE_RECOVERY = "attachment_file_recovery"
    ATTACHMENT_FILE_WRITER = "attachment_file_writer"
    CANONICAL_ADOPTION_RECOVERY = "canonical_adoption_recovery"
    CANONICAL_BRANCH_ADOPTION = "canonical_branch_adoption"
    CANONICAL_BUILD = "canonical_build"
    CANONICAL_BUILD_BASELINE_MUTATION = "canonical_build_baseline_mutation"
    CANONICAL_BUILD_BASELINE_READ = "canonical_build_baseline_read"
    CANONICAL_BUNDLE_INSPECT = "canonical_bundle_inspect"
    CANONICAL_BUNDLE_PROMOTE = "canonical_bundle_promote"
    CANONICAL_LANDING = "canonical_landing"
    CANONICAL_LAUNCH = "canonical_launch"
    CANONICAL_RESTART = "canonical_restart"
    CANONICAL_SOURCE_COPY = "canonical_source_copy"
    CANONICAL_PUBLICATION = "canonical_publication"
    CANONICAL_REJECTION_RECOVERY = "canonical_rejection_recovery"
    CANONICAL_REPAIR_REJECTION = "canonical_repair_rejection"
    CANONICAL_VALIDATION_REPAIR_CHECK = "canonical_validation_repair_check"
    CHAT_HOST_CAPACITY = "chat_host_capacity"
    CLAUDE_USAGE_READ = "claude_usage_read"
    GEMINI_USAGE_READ = "gemini_usage_read"
    GEMINI_KEYRING_ACCESS = "gemini_keyring_access"
    CHAT_OWNERSHIP_CLEANUP = "chat_ownership_cleanup"
    CHAT_OWNERSHIP_HOST = "chat_ownership_host"
    CHAT_PROCESS_EXCLUSION = "chat_process_exclusion"
    CHAT_PROCESS_PRESENCE = "chat_process_presence"
    CHAT_PROCESS_PRESENCE_DOWNGRADE = "chat_process_presence_downgrade"
    DEPENDENCY_APPROVALS_WRITE = "dependency_approvals_write"
    DEPENDENCY_COMPILATION = "dependency_compilation"
    DEPENDENCY_PUBLIC_RECORD = "dependency_public_record"
    DEPENDENCY_PUBLIC_NETWORK = "dependency_public_network"
    DEPENDENCY_PUBLIC_PUBLICATION = "dependency_public_publication"
    DIAGNOSTIC_CLEANUP_PASS = "diagnostic_cleanup_pass"
    DIAGNOSTIC_REFERENCE_PUBLICATION = "diagnostic_reference_publication"
    DIAGNOSTIC_TRACE_READ = "diagnostic_trace_read"
    DIAGNOSTIC_TRACE_PIN = "diagnostic_trace_pin"
    DIAGNOSTIC_TRACE_COMPLETE = "diagnostic_trace_complete"
    DIAGNOSTIC_TRACE_RETIRE = "diagnostic_trace_retire"
    DIAGNOSTIC_EVIDENCE_WRITER = "diagnostic_evidence_writer"
    SCHEDULER_HISTORY_WRITER = "scheduler_history_writer"
    SCHEDULER_PROFILE_WRITER = "scheduler_profile_writer"
    SCHEDULER_WORKER_OUTBOX = "scheduler_worker_outbox"
    SCHEDULER_RUN_SUPERVISOR = "scheduler_run_supervisor"
    SCHEDULER_RUN_LEASE = "scheduler_run_lease"
    SCHEDULER_RESULT_STAGE = "scheduler_result_stage"
    DYNAMIC_LAUNCHER_STORE = "dynamic_launcher_store"
    FRONTEND_DRAFT_CHECKPOINT = "frontend_draft_checkpoint"
    FRONTEND_DRAFT_RECOVERY = "frontend_draft_recovery"
    FRONTEND_RECOVERY_OWNERSHIP = "frontend_recovery_ownership"
    RECORDING_RECOVERY = "recording_recovery"
    FRONTEND_DRAFT_RETIREMENT = "frontend_draft_retirement"
    FLAKE_GATE_RECORD = "flake_gate_record"
    FLAKE_HUNT_CLAIMS = "flake_hunt_claims"
    FLAKE_HUNT_COORDINATOR = "flake_hunt_coordinator"
    GATE_CHECKPOINT = "gate_checkpoint"
    GATE_DURATION_RECORD = "gate_duration_record"
    GATE_OUTPUT_RETENTION = "gate_output_retention"
    GIT_WORKTREE_ADMINISTRATION = "git_worktree_administration"
    HOST_BACKLIGHT_ACCESS = "host_backlight_access"
    HOST_DDC_ACCESS = "host_ddc_access"
    PACKAGE_UPDATE_CACHE = "package_update_cache"
    LAUNCHER_CLEANUP = "launcher_cleanup"
    LAUNCHER_LAUNCH = "launcher_launch"
    LAUNCHER_SESSION_START = "launcher_session_start"
    LAUNCHER_STOP = "launcher_stop"
    LAUNCHER_UNINSTALL = "launcher_uninstall"
    MERGE_MANAGER_SINGLETON = "merge_manager_singleton"
    MERGE_MANAGER_SINGLETON_PROBE = "merge_manager_singleton_probe"
    MUTATOR_WINDOW_PRESENCE = "mutator_window_presence"
    MUTATOR_WINDOW_PRESENCE_PROBE = "mutator_window_presence_probe"
    MERGE_MANAGER_OWNER_RECORD = "merge_manager_owner_record"
    MUTATOR_OWNER_CLEANUP = "mutator_owner_cleanup"
    MUTATOR_SETTINGS_INITIALIZE = "mutator_settings_initialize"
    MUTATOR_SETTINGS_READ = "mutator_settings_read"
    MUTATOR_SETTINGS_WRITE = "mutator_settings_write"
    MUTATOR_WORKSPACE_CLEANUP = "mutator_workspace_cleanup"
    PREVIEW_GENERATION_PUBLISH = "preview_generation_publish"
    RUNTIME_POOL_MUTATION = "runtime_pool_mutation"
    RUNTIME_COMPONENT_STORE_READ = "runtime_component_store_read"
    RUNTIME_COMPONENT_STORE_PUBLISH = "runtime_component_store_publish"
    RUNTIME_COMPONENT_STORE_COLLECT = "runtime_component_store_collect"
    TEST_JOB_RUN_LEASE = "test_job_run_lease"
    TEST_JOB_RUN_PRUNE = "test_job_run_prune"
    SAVED_BUILDS_STORE = "saved_builds_store"
    SAVED_BUILD_EVICTION = "saved_build_eviction"
    MUTATOR_ATTENTION_PUBLISHER = "mutator_attention_publisher"
    TRANSCRIPT_STAGE_CREATION = "transcript_stage_creation"
    TRANSCRIPT_STAGE_JANITOR = "transcript_stage_janitor"
    TRANSCRIPT_STAGE_PROBE = "transcript_stage_probe"
    TRANSCRIPT_STAGE_WRITER = "transcript_stage_writer"
    USAGE_POLLING = "usage_polling"
    VM_ACCEPTANCE_AVAILABILITY_PROBE = "vm_acceptance_availability_probe"
    VM_ACCEPTANCE_GUEST = "vm_acceptance_guest"
    VM_ARTIFACT_CLEANUP = "vm_artifact_cleanup"
    VM_ARTIFACT_RUN = "vm_artifact_run"
    VM_CACHE_PROVISION = "vm_cache_provision"
    VM_CACHE_READ = "vm_cache_read"
    VM_INTERACTIVE_SESSION = "vm_interactive_session"
    VM_OVERLAY_PLACEMENT = "vm_overlay_placement"
    VM_OVERLAY_CAPACITY = "vm_overlay_capacity"
    VM_RUNTIME_PIN = "vm_runtime_pin"
    VM_RUNTIME_RETIRE = "vm_runtime_retire"
    WORKSPACE_ARCHIVE_CHANGE = "workspace_archive_change"
    WORKSPACE_CHAT_NAME = "workspace_chat_name"
    WORKSPACE_CHAT_SPEND = "workspace_chat_spend"
    WORKSPACE_CHAT_STARTS = "workspace_chat_starts"
    WORKSPACE_COORDINATOR_SETTING = "workspace_coordinator_setting"
    WORKSPACE_EMPTY_CHAT_DELETION = "workspace_empty_chat_deletion"
    WORKSPACE_FRONTEND_DRAFT = "workspace_frontend_draft"
    WORKSPACE_MERGE_MARKER = "workspace_merge_marker"
    WORKSPACE_PREPARED_MESSAGES = "workspace_prepared_messages"
    WORKSPACE_QUEUED_MESSAGES = "workspace_queued_messages"
    WORKSPACE_REMOVAL = "workspace_removal"
    WORKSPACE_STORAGE_MIGRATION = "workspace_storage_migration"
    WORKSPACE_STORAGE_MEASUREMENT = "workspace_storage_measurement"
    WORKSPACE_WORKTREE_RECORD = "workspace_worktree_record"


class LockMode(str, Enum):
    SHARED = "shared"
    EXCLUSIVE = "exclusive"


class LockProvenance(str, Enum):
    EXCLUSIVE_ACQUISITION = "exclusive_acquisition"
    HOLDER_SET_MEMBER = "holder_set_member"
    FORK_INHERITED_PROCESS_TREE_ORIGIN = "fork_inherited_process_tree_origin"


def _require_purpose(purpose: LockPurpose) -> None:
    if not isinstance(purpose, LockPurpose):
        raise TypeError("a cross-process lock requires a typed LockPurpose")


def acquire_flock(
    descriptor: int,
    mode: LockMode,
    *,
    blocking: bool,
    purpose: LockPurpose,
) -> bool:
    """Acquire a flock, or return False for a contended nonblocking offer."""

    _require_purpose(purpose)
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


@contextmanager
def held_flock(
    file: int | IO[Any],
    mode: LockMode,
    *,
    purpose: LockPurpose,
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


def _write_all(descriptor: int, contents: bytes) -> None:
    written = 0
    while written < len(contents):
        count = os.write(descriptor, contents[written:])
        if count == 0:
            raise OSError(errno.EIO, "lock acquisition context write made no progress")
        written += count


def _pwrite_all(descriptor: int, contents: bytes, offset: int) -> None:
    written = 0
    while written < len(contents):
        count = os.pwrite(descriptor, contents[written:], offset + written)
        if count == 0:
            raise OSError(errno.EIO, "lock acquisition context write made no progress")
        written += count


def _pread_exact(descriptor: int, length: int, offset: int) -> bytes:
    chunks: list[bytes] = []
    read = 0
    while read < length:
        chunk = os.pread(descriptor, length - read, offset + read)
        if not chunk:
            break
        chunks.append(chunk)
        read += len(chunk)
    return b"".join(chunks)


def _read_up_to(descriptor: int, limit: int) -> bytes:
    chunks: list[bytes] = []
    read = 0
    while read < limit:
        chunk = os.read(descriptor, limit - read)
        if not chunk:
            break
        chunks.append(chunk)
        read += len(chunk)
    return b"".join(chunks)


def acquire_ofd_write_lock_byte(
    descriptor: int,
    offset: int,
    *,
    purpose: LockPurpose,
    blocking: bool = False,
) -> bool:
    """Offer for one typed open-file-description byte-range lock.

    A blocking acquisition waits in the kernel on that exact byte, so
    everything queued behind one holder is woken by the release rather than by
    a poll. It always returns True; only an offer can be declined.
    """

    _require_purpose(purpose)
    if offset < 0:
        raise ValueError("OFD lock offset must not be negative")
    request = struct.pack("hhqqi", fcntl.F_WRLCK, os.SEEK_SET, offset, 1, 0)
    if blocking:
        fcntl.fcntl(descriptor, fcntl.F_OFD_SETLKW, request)
        return True
    try:
        fcntl.fcntl(descriptor, fcntl.F_OFD_SETLK, request)
    except OSError as error:
        if error.errno in (errno.EACCES, errno.EAGAIN):
            return False
        raise
    return True


def ofd_write_lock_byte_held(descriptor: int, offset: int) -> bool:
    """Whether some other open file description holds that exact byte.

    This asks rather than takes: unlike an offer, it cannot momentarily hold
    the byte and so cannot be seen as an acquisition by a concurrent reader.
    A byte this descriptor itself holds does not conflict and is reported
    free, which is what makes the answer a count of *other* holders.
    """

    if offset < 0:
        raise ValueError("OFD lock offset must not be negative")
    request = struct.pack("hhqqi", fcntl.F_WRLCK, os.SEEK_SET, offset, 1, 0)
    answer = fcntl.fcntl(descriptor, fcntl.F_OFD_GETLK, request)
    return struct.unpack("hhqqi", answer)[0] != fcntl.F_UNLCK


def release_ofd_write_lock_byte(descriptor: int, offset: int) -> None:
    fcntl.fcntl(
        descriptor,
        fcntl.F_OFD_SETLK,
        struct.pack("hhqqi", fcntl.F_UNLCK, os.SEEK_SET, offset, 1, 0),
    )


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


def acquisition_context(
    purpose: LockPurpose,
    mode: LockMode,
    provenance: LockProvenance,
    *,
    process_id: int | None = None,
) -> dict[str, object]:
    _require_purpose(purpose)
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
    validate_context(context)
    return context


def validate_context(context: dict[str, object]) -> None:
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
    keys = set(context)
    if keys != expected:
        raise ValueError("lock acquisition context has unexpected fields")
    LockPurpose(str(context["purpose"]))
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


def encoded_context(context: dict[str, object]) -> bytes:
    validate_context(context)
    encoded = json.dumps(context, separators=(",", ":"), sort_keys=True).encode("utf-8") + b"\n"
    if len(encoded) > MAXIMUM_RECORD_BYTES:
        raise ValueError("lock acquisition context exceeds its byte limit")
    return encoded


def publish_exclusive_context(
    descriptor: int,
    purpose: LockPurpose,
    *,
    process_id: int | None = None,
    provenance: LockProvenance = LockProvenance.EXCLUSIVE_ACQUISITION,
) -> dict[str, object]:
    """Replace an already-held exclusive lock file's advisory record."""

    if provenance not in (
        LockProvenance.EXCLUSIVE_ACQUISITION,
        LockProvenance.FORK_INHERITED_PROCESS_TREE_ORIGIN,
    ):
        raise ValueError("exclusive lock files require exclusive or inherited provenance")
    context = acquisition_context(
        purpose,
        LockMode.EXCLUSIVE,
        provenance,
        process_id=process_id,
    )
    encoded = encoded_context(context)
    os.ftruncate(descriptor, 0)
    os.lseek(descriptor, 0, os.SEEK_SET)
    _write_all(descriptor, encoded)
    return context


def publish_slot_context(
    descriptor: int,
    slot: int,
    purpose: LockPurpose,
    *,
    provenance: LockProvenance = LockProvenance.HOLDER_SET_MEMBER,
) -> dict[str, object]:
    """Publish one member of a byte-range lock holder set in its own region."""

    if slot < 0 or slot >= SLOT_RECORD_BASE:
        raise ValueError("lock slot is outside the diagnostic record layout")
    context = acquisition_context(
        purpose,
        LockMode.EXCLUSIVE,
        provenance,
    )
    encoded = encoded_context(context)
    if len(encoded) + 4 > SLOT_RECORD_STRIDE:
        raise ValueError("slot acquisition context exceeds its fixed record region")
    offset = SLOT_RECORD_BASE + slot * SLOT_RECORD_STRIDE
    # Make the fixed region unreadable while replacing its payload, then
    # publish the four-byte length last. Readers therefore see an old complete
    # record, no record, or the new complete record, never a torn JSON value.
    _pwrite_all(descriptor, b"\0\0\0\0", offset)
    payload = encoded + bytes(SLOT_RECORD_STRIDE - 4 - len(encoded))
    _pwrite_all(descriptor, payload, offset + 4)
    _pwrite_all(descriptor, struct.pack(">I", len(encoded)), offset)
    return context


def clear_slot_context(descriptor: int, slot: int) -> None:
    if slot < 0 or slot >= SLOT_RECORD_BASE:
        raise ValueError("lock slot is outside the diagnostic record layout")
    _pwrite_all(
        descriptor,
        b"\0\0\0\0",
        SLOT_RECORD_BASE + slot * SLOT_RECORD_STRIDE,
    )


def read_slot_context(descriptor: int, slot: int) -> dict[str, object] | None:
    if slot < 0 or slot >= SLOT_RECORD_BASE:
        raise ValueError("lock slot is outside the diagnostic record layout")
    offset = SLOT_RECORD_BASE + slot * SLOT_RECORD_STRIDE
    length_bytes = _pread_exact(descriptor, 4, offset)
    if not length_bytes or length_bytes == b"\0\0\0\0":
        return None
    if len(length_bytes) != 4:
        raise ValueError("slot acquisition context has a truncated length")
    length = struct.unpack(">I", length_bytes)[0]
    if length == 0 or length > MAXIMUM_RECORD_BYTES:
        raise ValueError("slot acquisition context has an invalid length")
    contents = _pread_exact(descriptor, length, offset + 4)
    if len(contents) != length:
        raise ValueError("slot acquisition context is truncated")
    decoded = json.loads(contents)
    if not isinstance(decoded, dict):
        raise ValueError("slot acquisition context is not an object")
    validate_context(decoded)
    return decoded


def read_context(path: Path) -> dict[str, object] | None:
    flags = os.O_RDONLY | os.O_CLOEXEC
    if hasattr(os, "O_NOFOLLOW"):
        flags |= os.O_NOFOLLOW
    descriptor = os.open(path, flags)
    try:
        metadata = os.fstat(descriptor)
        if not stat.S_ISREG(metadata.st_mode):
            raise ValueError("lock acquisition context is not a regular file")
        contents = _read_up_to(descriptor, MAXIMUM_RECORD_BYTES + 1)
    finally:
        os.close(descriptor)
    if not contents:
        return None
    if len(contents) > MAXIMUM_RECORD_BYTES:
        raise ValueError("lock acquisition context exceeds its byte limit")
    decoded = json.loads(contents)
    if not isinstance(decoded, dict):
        raise ValueError("lock acquisition context is not an object")
    validate_context(decoded)
    return decoded


def describe_context(context: dict[str, object]) -> str:
    validate_context(context)
    return (
        f"purpose={context['purpose']} mode={context['mode']} "
        f"provenance={context['provenance']} uid={context['uid']} "
        f"pid={context['pid']} "
        f"tid={context['tid']} start_ticks={context['start_ticks']} "
        f"executable_device={context['executable_device']} "
        f"executable_inode={context['executable_inode']} "
        f"acquired_unix_ms={context['acquired_unix_ms']} "
        f"nonce={context['nonce']}"
    )


def _holder_directory(lock_path: Path) -> Path:
    return lock_path.parent / f".{lock_path.name}.holders"


def _validate_holder_directory(
    directory: Path, *, require_current_owner: bool
) -> os.stat_result:
    metadata = directory.lstat()
    if (
        not stat.S_ISDIR(metadata.st_mode)
        or stat.S_ISLNK(metadata.st_mode)
        or metadata.st_mode & 0o077
        or (require_current_owner and metadata.st_uid != os.geteuid())
    ):
        raise RuntimeError(f"lock holder set is not a private owned directory: {directory}")
    return metadata


def _bounded_entries(directory: Path, maximum: int) -> list[Path]:
    entries = list(islice(directory.iterdir(), maximum + 1))
    if len(entries) > maximum:
        raise RuntimeError("lock holder set exceeds its cleanup bound")
    return entries


def _context_entry_nonce(path: Path, suffix: str) -> str | None:
    name = path.name
    if not name.endswith(suffix):
        return None
    nonce = name[: -len(suffix)]
    if len(nonce) != 32 or any(
        character not in "0123456789abcdef" for character in nonce
    ):
        return None
    return nonce


def _context_process_is_live(context: dict[str, object]) -> bool:
    try:
        pid = int(context["pid"])
        process_directory = Path("/proc") / str(pid)
        process_metadata = process_directory.stat()
        executable_metadata = (process_directory / "exe").stat()
        return (
            process_metadata.st_uid == context["uid"]
            and _process_start_ticks(
                (process_directory / "stat").read_text(encoding="utf-8")
            )
            == context["start_ticks"]
            and executable_metadata.st_dev == context["executable_device"]
            and executable_metadata.st_ino == context["executable_inode"]
        )
    except (KeyError, OSError, RuntimeError, ValueError):
        return False


class HolderSetEntry:
    """One holder's published record, removed by `close`. `path` is None for
    a member whose record could not be published because the set was full
    of live members: it holds its lock all the same."""

    def __init__(self, path: Path | None, context: dict[str, object]) -> None:
        self.path: Path | None = path
        self.context = context

    def close(self) -> None:
        path = self.path
        if path is not None:
            try:
                path.unlink()
            except FileNotFoundError:
                pass
            self.path = None

    def __enter__(self) -> HolderSetEntry:
        return self

    def __exit__(self, *_: object) -> None:
        self.close()


def publish_holder_set_member(
    lock_path: Path,
    purpose: LockPurpose,
    mode: LockMode,
) -> HolderSetEntry:
    """Publish one concurrent holder without inventing a singular owner."""

    context = acquisition_context(
        purpose,
        mode,
        LockProvenance.HOLDER_SET_MEMBER,
    )
    directory = _holder_directory(lock_path)
    directory.mkdir(mode=0o700, parents=False, exist_ok=True)
    metadata = _validate_holder_directory(directory, require_current_owner=True)
    entries = _bounded_entries(directory, MAXIMUM_HOLDER_DIRECTORY_ENTRIES)
    if len(entries) >= MAXIMUM_HOLDER_RECORDS:
        for entry in entries:
            if _context_entry_nonce(entry, ".json") is None:
                continue
            try:
                entry_metadata = entry.lstat()
            except FileNotFoundError:
                continue
            if (
                not stat.S_ISREG(entry_metadata.st_mode)
                or stat.S_ISLNK(entry_metadata.st_mode)
                or entry_metadata.st_uid != metadata.st_uid
            ):
                continue
            try:
                stale = read_context(entry)
            except (OSError, ValueError, json.JSONDecodeError):
                continue
            if (
                stale is not None
                and stale["provenance"] == LockProvenance.HOLDER_SET_MEMBER.value
                and not _context_process_is_live(stale)
            ):
                try:
                    entry.unlink()
                except OSError:
                    pass
        entries = _bounded_entries(directory, MAXIMUM_HOLDER_DIRECTORY_ENTRIES)
        if len(entries) >= MAXIMUM_HOLDER_RECORDS:
            # The record is diagnostic evidence and the kernel lock the
            # caller already holds is the only exclusion, so a set full of
            # live members leaves this one unpublished rather than failing
            # the work the lock was taken for. Previously, more than 256
            # compilations across every checkout held the dependency
            # cache's one lifetime lock at once, most of them queued
            # behind another build's dependency, and seven gate builds
            # failed on this record alone.
            return HolderSetEntry(None, context)
    path = directory / f"{context['nonce']}.json"
    temporary = directory / f"{context['nonce']}.tmp"
    flags = os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_CLOEXEC
    if hasattr(os, "O_NOFOLLOW"):
        flags |= os.O_NOFOLLOW
    descriptor = os.open(temporary, flags, 0o600)
    try:
        try:
            _write_all(descriptor, encoded_context(context))
        finally:
            os.close(descriptor)
    except BaseException:
        temporary.unlink(missing_ok=True)
        raise
    linked = False
    try:
        os.link(temporary, path, follow_symlinks=False)
        linked = True
        temporary.unlink()
    except BaseException:
        temporary.unlink(missing_ok=True)
        if linked:
            path.unlink(missing_ok=True)
        raise
    return HolderSetEntry(path, context)


@contextmanager
def published_holder(
    lock_path: Path,
    purpose: LockPurpose,
    mode: LockMode,
) -> Iterator[dict[str, object]]:
    entry = publish_holder_set_member(lock_path, purpose, mode)
    try:
        yield entry.context
    finally:
        entry.close()


def read_holder_set(lock_path: Path) -> list[dict[str, object]]:
    directory = _holder_directory(lock_path)
    try:
        directory_metadata = _validate_holder_directory(
            directory, require_current_owner=False
        )
    except FileNotFoundError:
        return []
    entries = list(islice(directory.iterdir(), MAXIMUM_HOLDER_RECORDS))
    contexts: list[dict[str, object]] = []
    for entry in entries:
        if _context_entry_nonce(entry, ".json") is None:
            continue
        try:
            metadata = entry.lstat()
        except FileNotFoundError:
            continue
        if (
            not stat.S_ISREG(metadata.st_mode)
            or stat.S_ISLNK(metadata.st_mode)
            or metadata.st_uid != directory_metadata.st_uid
        ):
            continue
        try:
            context = read_context(entry)
        except (OSError, ValueError, json.JSONDecodeError):
            continue
        if (
            context is not None
            and context["provenance"] == LockProvenance.HOLDER_SET_MEMBER.value
            and _context_process_is_live(context)
        ):
            contexts.append(context)
    return contexts


def clear_holder_set(lock_path: Path) -> None:
    """Clear known member records after an exclusive lock proves no holder."""

    directory = _holder_directory(lock_path)
    try:
        directory_metadata = _validate_holder_directory(
            directory, require_current_owner=False
        )
    except FileNotFoundError:
        return
    entries = _bounded_entries(directory, MAXIMUM_HOLDER_DIRECTORY_ENTRIES)
    for entry in entries:
        if (
            _context_entry_nonce(entry, ".json") is None
            and _context_entry_nonce(entry, ".tmp") is None
        ):
            continue
        try:
            metadata = entry.lstat()
        except FileNotFoundError:
            continue
        if (
            stat.S_ISREG(metadata.st_mode)
            and not stat.S_ISLNK(metadata.st_mode)
            and metadata.st_uid == directory_metadata.st_uid
        ):
            entry.unlink()


def describe_lock(lock_path: Path) -> str:
    descriptions: list[str] = []
    try:
        context = read_context(lock_path)
    except (OSError, ValueError, json.JSONDecodeError):
        context = None
    if context is not None:
        descriptions.append(describe_context(context))
    try:
        holders = read_holder_set(lock_path)
    except (OSError, RuntimeError, ValueError, json.JSONDecodeError):
        holders = []
    descriptions.extend(describe_context(context) for context in holders)
    if not descriptions:
        return "published acquisition context is unavailable"
    return "; ".join(descriptions)


def _parse_purpose(value: str) -> LockPurpose:
    try:
        return LockPurpose(value)
    except ValueError as error:
        choices = ", ".join(purpose.value for purpose in LockPurpose)
        raise argparse.ArgumentTypeError(
            f"unknown lock purpose {value!r}; choose one of {choices}"
        ) from error


def _parse_provenance(value: str) -> LockProvenance:
    try:
        return LockProvenance(value)
    except ValueError as error:
        choices = ", ".join(provenance.value for provenance in LockProvenance)
        raise argparse.ArgumentTypeError(
            f"unknown lock provenance {value!r}; choose one of {choices}"
        ) from error


def _parse_mode(value: str) -> LockMode:
    try:
        return LockMode(value)
    except ValueError as error:
        choices = ", ".join(mode.value for mode in LockMode)
        raise argparse.ArgumentTypeError(
            f"unknown lock mode {value!r}; choose one of {choices}"
        ) from error


def main(arguments: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser()
    subcommands = parser.add_subparsers(dest="command", required=True)
    acquire = subcommands.add_parser("acquire-flock")
    acquire.add_argument("--fd", required=True, type=int)
    acquire.add_argument("--purpose", required=True, type=_parse_purpose)
    acquire.add_argument(
        "--mode", type=_parse_mode, default=LockMode.EXCLUSIVE
    )
    acquire.add_argument("--nonblocking", action="store_true")
    release = subcommands.add_parser("release-flock")
    release.add_argument("--fd", required=True, type=int)
    publish = subcommands.add_parser("publish-exclusive")
    publish.add_argument("--fd", required=True, type=int)
    publish.add_argument("--purpose", required=True, type=_parse_purpose)
    publish.add_argument("--pid", type=int)
    publish.add_argument(
        "--provenance",
        type=_parse_provenance,
        default=LockProvenance.EXCLUSIVE_ACQUISITION,
    )
    describe = subcommands.add_parser("describe")
    describe.add_argument("--path", required=True, type=Path)
    clear = subcommands.add_parser("clear-holders")
    clear.add_argument("--path", required=True, type=Path)
    options = parser.parse_args(arguments)
    if options.command == "acquire-flock":
        if not acquire_flock(
            options.fd,
            options.mode,
            blocking=not options.nonblocking,
            purpose=options.purpose,
        ):
            return LOCK_CONTENDED_EXIT
    elif options.command == "release-flock":
        release_flock(options.fd)
    elif options.command == "publish-exclusive":
        publish_exclusive_context(
            options.fd,
            options.purpose,
            process_id=options.pid,
            provenance=options.provenance,
        )
    elif options.command == "describe":
        print(describe_lock(options.path))
    elif options.command == "clear-holders":
        clear_holder_set(options.path)
    return 0


if __name__ == "__main__":
    try:
        raise SystemExit(main())
    except (OSError, RuntimeError, ValueError, json.JSONDecodeError) as error:
        print(f"Could not manage lock acquisition context: {error}", file=sys.stderr)
        raise SystemExit(2) from error
