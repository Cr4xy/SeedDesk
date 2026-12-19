"""
Shared SHA-256 archive cache (native-archives-v1 in shared_build_cache.py, also used by
crate_archive_store.py) bound writable across Mutator sandboxes and reboots.
Holds only disposable archive copies, never notices, build receipts, or dependency-validation
proofs.
"""

from __future__ import annotations

from contextlib import contextmanager, ExitStack, nullcontext
import hashlib
from itertools import islice
import os
from pathlib import Path
import re
import stat
import sys

import atomic_file
from lock_context import LockMode, LockPurpose, describe_lock, held_flock, publish_exclusive_context
import shared_build_cache

MAX_ARCHIVE_BYTES = 256 * 1024 * 1024
MAX_CACHE_BYTES = 512 * 1024 * 1024
MAX_ENTRIES = 128
LOCK_STRIPES = 16
HEX = re.compile(r"[0-9a-f]{64}\Z")


NAMESPACE = "native-archives-v1"


def default_directory() -> Path:
    return shared_build_cache.default_root() / NAMESPACE


_ANNOUNCED: set[str] = set()


def unavailable(error: Exception, label: str = "native archive") -> None:
    # Once per process and store: a missing store is the same news for every
    # archive a command reads.
    if isinstance(error, shared_build_cache.Unavailable):
        if label in _ANNOUNCED:
            return
        _ANNOUNCED.add(label)
    print(f"Shared {label} cache unavailable: {error}; using the checked worktree cache.",
          file=sys.stderr, flush=True)


