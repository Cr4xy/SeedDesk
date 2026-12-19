#!/usr/bin/env python3
"""Bounded theme package discovery and validation for host-named repositories.

Discovery mirrors seeddesk_asset_repositories::assets. This module never reads
the person's repository configuration or installed theme catalogue.
"""

from __future__ import annotations

import argparse
from dataclasses import dataclass
import hashlib
import json
from pathlib import Path, PurePosixPath
import re
import stat
import subprocess
import sys
import tomllib

MANIFEST = "seeddesk-asset.toml"
MAX_MANIFEST_BYTES = 64 * 1024
MAX_THEME_BYTES = 512 * 1024
MAX_CATALOGUE_BYTES = 32 * 1024 * 1024
MAX_THEMES = 128
THEME_ID = re.compile(r"[a-z][a-z0-9-]{0,63}\Z")
BUNDLE_PERMISSIONS = frozenset({"run_module", "draw_overlay", "read_screen", "read_pointer"})
THEME_PERMISSIONS = BUNDLE_PERMISSIONS | {"react_to_windows", "deform_windows", "link_controls"}


def read_bounded(path: Path, limit: int) -> bytes:
    if not stat.S_ISREG(path.lstat().st_mode):
        raise ValueError(f"{path} must be a regular file")
    with path.open("rb") as stream:
        written = stream.read(limit + 1)
    if len(written) > limit:
        raise ValueError(f"{path} is larger than {limit} bytes")
    return written


def parse_manifest(identifier: str, written: bytes) -> str:
    """Return the declared path for job planning after validating the whole manifest."""
    return _declaration(identifier, written)[0]


def _declaration(identifier: str, written: bytes) -> tuple[str, frozenset[str]]:
    if THEME_ID.fullmatch(identifier) is None:
        raise ValueError("a theme identifier needs lowercase letters, digits and dashes, beginning with a letter, at most 64 bytes")
    if len(written) > MAX_MANIFEST_BYTES:
        raise ValueError("the asset manifest is larger than 64 KiB")
    try:
        document = tomllib.loads(written.decode("utf-8"))
    except (UnicodeDecodeError, tomllib.TOMLDecodeError) as error:
        raise ValueError(f"the asset manifest is not valid TOML: {error}") from None
    if set(document) - {"permissions"} != {"schema", "kind", "file"}:
        raise ValueError("the asset manifest needs schema, kind and file and may list permissions")
    if type(document["schema"]) is not int or document["schema"] != 1:
        raise ValueError("the asset manifest needs schema = 1")
    if document["kind"] != "theme":
        raise ValueError("the asset kind is unsupported; expected theme")
    permissions = document.get("permissions", [])
    if (not isinstance(permissions, list)
            or any(not isinstance(name, str) or name not in THEME_PERMISSIONS for name in permissions)
            or len(set(permissions)) != len(permissions)):
        raise ValueError("theme permissions must list known names at most once each")
    file = document["file"]
    if not isinstance(file, str) or not file or len(file.encode()) > 1024 or "\\" in file or ":" in file or "\0" in file:
        raise ValueError("the declared theme file needs a normalized relative path")
    parts = file.split("/")
    if any(part in ("", ".", "..") for part in parts) or PurePosixPath(file).is_absolute():
        raise ValueError("the declared theme file needs a normalized relative path")
    return file, frozenset(permissions)


@dataclass(frozen=True)
class Package:
    id: str
    directory: Path
    file: str
    permissions: frozenset[str]


def package(directory: Path) -> Package:
    if directory.is_symlink() or not directory.is_dir():
        raise ValueError(f"{directory} must be a regular package directory")
    if (directory / "seeddesk-app.toml").exists():
        raise ValueError(f"{directory} declares both an app and an asset")
    file, permissions = _declaration(directory.name, read_bounded(directory / MANIFEST, MAX_MANIFEST_BYTES))
    path = directory
    for part in file.split("/"):
        path /= part
        if path.is_symlink():
            raise ValueError(f"{path} must not be a symbolic link")
    read_bounded(path, MAX_THEME_BYTES)
    return Package(directory.name, directory, file, permissions)


