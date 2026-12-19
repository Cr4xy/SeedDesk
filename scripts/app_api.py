#!/usr/bin/env python3
"""SeedDesk's app interface: the crates an app names without a location.

An app builds on SeedDesk only through the packages the root
`TestJobDefinitions.json` offers in `app_api_crates`, and it names each of them
from one registry that exists nowhere:

    seeddesk-app-ui = { version = "*", registry = "seeddesk-app-api" }

so its manifest says neither where SeedDesk's checkout is nor where SeedDesk's
repository is published, and its directory works unchanged wherever it lies.
Whoever builds the app supplies that registry: `scripts/cargo.sh` has this
module write the Cargo configuration below into its private Cargo home for
every app manifest, so every Cargo process of the invocation takes each named
crate from the checkout that builds the app. The configuration is five
documented Cargo settings:

- it defines the registry, at an address in the reserved `.invalid` domain,
  which no resolver answers;
- it replaces that registry with an empty local registry, so Cargo never asks
  the address anything, online or offline;
- it patches every crate the app names with the checkout's own directory of it;
- it patches each crates.io crate SeedDesk keeps a changed copy of below
  `third-party/` for its apps (`CARRIED_PATCHES`, the root manifest's
  `[patch.crates-io]`) with that copy, whenever a SeedDesk package the app
  reaches depends on the crate; and
- it names the app's directory below the checkout in the environment
  (`SEEDDESK_PACKAGE_DIRECTORY` and `SEEDDESK_SOURCE_DIRECTORY`), by which
  seeddesk-app-commons' location macros name the app's own files. The rustc
  wrapper `scripts/cargo.sh` compiles through names every package its own
  directory and compiler working directory instead; this is what a build that
  compiles the app through Cargo alone names its files by.
  It names there too the complete inventory of the app's third-party notices
  (`SEEDDESK_APP_NOTICE_INVENTORY`), which seeddesk-app-toolkit's About
  window compiles in, read from the app's lockfile and own files and written
  below the checkout's `target/` (`scripts/third_party_notices.py export`).

The Cargo home is everything a build outside SeedDesk's tools needs, such as
an asset repository's own release workflow: it runs `cargo-home` and then plain
Cargo. So each variable SeedDesk's packages read while they compile is set
either by that package's own build script or here (`SUPPLIED_ENVIRONMENT`),
never by `scripts/cargo.sh` alone, which every such build would lack.

A patched crate is a path package, so a lockfile records it exactly as it
recorded a path dependency — its name, version and dependencies, with no source
and no path — and an app's `Cargo.lock` is the same wherever the app and the
checkout lie. Only the crates an app names are patched: Cargo writes a
`[[patch.unused]]` entry into the lockfile for every patch its graph leaves
unused, which would tie every app's lockfile to the whole list SeedDesk offers.

A carried copy is patched for the same reason only into a graph that holds the
crate, and then always: SeedDesk's own packages build on the copy's changes,
and a graph holds one source of each crate, so the app's own dependency on the
same crate takes the copy too. Whether a graph holds it is read from the
manifests alone, without resolving anything: the SeedDesk packages the named
crates reach by path, each counted once, declaring the crate as a dependency
of their build (a package outside the app's workspace never resolves its dev
dependencies). Optional dependencies count, so a package that names the crate
is never built against crates.io's release instead.

A Git placeholder (`git = "https://seeddesk.invalid/..."`) was measured and
refused: Cargo loads a Git source before it applies a patch to a dependency the
lockfile does not hold yet, and refuses to replace a Git source the lockfile
does not pin, so no app could add a SeedDesk crate or be updated without
reaching the address. A `paths` override needs the original source even to
build.
"""

from __future__ import annotations

import argparse
import json
import os
from collections.abc import Iterable
from pathlib import Path, PurePosixPath
import subprocess
import sys
import tomllib

SCRIPTS = Path(__file__).resolve().parent
if str(SCRIPTS) not in sys.path:
    sys.path.insert(0, str(SCRIPTS))
