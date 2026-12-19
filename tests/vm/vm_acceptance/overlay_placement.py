"""
Uses RAM overlays (avoiding multi-minute host dirty-page writeback stalls) only while used RAM +
guest_memory + recent mode peak < 70% of host RAM; guest_memory is counted because QEMU allocates it
afterward (without it on an 8 GiB Fedora host, 1.8 GiB used + 2.2 GiB overlay read 52% before a 3
GiB guest caused guest I/O errors).
Deletion size equals peak size because qcow2 overlays never shrink.
"""

from __future__ import annotations

from contextlib import contextmanager
import json
import os
from pathlib import Path
import shutil
import stat

from .configuration import CACHE
import atomic_file
from lock_context import acquire_flock, held_flock, LockMode, LockPurpose, LockProvenance, publish_exclusive_context

RAM_OVERLAYS = Path("/dev/shm/seeddesk-vm-overlays")
OVERLAY_NAME = "guest.qcow2"
RAM_USE_LIMIT = 0.70
SIZE_RECORD = CACHE / "overlay-sizes.json"
# Until a run of the mode recorded its own: a desktop guest's overlay held
# about 2 GB, and the longest chains write more.
DEFAULT_OVERLAY_BYTES = 4 << 30
REMEMBERED_SIZES = 16
#: The run directories whose overlays are remembered. Anything else named like
#: a run -- a test's temporary directory handed to the same retirement -- is
#: no mode and never reaches the record every later run sizes itself from.
VM_MODES = frozenset({"vkms", "full", "desktop", "mutator"})
MEMINFO = Path("/proc/meminfo")


def run_name(work: Path) -> str:
    """The run's name, the same for its active and its retained directory."""
    return work.name.removeprefix(".").removesuffix(".active")


def run_mode(work: Path) -> str:
    return run_name(work).split("-", 1)[0]


def memory(meminfo: Path | None = None) -> tuple[int, int] | None:
    """The host's memory and how much of it is in use, in bytes."""
    meminfo = MEMINFO if meminfo is None else meminfo
    try:
        values = {}
        for line in meminfo.read_text(encoding="ascii").splitlines():
            name, _, rest = line.partition(":")
            fields = rest.split()
            if fields and fields[0].isdigit():
                values[name] = int(fields[0]) * 1024
        total, available = values["MemTotal"], values["MemAvailable"]
    except (OSError, KeyError, ValueError):
        return None
    return total, max(0, total - available)


def typical_overlay_bytes(mode: str, record: Path | None = None) -> int:
    """The largest overlay a recent run of `mode` grew to."""
    record = SIZE_RECORD if record is None else record
    try:
        sizes = json.loads(record.read_text(encoding="utf-8"))["modes"][mode]
        largest = max(int(size) for size in sizes)
    except (OSError, ValueError, KeyError, TypeError):
        return DEFAULT_OVERLAY_BYTES
    return largest if largest > 0 else DEFAULT_OVERLAY_BYTES


def remember_overlay_bytes(mode: str, size: int, record: Path | None = None) -> None:
    """Keep what one overlay grew to; best effort, a run never fails for it."""
    record = SIZE_RECORD if record is None else record
    if mode not in VM_MODES:
        return
    try:
        try:
            document = json.loads(record.read_text(encoding="utf-8"))
            modes = document["modes"] if isinstance(document.get("modes"), dict) else {}
        except (OSError, ValueError, AttributeError, KeyError):
            modes = {}
        sizes = [int(value) for value in modes.get(mode, []) if isinstance(value, int)]
        modes[mode] = (sizes + [int(size)])[-REMEMBERED_SIZES:]
        partial = record.with_name(f".{record.name}.{os.getpid()}.partial")
        atomic_file.write_text(partial, json.dumps({"modes": modes}, sort_keys=True) + "\n", encoding="utf-8")
        partial.replace(record)
    except OSError:
        pass


def _private_directory(path: Path) -> bool:
    """Whether `path` is a directory of this user's that nobody else may use."""
    try:
        path.mkdir(mode=0o700, exist_ok=True)
        metadata = path.stat(follow_symlinks=False)
    except OSError:
        return False
    return (
        stat.S_ISDIR(metadata.st_mode)
        and metadata.st_uid == os.geteuid()
        and stat.S_IMODE(metadata.st_mode) & 0o077 == 0
    )


# The run and its QEMU process hold each reservation until retirement.
# This is an inherited lease: only the last descriptor close ends it.
_CAPACITY_LEASES = {}
CAPACITY_RECORD = "capacity.json"
CAPACITY_LEASE = "capacity.lock"


@contextmanager
def _namespace(root):
    descriptor = os.open(root / "placement.lock", os.O_RDWR | os.O_CREAT | os.O_CLOEXEC | os.O_NOFOLLOW, 0o600)
    try:
        with held_flock(descriptor, LockMode.EXCLUSIVE, purpose=LockPurpose.VM_OVERLAY_PLACEMENT):
            publish_exclusive_context(descriptor, LockPurpose.VM_OVERLAY_PLACEMENT)
            yield
    finally:
        os.close(descriptor)


