"""Immutable shared data (CJK font, locale catalogs) carried via owner-executable flat runtime
transport without being catalogued or launched as apps, keeping them out of per-app payload limits.
"""

from __future__ import annotations

from dataclasses import dataclass
import hashlib
import os
from pathlib import Path
import stat
import sys

import atomic_file
import localization_catalogs

# fixture-dependency: crates/seeddesk-text/fonts/NotoSansCJKsc-Regular.otf


class AssetError(ValueError):
    """A required runtime asset is absent, unsafe, or differs from its source."""


@dataclass(frozen=True)
class Asset:
    name: str
    source: str
    size: int
    sha256: str
    # Built from the source tree when staged rather than copied from one
    # declared file; `source`, `size` and `sha256` are then empty.
    generated: bool = False


CATALOGS = "seeddesk-locale-catalogs"
ASSETS = (Asset(
    "seeddesk-font-cjk",
    "crates/seeddesk-text/fonts/NotoSansCJKsc-Regular.otf",
    16_437_364,
    "2c76254f6fc379fddfce0a7e84fb5385bb135d3e399294f6eeb6680d0365b74b",
), Asset(CATALOGS, "", 0, "", generated=True))


def read_catalogs(path: Path) -> bytes:
    """A staged catalog file, indexed by language (`localization_catalogs.shared_image`)."""
    try:
        descriptor = os.open(path, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW | os.O_NONBLOCK)
        with os.fdopen(descriptor, "rb") as source:
            if not stat.S_ISREG(os.fstat(source.fileno()).st_mode):
                raise AssetError(f"{path}: runtime asset must be a regular file")
            image = source.read(localization_catalogs.SHARED_BYTES + 1)
    except OSError as error:
        raise AssetError(f"{path}: cannot read required runtime asset: {error}") from error
    try:
        localization_catalogs.shared_sections(image)
    except localization_catalogs.CatalogError as error:
        raise AssetError(f"{path}: runtime catalogs are damaged: {error}") from error
    return image


def build(asset: Asset, root: Path) -> bytes:
    if asset.generated:
        try:
            return localization_catalogs.shared_bundle(root)
        except (OSError, UnicodeError, ValueError) as error:
            raise AssetError(f"shared catalogs cannot be built: {error}") from error
    return read(asset, root / asset.source)


def read(asset: Asset, path: Path) -> bytes:
    """Read only the declared number of bytes, from one regular descriptor."""
    if asset.generated:
        return read_catalogs(path)
    try:
        descriptor = os.open(path, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW | os.O_NONBLOCK)
        with os.fdopen(descriptor, "rb") as source:
            metadata = os.fstat(source.fileno())
            if not stat.S_ISREG(metadata.st_mode) or metadata.st_size != asset.size:
                raise AssetError(f"{path}: runtime asset must be a regular file of {asset.size} bytes")
            image = source.read(asset.size + 1)
        if len(image) != asset.size or hashlib.sha256(image).hexdigest() != asset.sha256:
            raise AssetError(f"{path}: runtime asset content differs from its declared font")
        return image
    except OSError as error:
        raise AssetError(f"{path}: cannot read required runtime asset: {error}") from error


def stage(root: Path, release: Path) -> None:
    """The composer holds its output lock while publishing verified bytes."""
    for asset in ASSETS:
        image = build(asset, root)
        target = release / asset.name
        if target.is_symlink():
            raise AssetError(f"{target}: runtime asset destination must not be a symbolic link")
        with atomic_file.replacing(target, "wb") as output:
            output.write(image)
            # Public runtime bytes also cross a root-owned installation archive
            # before the account reads them. Keep that transport readable while
            # granting nobody write access, as for the other frozen artifacts.
            os.fchmod(output.fileno(), 0o555)
        target.chmod(0o555)


def require(name: str, path: Path) -> None:
    for asset in ASSETS:
        if asset.name == name:
            read(asset, path)
            return


def names(artifacts) -> tuple[str, ...]:
    """Declared data among a runtime's leaves, never application identities."""
    return tuple(asset.name for asset in ASSETS if asset.name in artifacts)


def present(release: Path) -> dict[str, Path]:
    """Older runtime revisions may embed their fonts and carry no data leaves."""
    found = {}
    for asset in ASSETS:
        path = release / asset.name
        if os.path.lexists(path):
            read(asset, path)
            found[asset.name] = path
    return found


if __name__ == "__main__":
    if sys.argv[1:] != ["names"]:
        raise SystemExit("usage: runtime_assets.py names")
    print(" ".join(asset.name for asset in ASSETS))