import atomic_file  # noqa: E402

#: The registry an app names SeedDesk's crates from.
REGISTRY = "seeddesk-app-api"
#: Where that registry would be: nowhere. RFC 6761 reserves `.invalid`, and the
#: replacement below means Cargo never asks it anything.
PLACEHOLDER_INDEX = "sparse+https://seeddesk.invalid/app-api/"
#: The local registry, empty, that stands in for the placeholder, below the
#: Cargo home the configuration is written into.
OFFLINE_REGISTRY = "seeddesk-app-api-registry"
#: The file a Cargo home's configuration is read from.
CONFIGURATION = "config.toml"
#: Where the app lies below the checkout, which seeddesk-app-commons' location
#: macros name its files by (`scripts/dependency_rustc.py` names the same).
PACKAGE_DIRECTORY = "SEEDDESK_PACKAGE_DIRECTORY"
#: Where relative compiler source paths start below the checkout for Cargo
#: builds outside `scripts/cargo.sh` (`scripts/dependency_rustc.py` names the
#: same).
SOURCE_DIRECTORY = "SEEDDESK_SOURCE_DIRECTORY"
#: The complete inventory of the app's third-party notices, which
#: seeddesk-app-toolkit's About window compiles in.
NOTICE_INVENTORY = "SEEDDESK_APP_NOTICE_INVENTORY"
#: Where `cargo-home` exports that inventory below the checkout, in a
#: directory named after the app's own.
NOTICE_EXPORTS = "target/seeddesk-app-notices"
#: Every variable the Cargo home's configuration can set for the compilation.
SUPPLIED_ENVIRONMENT = (PACKAGE_DIRECTORY, SOURCE_DIRECTORY, NOTICE_INVENTORY)

DEFINITIONS = "TestJobDefinitions.json"
OFFERED_FIELD = "app_api_crates"
#: Where SeedDesk's packages lie: one directory each, below these.
PACKAGE_PARENTS = ("crates", "crates/apps")
DEPENDENCY_TABLES = ("dependencies", "dev-dependencies", "build-dependencies")
#: What a package that is no workspace member, as every SeedDesk package in an
#: app's graph is, builds with: Cargo resolves no dev dependency of it.
BUILT_TABLES = ("dependencies", "build-dependencies")
#: The crates.io crates whose changed copy below `third-party/` every app graph
#: holding them takes, by the root manifest's `[patch.crates-io]`. The shared
#: window shell builds on the toolkit copy's window close phase
#: (`python3 scripts/vendored_crates.py diff smithay-client-toolkit`).
CARRIED_PATCHES = ("smithay-client-toolkit",)
ROOT_MANIFEST = "Cargo.toml"
MAX_MANIFEST_BYTES = 1024 * 1024
#: An app is one bounded tree; this many of its own manifests is plenty.
MAX_APP_PACKAGES = 64


class InterfaceError(ValueError):
    """The app interface or one app's use of it cannot be resolved."""


def _manifest(path: Path) -> dict:
    try:
        if path.is_symlink() or not path.is_file():
            raise InterfaceError(f"{path} is not a regular Cargo manifest")
        if path.stat().st_size > MAX_MANIFEST_BYTES:
            raise InterfaceError(f"{path} is larger than a Cargo manifest may be")
        return tomllib.loads(path.read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError, tomllib.TOMLDecodeError) as error:
        raise InterfaceError(f"cannot read the Cargo manifest {path}: {error}") from error


def packages(root: Path) -> dict[str, Path]:
    """Every package below `PACKAGE_PARENTS`, with the directory that holds it:
    the offered crates and every SeedDesk crate they reach by path, so every
    SeedDesk package an app's graph can hold."""

    directories: dict[str, Path] = {}
    for parent in PACKAGE_PARENTS:
        for manifest in sorted((root / parent).glob("*/Cargo.toml")):
            package = _manifest(manifest).get("package")
            if isinstance(package, dict) and isinstance(package.get("name"), str):
                directories.setdefault(package["name"], manifest.parent)
    return directories