def discover(checkout: Path) -> tuple[list[Package], list[tuple[str, str]]]:
    packages, problems = [], []
    directories = sorted(checkout.iterdir())
    if len(directories) > 4096:
        raise ValueError("a repository has more than 4096 top-level entries")
    for directory in directories:
        if directory.name.startswith(".") or not (directory / MANIFEST).exists():
            continue
        try:
            packages.append(package(directory))
        except (OSError, ValueError) as error:
            problems.append((directory.name, str(error)))
    if len(packages) > MAX_THEMES:
        problems.append(("", f"a repository offers more than {MAX_THEMES} themes"))
    return packages, problems


def job_id(repository: str, identifier: str) -> str:
    """A bounded, repository-qualified job name, even for equal local IDs."""
    from app_location import valid_repository_name
    if not valid_repository_name(repository) or THEME_ID.fullmatch(identifier) is None:
        raise ValueError("theme jobs need a valid repository and local theme identifier")
    slug = re.sub("-+", "-", identifier).strip("-")
    key = hashlib.sha256((repository + "\0" + identifier).encode()).hexdigest()[:16]
    return f"check-theme-{slug}-{key}"


def check(directory: Path, checker: Path) -> None:
    selected = package(directory)
    subprocess.run([str(checker), "--id", selected.id, "--file", str(directory / selected.file)], check=True)



def candidate_snapshot(repositories, output: Path) -> Path | None:
    """Write a bounded explicit input for tests; none inherits the host list."""
    import atomic_file
    entries = []
    used_bytes = 32
    for repository in repositories:
        packages, problems = discover(repository.checkout)
        for directory, problem in problems:
            print(f"Theme candidate omitted ({directory}): {problem}", file=sys.stderr)
        for selected in packages:
            try:
                source = read_bounded(selected.directory / selected.file, MAX_THEME_BYTES)
                theme = json.loads(source)
                if not isinstance(theme, dict) or theme.get("name") != selected.id:
                    raise ValueError("a candidate theme name must match its package identifier")
            except (OSError, ValueError, RecursionError) as error:
                print(f"Theme candidate omitted ({selected.id}): {error}", file=sys.stderr)
                continue
            commit = subprocess.check_output(["git", "-C", str(repository.checkout), "rev-parse", "HEAD"], text=True).strip()
            entry = {"repository": repository.name, "id": selected.id, "commit": commit, "theme": theme}
            if selected.permissions:
                entry["request"] = {
                    "source_sha256": hashlib.sha256(source).hexdigest(),
                    **{name: name in selected.permissions
                       for name in sorted(BUNDLE_PERMISSIONS | selected.permissions)},
                }
            used_bytes += len(json.dumps(entry).encode()) + 2
            if used_bytes > MAX_CATALOGUE_BYTES:
                raise ValueError("the candidate theme catalogue is too large")
            entries.append(entry)
            if len(entries) > MAX_THEMES:
                raise ValueError("the candidate theme catalogue has too many themes")
    if not entries:
        return None
    written = json.dumps({"schema": 1, "themes": entries}).encode()
    if len(written) > MAX_CATALOGUE_BYTES:
        raise ValueError("the candidate theme catalogue is too large")
    atomic_file.write_bytes(output, written)
    return output.resolve()

def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    validate = commands.add_parser("check")
    validate.add_argument("--package", type=Path, required=True)
    validate.add_argument("--checker", type=Path, default=Path("target/release/seeddesk-theme-check"))
    named = commands.add_parser("job-id")
    named.add_argument("repository")
    named.add_argument("identifier")
    args = parser.parse_args(argv)
    try:
        if args.command == "job-id":
            print(job_id(args.repository, args.identifier))
        else:
            check(args.package, args.checker)
    except (OSError, ValueError, subprocess.CalledProcessError) as error:
        print(f"Theme package validation failed: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
