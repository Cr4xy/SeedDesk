"""
Shared build cache (~/.cache/seeddesk/shared-build-cache, bound writable by Mutator sandboxes from
NSS home via seeddesk_core::sandbox::shared_build_cache_directory); outlives reboots and stores
SHA-256-verified objects so nothing cached decides build results.
Never creates the store root itself (older sandboxes/unprepared hosts keep per-checkout copies);
only creates namespaces beneath an existing store.
"""

from __future__ import annotations

import os
from pathlib import Path
import pwd
import stat

#: Below the account's NSS home. Keep in step with
#: `seeddesk_core::sandbox::SHARED_BUILD_CACHE_RELATIVE`.
RELATIVE = ".cache/seeddesk/shared-build-cache"


class Unavailable(RuntimeError):
    """The shared store is absent or not safely this account's own."""


def default_root() -> Path:
    # NSS rather than HOME or XDG_CACHE_HOME: sandboxes and remote runners
    # redirect those, while every one of them binds the store at this path.
    return Path(pwd.getpwuid(os.geteuid()).pw_dir) / RELATIVE


def require_private(path: Path) -> None:
    """Refuse anything but a real directory only this account can enter."""
    try:
        metadata = path.lstat()
    except OSError as error:
        raise Unavailable(f"the shared build cache {path} is unavailable: {error.strerror}") from error
    if (not stat.S_ISDIR(metadata.st_mode) or metadata.st_uid != os.geteuid()
            or metadata.st_mode & 0o077):
        raise Unavailable(f"the shared build cache {path} must be a private directory this account owns")


def owned_directory(path: Path) -> Path:
    try:
        path.mkdir(mode=0o700, exist_ok=True)
    except OSError as error:
        raise Unavailable(f"the shared build cache {path} is unavailable: {error.strerror}") from error
    require_private(path)
    return path


def namespace(name: str, root: Path | None = None) -> Path:
    if not name or "/" in name or name in (".", ".."):
        raise ValueError(f"invalid shared build cache namespace: {name!r}")
    base = default_root() if root is None else root
    require_private(base)
    return owned_directory(base / name)