def offered(root: Path) -> dict[str, Path]:
    """Every crate SeedDesk offers its apps, with the directory that holds it."""

    try:
        document = json.loads((root / DEFINITIONS).read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError, json.JSONDecodeError) as error:
        raise InterfaceError(f"cannot read {DEFINITIONS}: {error}") from error
    names = document.get(OFFERED_FIELD) if isinstance(document, dict) else None
    if not isinstance(names, list) or not all(isinstance(name, str) for name in names):
        raise InterfaceError(f"{DEFINITIONS} lists no {OFFERED_FIELD!r}")
    directories = packages(root)
    missing = [name for name in names if name not in directories]
    if missing:
        raise InterfaceError(
            f"{DEFINITIONS} offers apps {', '.join(missing)} in {OFFERED_FIELD!r}, "
            f"but no package below {' or '.join(PACKAGE_PARENTS)} has that name")
    return {name: directories[name] for name in names}


def _dependencies(document: dict) -> list[tuple[str, object]]:
    """Every dependency one manifest declares, in every table and target."""

    tables = [document.get(key) for key in DEPENDENCY_TABLES]
    targets = document.get("target")
    if isinstance(targets, dict):
        tables.extend(specification.get(key) for specification in targets.values()
                      if isinstance(specification, dict) for key in DEPENDENCY_TABLES)
    return [item for table in tables if isinstance(table, dict) for item in table.items()]


def _built_dependencies(document: dict) -> list[tuple[str, object]]:
    """Every dependency one manifest builds with when it is no workspace
    member: its normal and build dependencies, in every target."""

    tables = [document.get(key) for key in BUILT_TABLES]
    targets = document.get("target")
    if isinstance(targets, dict):
        tables.extend(specification.get(key) for specification in targets.values()
                      if isinstance(specification, dict) for key in BUILT_TABLES)
    return [item for table in tables if isinstance(table, dict) for item in table.items()]


def carried_copies(root: Path) -> dict[str, Path]:
    """SeedDesk's own copies of `CARRIED_PATCHES`, with the directory the root
    manifest patches each with. A checkout without a root manifest carries
    none."""

    manifest = root / ROOT_MANIFEST
    if not manifest.exists() and not manifest.is_symlink():
        return {}
    patches = _manifest(manifest).get("patch")
    crates_io = patches.get("crates-io") if isinstance(patches, dict) else None
    copies: dict[str, Path] = {}
    for name in CARRIED_PATCHES:
        value = crates_io.get(name) if isinstance(crates_io, dict) else None
        if not isinstance(value, dict) or not isinstance(value.get("path"), str):
            continue
        path = PurePosixPath(value["path"])
        if path.is_absolute() or ".." in path.parts or path.parts[:1] != ("third-party",):
            raise InterfaceError(
                f"{ROOT_MANIFEST} patches {name} with {value['path']}, which is no directory below third-party/")
        copies[name] = root / path
    return copies


def reached(root: Path, crates: Iterable[str]) -> dict[str, Path]:
    """Every SeedDesk package `crates` reach by path, themselves included,
    with the directory that holds it: what of SeedDesk a graph naming them
    builds. Each package is read once."""

    directories = packages(root)
    by_directory = {Path(os.path.normpath(directory.absolute())): name
                    for name, directory in directories.items()}
    found: dict[str, Path] = {}
    pending = [crate for crate in crates if crate in directories]
    while pending:
        name = pending.pop()
        if name in found:
            continue
        directory = directories[name]
        found[name] = directory
        for _key, specification in _built_dependencies(_manifest(directory / "Cargo.toml")):
            if isinstance(specification, dict) and isinstance(specification.get("path"), str):
                target = Path(os.path.normpath(directory.absolute() / specification["path"]))
                other = by_directory.get(target)
                if other is not None and other not in found:
                    pending.append(other)
    return found