def _remaining_capacity(root):
    remaining = 0
    uid = os.geteuid()
    for directory in root.iterdir():
        try:
            metadata = directory.stat(follow_symlinks=False)
        except OSError:
            continue
        if not stat.S_ISDIR(metadata.st_mode) or metadata.st_uid != uid:
            continue
        record = directory / CAPACITY_RECORD
        lease = directory / CAPACITY_LEASE
        overlay = directory / OVERLAY_NAME
        if not record.exists() and not lease.exists() and not overlay.exists():
            continue
        descriptor = os.open(lease, os.O_RDWR | os.O_CREAT | os.O_CLOEXEC | os.O_NOFOLLOW, 0o600)
        try:
            with held_flock(descriptor, LockMode.EXCLUSIVE, blocking=False,
                            purpose=LockPurpose.VM_OVERLAY_CAPACITY) as stale:
                if stale:
                    shutil.rmtree(directory)
                    continue
                if not record.exists():
                    continue
                expected = json.loads(record.read_text(encoding="ascii"))["expected_bytes"]
                if type(expected) is not int or expected <= 0:
                    raise ValueError("a live overlay capacity record is invalid")
                try:
                    overlay_stat = overlay.stat(follow_symlinks=False)
                    written = overlay_stat.st_blocks * 512 if stat.S_ISREG(overlay_stat.st_mode) else 0
                except FileNotFoundError:
                    written = 0
                remaining += max(0, expected - written)
        finally:
            os.close(descriptor)
    return remaining


def _reserve(directory, expected):
    descriptor = os.open(directory / CAPACITY_LEASE, os.O_RDWR | os.O_CREAT | os.O_CLOEXEC | os.O_NOFOLLOW, 0o600)
    if not acquire_flock(descriptor, LockMode.EXCLUSIVE, blocking=False, purpose=LockPurpose.VM_OVERLAY_CAPACITY):
        os.close(descriptor)
        raise OSError("this overlay already has a live capacity reservation")
    try:
        publish_exclusive_context(descriptor, LockPurpose.VM_OVERLAY_CAPACITY,
                                  provenance=LockProvenance.FORK_INHERITED_PROCESS_TREE_ORIGIN)
        atomic_file.write_text(directory / CAPACITY_RECORD, json.dumps({"expected_bytes": expected}) + "\n")
    except BaseException:
        os.close(descriptor)
        raise
    _CAPACITY_LEASES[directory] = descriptor


def capacity_pass_fds(work, *, root=None):
    """Keep the reservation with QEMU even if its supervising run dies."""
    root = RAM_OVERLAYS if root is None else root
    descriptor = _CAPACITY_LEASES.get(root / run_name(work))
    return () if descriptor is None else (descriptor,)


def _release_capacity(directory):
    descriptor = _CAPACITY_LEASES.pop(directory, None)
    if descriptor is not None:
        os.close(descriptor)



def place_overlay(
    work: Path,
    mode: str,
    *,
    root: Path | None = None,
    meminfo: Path | None = None,
    record: Path | None = None,
    guest_memory: int = 0,
) -> tuple[Path, str]:
    """Return `(overlay_path, reason)` for this run; `guest_memory` is the memory in bytes given to
    the guest at start.
    """
    root = RAM_OVERLAYS if root is None else root
    on_disk = work / OVERLAY_NAME
    # A private namespace is necessary before taking its one placement lock.
    if not _private_directory(root):
        return on_disk, f"on disk: {root} is not a private directory of this user"
    try:
        with _namespace(root):
            measured = memory(meminfo)
            if measured is None:
                return on_disk, "on disk: the host's memory could not be read"
            total, in_use = measured
            expected = typical_overlay_bytes(mode, record)
            committed = _remaining_capacity(root)
            room = shutil.disk_usage(root).free
            gib = 1 << 30
            share = (in_use + guest_memory + expected) / total
            reason = (
                f"memory in use {in_use / gib:.1f} GiB plus the guest's {guest_memory / gib:.1f} GiB "
                f"and a {mode} overlay's {expected / gib:.1f} GiB is {share:.0%} of {total / gib:.1f} GiB; "
                f"other live overlays commit {committed / gib:.1f} GiB of remaining capacity"
            )
            if share >= RAM_USE_LIMIT:
                return on_disk, f"on disk: {reason}, not below {RAM_USE_LIMIT:.0%}"
            if expected + committed > room:
                return on_disk, f"on disk: {reason}; {root} has {room / gib:.1f} GiB free"
            directory = root / run_name(work)
            if not _private_directory(directory):
                return on_disk, f"on disk: {directory} is not a private directory of this user"
            _reserve(directory, expected)
            return directory / OVERLAY_NAME, f"in RAM: {reason}"
    except (OSError, ValueError, KeyError, TypeError) as error:
        return on_disk, f"on disk: RAM overlay capacity could not be reserved ({error})"


def retire_overlay(work: Path, *, root: Path | None = None, record: Path | None = None) -> str | None:
    """Delete this run's overlay in RAM and remember what every overlay of it
    grew to. The one on disk is left to whoever removes the run's directory.
    Says what it removed, or None."""
    root = RAM_OVERLAYS if root is None else root
    mode = run_mode(work)
    try:
        on_disk = (work / OVERLAY_NAME).stat(follow_symlinks=False)
    except OSError:
        on_disk = None
    if on_disk is not None and stat.S_ISREG(on_disk.st_mode):
        remember_overlay_bytes(mode, on_disk.st_blocks * 512, record)
    directory = root / run_name(work)
    try:
        metadata = directory.stat(follow_symlinks=False)
    except OSError:
        return None
    if not stat.S_ISDIR(metadata.st_mode) or metadata.st_uid != os.geteuid():
        return None
    removed = None
    try:
        overlay = (directory / OVERLAY_NAME).stat(follow_symlinks=False)
    except OSError:
        overlay = None
    if overlay is not None and stat.S_ISREG(overlay.st_mode):
        remember_overlay_bytes(mode, overlay.st_blocks * 512, record)
        removed = f"{OVERLAY_NAME} in RAM ({overlay.st_blocks * 512} bytes)"
    with _namespace(root):
        shutil.rmtree(directory)
        _release_capacity(directory)
    return removed