class ArchiveCache:

    def __init__(self, directory: Path, *, label: str = "native archive",
                 max_entries: int | None = None, max_cache_bytes: int | None = None,
                 max_archive_bytes: int | None = None):
        self.directory = directory
        self.label = label
        self.max_entries = MAX_ENTRIES if max_entries is None else max_entries
        self.max_cache_bytes = MAX_CACHE_BYTES if max_cache_bytes is None else max_cache_bytes
        self.max_archive_bytes = MAX_ARCHIVE_BYTES if max_archive_bytes is None else max_archive_bytes
        # The store itself is SeedDesk's to create, private, before any
        # sandbox binds it; only its namespaces are created here.
        shared_build_cache.require_private(directory.parent)
        shared_build_cache.owned_directory(directory)
        self.objects = directory / "objects"
        self.locks = directory / "locks"
        shared_build_cache.owned_directory(self.objects)
        shared_build_cache.owned_directory(self.locks)

    @contextmanager
    def lock(self, name: str, purpose: LockPurpose):
        path = self.locks / name
        descriptor = os.open(path, os.O_RDWR | os.O_CREAT | os.O_CLOEXEC | os.O_NOFOLLOW, 0o600)
        try:
            metadata = os.fstat(descriptor)
            if (not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != os.geteuid()
                    or metadata.st_mode & 0o077 or metadata.st_nlink != 1):
                raise RuntimeError(f"the {self.label} cache lock must be a private regular file")

            def announce_wait():
                print(f"Waiting for the shared {self.label} cache ({purpose.value}); "
                      f"published acquisition: {describe_lock(path)}", file=sys.stderr, flush=True)

            with held_flock(descriptor, LockMode.EXCLUSIVE, purpose=purpose,
                            on_wait=announce_wait):
                try:
                    publish_exclusive_context(descriptor, purpose)
                except (OSError, ValueError, RuntimeError):
                    pass  # Provenance is diagnostic, never exclusion authority.
                yield
        finally:
            os.close(descriptor)

    @staticmethod
    def copy_checked(source: Path, target: Path | None, checksum: str,
                     max_bytes: int | None = None) -> None:
        """
        Hash bytes while copying and publish none on mismatch; copying isolates the shared inode
        from writable worktree aliases and works across filesystems.
        The opened descriptor survives concurrent eviction.
        """
        limit = MAX_ARCHIVE_BYTES if max_bytes is None else max_bytes
        descriptor = os.open(source, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW | os.O_NONBLOCK)
        with os.fdopen(descriptor, "rb") as incoming:
            metadata = os.fstat(incoming.fileno())
            if not stat.S_ISREG(metadata.st_mode) or metadata.st_size > limit:
                raise ValueError("archive is not a bounded regular file")
            digest = hashlib.sha256()
            copied = 0
            with (atomic_file.replacing(target, "wb") if target is not None else nullcontext()) as outgoing:
                for block in iter(lambda: incoming.read(1024 * 1024), b""):
                    copied += len(block)
                    if copied > limit:
                        raise ValueError("archive exceeds the shared cache size limit")
                    digest.update(block)
                    if outgoing is not None:
                        outgoing.write(block)
                if digest.hexdigest() != checksum:
                    raise ValueError("archive differs from its declared SHA-256")

    def restore(self, checksum: str, destination: Path) -> bool:
        try:
            with self.lock("publication", LockPurpose.DEPENDENCY_PUBLIC_PUBLICATION):
                source = self.objects / checksum
                try:
                    self.copy_checked(source, destination, checksum, self.max_archive_bytes)
                except FileNotFoundError:
                    return False
                except ValueError:
                    # Remove only this namespace's bad file, never follow links
                    # or remove an unexpected directory recursively.
                    if source.is_symlink() or source.is_file():
                        source.unlink(missing_ok=True)
                    return False
                except OSError:
                    if source.is_symlink():
                        source.unlink(missing_ok=True)
                        return False
                    # A local write failure is not evidence of corrupt shared
                    # bytes. Keep the object for other worktrees.
                    raise
                os.utime(source, None)
                return True
        except (OSError, RuntimeError) as error:
            unavailable(error, self.label)
            return False

    def publish(self, checksum: str, source: Path) -> None:
        try:
            size = source.stat().st_size
            if size > self.max_archive_bytes or size > self.max_cache_bytes:
                return  # Still usable locally, without enlarging this cache.
            with self.lock("publication", LockPurpose.DEPENDENCY_PUBLIC_PUBLICATION):
                target = self.objects / checksum
                try:
                    self.copy_checked(target, None, checksum, self.max_archive_bytes)
                except (OSError, ValueError):
                    pass
                else:
                    os.utime(target, None)
                    return  # A warm local hit need not rewrite the shared bytes.
                # Every writer holds this lock, so leftover stages belong to
                # interrupted publications. Never scan an unbounded directory.
                paths = list(islice(self.objects.iterdir(), self.max_entries * 2 + 1))
                if len(paths) > self.max_entries * 2:
                    raise RuntimeError(f"the {self.label} cache holds more entries than its bound")
                entries = []
                for path in paths:
                    # stage name: exempt every writer of this cache publishes under its publication lock, held here
                    if re.fullmatch(r"\.[0-9a-f]{64}\.[0-9a-f]+\.partial", path.name):
                        path.unlink()
                    elif HEX.fullmatch(path.name):
                        metadata = path.lstat()
                        if not stat.S_ISREG(metadata.st_mode) or path == target:
                            path.unlink()
                        else:
                            entries.append((metadata.st_mtime_ns, path.name, metadata.st_size, path))
                    else:
                        raise RuntimeError(f"the {self.label} cache contains an unknown entry")
                total = sum(entry[2] for entry in entries)
                entries.sort()
                while len(entries) >= self.max_entries or total + size > self.max_cache_bytes:
                    _used, _name, removed_size, path = entries.pop(0)
                    path.unlink()
                    total -= removed_size
                self.copy_checked(source, target, checksum, self.max_archive_bytes)
        except (OSError, ValueError, RuntimeError) as error:
            unavailable(error, self.label)  # Cache availability never decides a build's result.


@contextmanager
def session(checksum: str, open_cache=None, label: str = "native archive"):
    """
    Coalesce identical downloads via a fixed stripe namespace (so locks do not grow with pins),
    rechecking bytes after waiting.
    Network retries hold only their stripe, never the short publication/eviction lock.
    """
    if HEX.fullmatch(checksum) is None:
        raise ValueError("an archive's SHA-256 must be 64 lowercase hexadecimal digits")
    with ExitStack() as stack:
        try:
            cache = ArchiveCache(default_directory()) if open_cache is None else open_cache()
            stripe = int(checksum[:8], 16) % LOCK_STRIPES
            stack.enter_context(cache.lock(f"archive-{stripe}", LockPurpose.DEPENDENCY_PUBLIC_RECORD))
        except (OSError, RuntimeError) as error:
            unavailable(error, label)
            cache = None
        yield cache