def carried(root: Path, crates: Iterable[str]) -> dict[str, Path]:
    """The carried copies a graph naming the interface crates `crates` takes:
    those of the crates a SeedDesk package it reaches depends on, and no
    other, for Cargo records every unused patch in the lockfile."""

    copies = carried_copies(root)
    if not copies:
        return {}
    wanted: set[str] = set()
    for directory in reached(root, crates).values():
        for key, specification in _built_dependencies(_manifest(directory / "Cargo.toml")):
            crate = specification.get("package", key) if isinstance(specification, dict) else key
            if isinstance(crate, str) and crate in copies:
                wanted.add(crate)
    return {name: copies[name] for name in CARRIED_PATCHES if name in wanted}


def interface_crate(key: str, specification: object) -> str | None:
    """The crate one dependency names from SeedDesk's app interface, or `None`
    for a dependency that names something else."""

    if not isinstance(specification, dict) or specification.get("registry") != REGISTRY:
        return None
    package = specification.get("package", key)
    return package if isinstance(package, str) else key


def has_dev_dependencies(manifest: Path) -> bool:
    """Whether tests need this package to be a Cargo workspace member.

    Cargo can test a dependency package from a consumer's graph only while
    that package has no dev dependencies, including target-specific ones.
    """

    document = _manifest(manifest)
    tables = [document.get("dev-dependencies")]
    targets = document.get("target", {})
    if isinstance(targets, dict):
        tables.extend(target.get("dev-dependencies") for target in targets.values()
                      if isinstance(target, dict))
    return any(isinstance(table, dict) and bool(table) for table in tables)


def standalone_test_manifest(root: Path, package: str) -> Path | None:
    """The own test scope of a shared app crate with dev dependencies."""

    directory = packages(root).get(package)
    if directory is None or directory.parent != root / "crates/apps":
        return None
    manifest = directory / "Cargo.toml"
    if not has_dev_dependencies(manifest):
        return None
    if not isinstance(_manifest(manifest).get("workspace"), dict):
        raise InterfaceError(f"{manifest}: a shared package with dev dependencies needs its own [workspace] test scope")
    return manifest


def test_manifest(root: Path, manifest: Path, arguments: list[str]) -> Path:
    """Route one selected shared package to its genuine, locked test scope.

    Leave ordinary app/root selections alone. A multi-package command must
    be split rather than silently dropping its other selected packages.
    """

    selected: list[str] = []
    workspace = False
    arguments = arguments[:arguments.index("--")] if "--" in arguments else arguments
    index = 0
    while index < len(arguments):
        argument = arguments[index]
        if argument in ("-p", "--package") and index + 1 < len(arguments):
            index += 1
            selected.append(arguments[index])
        elif argument.startswith("--package="):
            selected.append(argument.partition("=")[2])
        elif argument.startswith("-p") and len(argument) > 2:
            selected.append(argument[2:])
        elif argument in ("--workspace", "--all"):
            workspace = True
        index += 1
    scopes = [own for package in selected
              if (own := standalone_test_manifest(root, package)) is not None]
    if not scopes:
        return manifest
    if len(selected) != 1 or workspace:
        raise InterfaceError("test a shared package with dev dependencies separately from other packages")
    own = scopes[0]
    if manifest != own and any(argument in ("--features", "-F", "--all-features", "--no-default-features")
                               or argument.startswith(("--features=", "-F"))
                               for argument in arguments):
        raise InterfaceError(
            "select features in the shared package's own test workspace: "
            f"--manifest-path {own.relative_to(root).as_posix()}")
    lockfile = own.with_name("Cargo.lock")
    if lockfile.is_symlink() or not lockfile.is_file():
        relative = own.relative_to(root).as_posix()
        raise InterfaceError(
            f"{relative} needs its own test lockfile; write it with "
            f"./scripts/cargo.sh --manifest-path {relative} lock")
    return own


