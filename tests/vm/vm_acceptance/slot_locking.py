"""
VM admission and forwarding-port slot locking: the Test Worker Pool owns host capacity (no
queue/count here).
admitted_vm_slot locks one byte per slot in the shared lock file to separate port ranges and avoid
interactive VM slots.
"""

from __future__ import annotations

from contextlib import contextmanager
from lock_context import LockPurpose, LockProvenance
from lock_context import acquire_ofd_write_lock_byte
from lock_context import clear_slot_context
from lock_context import publish_slot_context
from lock_context import release_ofd_write_lock_byte
from pathlib import Path
import errno
import os
import socket
import time

from .configuration import (
    ROOT,
    VM_LOCK_PATH_ENV,
    VM_SLOT_MAXIMUM,
    VM_SLOT_POLL_INTERVAL,
    VM_SLOT_REPORT_SECONDS,
    VM_SLOT_PORT_BASE,
    VM_SLOT_PORT_SPAN,
)
from .core import run
from .socket_owners import TCP_TABLES, port_owners


def vm_slot_lock_path(root: Path | None = None) -> Path:
    """
    Returns the shared slot-lock file path: brokered/sandboxed runs receive VM_LOCK_PATH_ENV because
    only that file is exposed.
    Canonical worktrees derive the same path read-only from shared Git storage; the guest creates
    the file on claim.
    """
    declared = os.environ.get(VM_LOCK_PATH_ENV)
    if declared:
        return Path(declared)
    common = Path(
        run(
            ["git", "-C", str(ROOT if root is None else root), "rev-parse", "--path-format=absolute",
             "--git-common-dir"],
            capture=True,
        ).stdout.strip()
    )
    return common / "seeddesk" / "vm-acceptance.lock"


def ensure_vm_slot_lock(path: Path) -> Path:
    """
    Ensures path's parent directory exists; fails on read-only source copies lacking
    VM_LOCK_PATH_ENV.
    Refuses to fall back to a local lock that no other guest reserves in.
    """
    try:
        path.parent.mkdir(parents=True, exist_ok=True)
    except OSError as error:
        if error.errno not in (errno.EROFS, errno.EACCES, errno.EPERM) or os.environ.get(VM_LOCK_PATH_ENV):
            raise
        raise RuntimeError(
            f"this guest starts from a read-only copy of the source, which cannot keep the VM forwarding-port "
            f"lock {path}: it needs the host's lock, named in {VM_LOCK_PATH_ENV}") from error
    return path


def claim_vm_slot(handle: int, slot: int) -> bool:
    """
    Acquires a one-byte OFD write lock for slot: OFD locks bind to the open file, avoiding POSIX
    record-lock release on unrelated close().
    One byte per slot puts all slots on the single inode exposed in the sandbox.
    """
    return acquire_ofd_write_lock_byte(
        handle,
        slot,
        purpose=LockPurpose.VM_ACCEPTANCE_GUEST,
    )


def release_vm_slot(handle: int, slot: int) -> None:
    try:
        clear_slot_context(handle, slot)
    finally:
        release_ofd_write_lock_byte(handle, slot)


class VmSlotLease:
    """A guest's inherited OFD lease; only its last reference releases it."""
    def __init__(self, descriptor: int, index: int):
        self._descriptor = descriptor
        self.index = index

    @property
    def pass_fds(self) -> tuple[int, ...]:
        if self._descriptor is None:
            raise RuntimeError("the VM slot lease has already closed")
        return (self._descriptor,)

    def close(self) -> None:
        if self._descriptor is not None:
            descriptor, self._descriptor = self._descriptor, None
            # Preserve fork-inherited provenance until a later acquisition
            # proves this whole lineage gone. Never unlock a descendant's OFD.
            os.close(descriptor)


@contextmanager
def admitted_guest(*, every_class_waits_for_this: bool = False):
    """
    Intentional no-op admission boundary for one VM guest.
    SDScheduler owns CPU/memory admission across VM jobs, focused tests, and interactive builds;
    admitted_vm_slot owns forwarding ports.
    """
    del every_class_waits_for_this
    yield


@contextmanager
def admitted_vm_slot():
    path = ensure_vm_slot_lock(vm_slot_lock_path())
    handle = os.open(path, os.O_RDWR | os.O_CREAT | os.O_CLOEXEC, 0o600)
    lease = None
    try:
        reported = None
        while lease is None:
            for slot in range(VM_SLOT_MAXIMUM):
                if claim_vm_slot(handle, slot):
                    lease = VmSlotLease(handle, slot)
                    break
            if lease is not None:
                break
            now = time.monotonic()
            if reported is None or now - reported >= VM_SLOT_REPORT_SECONDS:
                reported = now
                print(f"Every one of the {VM_SLOT_MAXIMUM} VM forwarding port ranges is in use; "
                      "this guest starts once one frees.", flush=True)
            time.sleep(VM_SLOT_POLL_INTERVAL)
        try:
            publish_slot_context(handle, lease.index, LockPurpose.VM_ACCEPTANCE_GUEST,
                                 provenance=LockProvenance.FORK_INHERITED_PROCESS_TREE_ORIGIN)
        except BaseException:
            release_vm_slot(handle, lease.index)
            raise
        yield lease
    finally:
        if lease is not None:
            lease.close()
        else:
            os.close(handle)


def slot_port(slot: int) -> int:
    base = VM_SLOT_PORT_BASE + slot * VM_SLOT_PORT_SPAN
    # Start somewhere else in the span each run, so a port the previous run on
    # this slot left in TIME_WAIT is not the first one offered again.
    start = os.getpid() % VM_SLOT_PORT_SPAN
    for step in range(VM_SLOT_PORT_SPAN):
        candidate = base + (start + step) % VM_SLOT_PORT_SPAN
        probe = socket.socket()
        try:
            probe.bind(("127.0.0.1", candidate))
        except OSError:
            continue
        finally:
            probe.close()
        return candidate
    ports = range(base, base + VM_SLOT_PORT_SPAN)
    others = sorted({uid for owners in port_owners(ports, TCP_TABLES).values() for uid in owners} - {os.geteuid()})
    if others:
        raise RuntimeError(
            f"VM acceptance slot {slot}'s forwarding ports {base}-{base + VM_SLOT_PORT_SPAN - 1} are held by "
            f"another account on this machine (UID {', '.join(map(str, others))}), not by a guest of this one; "
            "the guest cannot start in this range until that account releases them"
        )
    raise RuntimeError(
        f"VM acceptance slot {slot} has no free forwarding port in its exact range "
        f"{base}-{base + VM_SLOT_PORT_SPAN - 1}"
    )
