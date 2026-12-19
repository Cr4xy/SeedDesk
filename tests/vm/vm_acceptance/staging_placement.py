"""
Stage snapshot-backed runs in `seeddesk-vm-staging/<run>` beside `seeddesk-vm-runtimes` (not inside,
where publication/retirement clean entries) so hard links stay on one mount: cross-mount staging
copied 1.1 GB/guest (9 GB, 8 page caches across 8 guests -> disk stall and 5/8 boot failures).
Uses `<run>.lock` (exclusive flock inherited by QEMU) and `<run>.payload` beside staging so later
runs reclaim killed runs whose links otherwise pin retired runtime bytes; retirement checks only the
recorded path shape.
"""

from __future__ import annotations

import os
from pathlib import Path
import shutil
import stat

import atomic_file
from lock_context import LockMode, LockProvenance, LockPurpose, acquire_flock, publish_exclusive_context
from runtime_snapshots import SNAPSHOTS

from .overlay_placement import run_name

LEGACY_NAME = "artifact-source"
STAGING = "seeddesk-vm-staging"
RECORD = "artifact-source.location"
LOCK_SUFFIX = ".lock"
SCRATCH_SUFFIX = ".payload"

# The lock each staging run of this process holds, by run name, until its retirement.
_LEASES: dict[str, int] = {}


def _snapshots(runtime_file: Path) -> Path | None:
    for parent in Path(os.path.abspath(runtime_file)).parents:
        if parent.name == SNAPSHOTS:
            return parent
    return None


def _own_directory(path: Path) -> bool:
    try:
        metadata = path.stat(follow_symlinks=False)
    except OSError:
        return False
    return stat.S_ISDIR(metadata.st_mode) and metadata.st_uid == os.geteuid()


def _sibling(directory: Path, suffix: str) -> Path:
    return directory.with_name(directory.name + suffix)


def _remove(directory: Path) -> bool:
    removed = _own_directory(directory)
    for path in (directory, _sibling(directory, SCRATCH_SUFFIX)):
        if _own_directory(path):
            shutil.rmtree(path, ignore_errors=True)
    return removed


def _ended(lock: Path) -> int | None:
    try:
        descriptor = os.open(lock, os.O_RDWR | os.O_CLOEXEC | os.O_NOFOLLOW)
    except OSError:
        return None
    try:
        if acquire_flock(descriptor, LockMode.EXCLUSIVE, blocking=False, purpose=LockPurpose.VM_ARTIFACT_CLEANUP):
            return descriptor
    except OSError:
        pass
    os.close(descriptor)
    return None


def _reclaim(staging: Path) -> None:
    try:
        locks = [entry for entry in staging.iterdir() if entry.name.endswith(LOCK_SUFFIX) or ".lock." in entry.name]
    except OSError:
        return
    for lock in locks:
        descriptor = _ended(lock)
        if descriptor is None:
            continue
        try:
            if not lock.name.startswith("."):
                _remove(staging / lock.name.removesuffix(LOCK_SUFFIX))
            lock.unlink(missing_ok=True)
        finally:
            os.close(descriptor)


def _hold(lock: Path) -> int:
    """Take this run's lifetime lock under a temporary name, then give it its own: a reclaim never
    finds the lock of a live run free."""
    partial = lock.with_name(f".{lock.name}.{os.getpid()}")
    descriptor = os.open(partial, os.O_RDWR | os.O_CREAT | os.O_EXCL | os.O_CLOEXEC | os.O_NOFOLLOW, 0o600)
    try:
        if not acquire_flock(descriptor, LockMode.EXCLUSIVE, blocking=False, purpose=LockPurpose.VM_ARTIFACT_RUN):
            raise OSError("a new staging lock is already held")
        publish_exclusive_context(descriptor, LockPurpose.VM_ARTIFACT_RUN,
                                  provenance=LockProvenance.FORK_INHERITED_PROCESS_TREE_ORIGIN)
        os.rename(partial, lock)
    except BaseException:
        partial.unlink(missing_ok=True)
        os.close(descriptor)
        raise
    return descriptor


def place(work: Path, runtime_file: Path) -> Path:
    snapshots = _snapshots(runtime_file)
    if snapshots is not None:
        staging = snapshots.parent / STAGING
        name = run_name(work)
        directory = staging / name
        lock = _sibling(directory, LOCK_SUFFIX)
        descriptor = None
        try:
            staging.mkdir(mode=0o700, exist_ok=True)
            _reclaim(staging)
            # The lock and the record exist before the directory: a retirement
            # or a reclaim that finds them and no directory has nothing to remove.
            descriptor = _hold(lock)
            atomic_file.write_text(work / RECORD, os.fspath(directory) + "\n", encoding="utf-8")
            directory.mkdir()
            _LEASES[name] = descriptor
            return directory
        except OSError:
            (work / RECORD).unlink(missing_ok=True)
            if descriptor is not None:
                lock.unlink(missing_ok=True)
                os.close(descriptor)
    directory = work / LEGACY_NAME
    directory.mkdir()
    return directory


def pass_fds(work: Path) -> tuple[int, ...]:
    """Keep the staging lock with QEMU too, so it ends only when the guest's last process does."""
    descriptor = _LEASES.get(run_name(work))
    return () if descriptor is None else (descriptor,)


def scratch(directory: Path) -> Path:
    """Where a run keeps temporary trees beside its staging directory: `<run>.payload`, removed with
    the staging by retirement and reclaim, or the run directory for a run staged in its own."""
    if directory.parent.name != STAGING:
        return directory.parent
    path = _sibling(directory, SCRATCH_SUFFIX)
    path.mkdir(mode=0o700, exist_ok=True)
    return path


def staged_directory(work: Path) -> Path | None:
    """The staging directory a run recorded beside the runtime, if it has one. Only the record's
    shape is judged: a killed diagnostic run's clone, and its snapshots with it, may be gone."""
    try:
        recorded = Path((work / RECORD).read_text(encoding="utf-8").strip())
    except (OSError, UnicodeDecodeError):
        return None
    if not (recorded.is_absolute() and recorded.name == run_name(work) and recorded.parent.name == STAGING):
        raise RuntimeError(f"the run's staging record names {recorded}, not a staging directory of this run")
    return recorded


def retire(work: Path) -> Path | None:
    """Remove this run's staging directory beside the runtime, its scratch and its lock; the one in
    the run directory is left to whoever removes that. Says what it removed, or None."""
    directory = staged_directory(work)
    if directory is None:
        return None
    removed = directory if _remove(directory) else None
    _sibling(directory, LOCK_SUFFIX).unlink(missing_ok=True)
    (work / RECORD).unlink(missing_ok=True)
    descriptor = _LEASES.pop(directory.name, None)
    if descriptor is not None:
        os.close(descriptor)
    return removed