def check_direct_dependencies(document: dict, manifest: object) -> None:
    """Apps declare dependencies directly, including their own workspace members."""
    workspace = document.get("workspace")
    inherited = (isinstance(workspace, dict) and "dependencies" in workspace
                 or any(isinstance(specification, dict) and specification.get("workspace") is True
                        for _name, specification in _dependencies(document)))
    if inherited:
        raise InterfaceError(
            f'{manifest}: an app declares every dependency directly; workspace dependency inheritance '
            f'is not supported. Name a SeedDesk crate as name = {{ version = "*", registry = "{REGISTRY}" }}')


def named(manifest: Path) -> tuple[str, ...]:
    """The interface crates an app's packages name, in the order they name them.

    The packages are the app's own: the manifest, the members its workspace
    lists and every package its path dependencies reach inside the app's
    directory. A path that leaves the directory is not followed: no app may
    name where anything outside it lies, and `make tree-check` refuses one that
    tries.
    """

    directory = Path(os.path.normpath(manifest.parent.absolute()))
    found: dict[str, None] = {}
    pending = [Path(os.path.normpath(manifest.absolute()))]
    seen: set[Path] = set()
    while pending:
        current = pending.pop(0)
        if current in seen:
            continue
        seen.add(current)
        if len(seen) > MAX_APP_PACKAGES:
            raise InterfaceError(f"{manifest} reaches more than {MAX_APP_PACKAGES} packages of its own")
        document = _manifest(current)
        check_direct_dependencies(document, current)
        members = document.get("workspace", {}).get("members", []) if isinstance(
            document.get("workspace"), dict) else []
        reached = [member for member in members if isinstance(member, str)]
        for key, specification in _dependencies(document):
            crate = interface_crate(key, specification)
            if crate is not None:
                found.setdefault(crate)
            elif isinstance(specification, dict) and isinstance(specification.get("path"), str):
                reached.append(specification["path"])
        for relative in reached:
            target = Path(os.path.normpath(current.parent / relative)) / "Cargo.toml"
            if target.parent == directory or directory in target.parents:
                pending.append(target)
    return tuple(found)


def configuration(root: Path, manifest: Path, offline_registry: Path,
                  notice_inventory: Path | None = None) -> str:
    """The Cargo configuration that resolves `manifest`'s interface crates in
    `root`'s checkout, with `offline_registry` as the empty stand-in, and
    names `notice_inventory` to the compilation when there is one."""

    crates = named(manifest)
    available = offered(root) if crates else {}
    unoffered = [crate for crate in crates if crate not in available]
    if unoffered:
        raise InterfaceError(
            f"{manifest} names {', '.join(unoffered)} from SeedDesk's app interface, which offers "
            f"only what {DEFINITIONS} lists in {OFFERED_FIELD!r}")
    lines = [
        "# Written by scripts/app_api.py for one app manifest; see that file.",
        f"[registries.{REGISTRY}]",
        f"index = {json.dumps(PLACEHOLDER_INDEX)}",
        "",
        f"[source.{REGISTRY}-placeholder]",
        f"registry = {json.dumps(PLACEHOLDER_INDEX)}",
        f"replace-with = {json.dumps(OFFLINE_REGISTRY)}",
        "",
        f"[source.{OFFLINE_REGISTRY}]",
        f"local-registry = {json.dumps(os.fspath(offline_registry))}",
        "",
        f"[patch.{REGISTRY}]",
    ]
    # Absolute, whatever root the caller named: Cargo reads a relative path in
    # a Cargo home's configuration against the home's parent directory, not
    # against the checkout.
    lines.extend(f"{json.dumps(crate)} = {{ path = {json.dumps(os.path.abspath(available[crate]))} }}"
                 for crate in crates)
    copies = carried(root, crates) if crates else {}
    if copies:
        lines.extend(["", "[patch.crates-io]"])
        lines.extend(f"{json.dumps(name)} = {{ path = {json.dumps(os.path.abspath(path))} }}"
                     for name, path in copies.items())
    # Lexically, as Cargo names the app: through the link a repository's app is
    # reached by. An app outside the checkout has no such directory, and its
    # locations refuse to compile.
    environment = []
    directory = os.path.relpath(os.path.abspath(manifest.parent), os.path.abspath(root))
    if directory != "." and directory.split(os.sep, 1)[0] != "..":
        environment.append(f"{PACKAGE_DIRECTORY} = {json.dumps(directory)}")
        environment.append(f"{SOURCE_DIRECTORY} = {json.dumps(directory)}")
    if notice_inventory is not None:
        environment.append(f"{NOTICE_INVENTORY} = {json.dumps(os.path.abspath(notice_inventory))}")
    if environment:
        lines.extend(["", "[env]", *environment])
    return "\n".join(lines) + "\n"


