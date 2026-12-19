#!/usr/bin/env python3
"""Hold SeedDesk-owned packages and protocols to the repository license."""

from __future__ import annotations

import argparse
from collections.abc import Iterable
from pathlib import Path
import stat
import sys
import tomllib


MIT_LICENSE = """MIT License

Copyright (c) 2026 Brotcrunsher and SeedDesk contributors

Permission is hereby granted, free of charge, to any person obtaining a copy
of this software and associated documentation files (the "Software"), to deal
in the Software without restriction, including without limitation the rights
to use, copy, modify, merge, publish, distribute, sublicense, and/or sell
copies of the Software, and to permit persons to whom the Software is
furnished to do so, subject to the following conditions:

The above copyright notice and this permission notice shall be included in all
copies or substantial portions of the Software.

THE SOFTWARE IS PROVIDED "AS IS", WITHOUT WARRANTY OF ANY KIND, EXPRESS OR
IMPLIED, INCLUDING BUT NOT LIMITED TO THE WARRANTIES OF MERCHANTABILITY,
FITNESS FOR A PARTICULAR PURPOSE AND NONINFRINGEMENT. IN NO EVENT SHALL THE
AUTHORS OR COPYRIGHT HOLDERS BE LIABLE FOR ANY CLAIM, DAMAGES OR OTHER
LIABILITY, WHETHER IN AN ACTION OF CONTRACT, TORT OR OTHERWISE, ARISING FROM,
OUT OF OR IN CONNECTION WITH THE SOFTWARE OR THE USE OR OTHER DEALINGS IN THE
SOFTWARE.
"""
PROTOCOL_NOTICE = (
    "  <copyright>\n"
    + "\n".join("    " + line if line else "" for line in MIT_LICENSE.splitlines()[2:])
    + "\n  </copyright>"
)


class LicensePolicyError(RuntimeError):
    """SeedDesk-owned material does not carry the repository license."""


def _regular_text(path: Path, label: str) -> str:
    try:
        metadata = path.lstat()
    except OSError as error:
        raise LicensePolicyError(f"cannot inspect {label} {path}: {error}") from error
    if stat.S_ISLNK(metadata.st_mode) or not stat.S_ISREG(metadata.st_mode):
        raise LicensePolicyError(f"{label} {path} must be a real regular file")
    try:
        return path.read_text(encoding="utf-8")
    except (OSError, UnicodeError) as error:
        raise LicensePolicyError(f"cannot read {label} {path}: {error}") from error


def _manifests_below(directory: Path) -> set[Path]:

    return {
        path
        for path in directory.rglob("Cargo.toml")
        if "third-party" not in path.relative_to(directory).parts
        and "target" not in path.relative_to(directory).parts
    }


def _seeddesk_manifests(root: Path) -> tuple[Path, ...]:
    # An app's own packages are its own job's to check (`validate_app_license`).
    candidates = {root / "Cargo.toml"}
    if (root / "crates").is_dir():
        candidates.update(_manifests_below(root / "crates"))
    return tuple(sorted(candidates))


def _protocol_copies(directory: Path) -> set[Path]:

    return set(directory.glob("seeddesk-*.xml"))


def _seeddesk_protocols(root: Path) -> tuple[Path, ...]:
    candidates = set((root / "protocols").glob("seeddesk-*.xml"))
    # A shared app crate may carry a client copy of a SeedDesk protocol; it is
    # SeedDesk's text wherever it is kept. An app's copies are its own job's.
    owners = root / "crates" / "apps"
    if owners.is_dir():
        for directory in owners.iterdir():
            if directory.is_dir() and not directory.is_symlink():
                candidates.update(_protocol_copies(directory))
    return tuple(sorted(candidates))


def _validate_manifests(manifests: Iterable[Path]) -> None:
    for manifest in manifests:
        text = _regular_text(manifest, "Cargo manifest")
        try:
            document = tomllib.loads(text)
        except tomllib.TOMLDecodeError as error:
            raise LicensePolicyError(
                f"cannot parse Cargo manifest {manifest}: {error}"
            ) from error
        package = document.get("package")
        if not isinstance(package, dict):
            continue
        if package.get("license") != "MIT" or "license-file" in package:
            raise LicensePolicyError(
                f'SeedDesk package {manifest} must declare only license = "MIT"'
            )


def _validate_protocols(protocols: Iterable[Path]) -> None:
    for protocol in protocols:
        text = _regular_text(protocol, "SeedDesk protocol definition")
        if PROTOCOL_NOTICE not in text:
            raise LicensePolicyError(
                f"SeedDesk protocol {protocol} lacks the Brotcrunsher MIT license"
            )


def validate_license_policy(root: Path) -> None:

    root = root.resolve()
    license_path = root / "LICENSE"
    if _regular_text(license_path, "repository license") != MIT_LICENSE:
        raise LicensePolicyError(
            f"repository license {license_path} does not contain the approved "
            "Brotcrunsher MIT license"
        )

    _validate_manifests(_seeddesk_manifests(root))

    protocols = _seeddesk_protocols(root)
    if not protocols:
        raise LicensePolicyError("the checkout contains no SeedDesk protocol definitions")
    _validate_protocols(protocols)


def validate_app_license(directory: Path) -> None:
    """Hold one SeedDesk app to the repository license: every package of its
    own declares MIT, and so does any copy of a SeedDesk protocol it keeps.
    The app's own `check-app-<id>` job runs this (`scripts/app_checks.py`)."""

    directory = directory.resolve()
    manifests = sorted(_manifests_below(directory))
    if not manifests:
        raise LicensePolicyError(f"the app {directory} contains no Cargo manifest")
    _validate_manifests(manifests)
    _validate_protocols(sorted(_protocol_copies(directory)))


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", required=True, type=Path)
    arguments = parser.parse_args()
    try:
        validate_license_policy(arguments.root)
    except LicensePolicyError as error:
        print(f"SeedDesk license policy: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
