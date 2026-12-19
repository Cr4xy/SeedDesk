"""
Account-wide SHA-256 crate archive store for read-only-`~/.cargo` sandboxes, shared with third-party
notice collection and `cargo_cache_view.py` (`target/seeddesk-kept-crates`).
Lockfile-authenticated archives are atomically published, re-hashed on every reuse, and LRU-evicted;
a missing store keeps per-checkout behavior.
"""

from __future__ import annotations

from pathlib import Path

import native_archive_cache
import shared_build_cache

NAMESPACE = "crate-archives-v1"
LABEL = "crate archive"
#: The whole locked set of every SeedDesk and app lockfile is well below a
#: thousand archives and about 150 MiB; these bounds leave room for upgrades
#: and other checkouts' versions.
MAX_ENTRIES = 8192
MAX_CACHE_BYTES = 1024 * 1024 * 1024
#: As `cargo_cache_view.MAX_KEPT_FILE_BYTES`: larger archives stay local.
MAX_ARCHIVE_BYTES = 128 * 1024 * 1024


def open_cache(root: Path | None = None) -> native_archive_cache.ArchiveCache:
    base = shared_build_cache.default_root() if root is None else root
    return native_archive_cache.ArchiveCache(
        base / NAMESPACE, label=LABEL, max_entries=MAX_ENTRIES,
        max_cache_bytes=MAX_CACHE_BYTES, max_archive_bytes=MAX_ARCHIVE_BYTES)


def session(checksum: str, root: Path | None = None):
    return native_archive_cache.session(checksum, lambda: open_cache(root), LABEL)