def export_notices(root: Path, manifest: Path) -> Path | None:
    """Export the complete inventory of the third-party notices of
    `manifest`'s app below `root`'s `target/`, and name the exported file;
    None for a package that is no app with a lockfile of its own.

    The path stays the same from one invocation to the next, wherever the
    Cargo home lies: Cargo compiles the About window again whenever the name
    changes, and `scripts/cargo.sh` makes a new Cargo home every time."""

    directory = Path(os.path.abspath(manifest.parent))
    if not ((directory / "Cargo.lock").is_file() and (directory / "seeddesk-app.toml").is_file()):
        return None
    output = Path(os.path.abspath(root)) / NOTICE_EXPORTS / directory.name
    try:
        subprocess.run([sys.executable, "-I", "-B", os.fspath(SCRIPTS / "third_party_notices.py"), "export",
                        "--root", os.path.abspath(root), "--app-directory", os.fspath(directory),
                        "--output", os.fspath(output)], check=True)
    except (OSError, subprocess.CalledProcessError) as error:
        raise InterfaceError(f"cannot export the third-party notices of {directory}: {error}") from error
    return output / "inventory.json"


def prepare_cargo_home(
    root: Path, manifest: Path, cargo_home: Path, *, source_only: bool = False
) -> None:
    """Make `cargo_home` resolve `manifest`'s interface crates in `root`'s
    checkout. Source-only formatting needs the registry/path configuration but
    never exports dependency notices or materializes their archives."""

    offline_registry = cargo_home / OFFLINE_REGISTRY
    inventory = None if source_only else export_notices(root, manifest)
    text = configuration(root, manifest, offline_registry, inventory)
    # A local registry is a directory with an index; this one indexes nothing.
    (offline_registry / "index").mkdir(parents=True, exist_ok=True)
    atomic_file.write_text(cargo_home / CONFIGURATION, text)


def main() -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n", 1)[0])
    commands = parser.add_subparsers(dest="command", required=True)
    home = commands.add_parser(
        "cargo-home", help="write the configuration that resolves an app's interface crates")
    home.add_argument("--root", type=Path, required=True, help="SeedDesk's checkout")
    home.add_argument("--manifest", type=Path, required=True, help="the app's Cargo.toml")
    home.add_argument("--cargo-home", type=Path, required=True, help="the Cargo home to configure")
    home.add_argument("--source-only", action="store_true",
                      help="resolve local formatting inputs without exporting dependency notices")
    listing = commands.add_parser(
        "packages", help="print the name of every SeedDesk package an app's graph can hold, one per line")
    listing.add_argument("--root", type=Path, required=True, help="SeedDesk's checkout")
    tests = commands.add_parser("test-manifest", help="name the locked scope for a test selection")
    tests.add_argument("--root", type=Path, required=True)
    tests.add_argument("--manifest", type=Path, required=True)
    tests.add_argument("arguments", nargs=argparse.REMAINDER)
    arguments = parser.parse_args()
    try:
        if arguments.command == "packages":
            print("\n".join(packages(arguments.root)))
            return 0
        if arguments.command == "test-manifest":
            selection = arguments.arguments
            if selection[:1] == ["--"]:
                selection = selection[1:]
            print(test_manifest(arguments.root, arguments.manifest, selection))
            return 0
        prepare_cargo_home(arguments.root, arguments.manifest, arguments.cargo_home,
                           source_only=arguments.source_only)
    except (InterfaceError, OSError) as error:
        print(f"SeedDesk's app interface: {error}", file=sys.stderr)
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
