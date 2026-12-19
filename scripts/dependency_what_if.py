#!/usr/bin/env python3
"""Measure what a proposed change to Cargo manifests does to every lockfile,
writing none of them.

    python3 scripts/dependency_what_if.py --patch CHANGE.diff [--json]
    python3 scripts/dependency_what_if.py --worktree [--json]

A dependency review asks questions such as "does turning off this feature
remove that crate?" or "which lockfiles lose hashbrown if Fontdue takes the
standard map?". This answers them by resolving rather than by estimate. It
re-resolves every lockfile that keeps SeedDesk's dependency policy -- the root
workspace's, every app's, every shared crate's that has its own, and those of
the apps of the asset repositories the trusted host names
(`scripts/app_location.py`) -- once as the tree stands and once with the
change. Per lockfile it names the packages that would disappear, appear or
change version, by name, version and source, and then the distinct identities
across all of them, with how many lockfiles still hold each. The set of
lockfiles is the union of the scopes each tree owns, using the discovery rules
`make lockfiles` uses
(`scripts/dependency_updates.py`, `inventory_scopes`); a repository that keeps
its own dependencies is named as left out.

The change is either a patch against the tree (`--patch`, as `git diff`
writes one: SeedDesk's paths, an asset repository's below
`app-repositories/<name>/`, or relative to one repository with
`--repository NAME`), or the uncommitted edits of the checkouts' working trees
(`--worktree`), measured against their `HEAD`. Cargo inputs and app discovery
metadata are preserved. Changes to repository `dependency_policy` are refused:
exclusion does not mean dependencies disappeared. Only manifests and lockfiles
matter to resolving; the patch's other files are applied as well, so that it
must apply to the tree as a whole, and then stand empty like every source.

Nothing the tool reads is written: neither the checkout, nor its
`app-repositories/` links, nor any asset repository's clone, so it runs as well
on a read-only tree such as the copy of canonical a Mutator chat reads. Both
trees are mirrored into a throwaway directory as `scripts/cargo_lockfile.py`
mirrors one, with Cargo inputs and the discovery metadata copied and source
files left as empty stand-ins. Cargo writes only in those mirrors. A
patch is applied to copies of the files it names.

Resolution is `cargo update --workspace --offline`, the command
`scripts/cargo_lockfile.py` runs, which keeps every release a lockfile holds
and only drops what the change makes unreachable and adds what it makes
reachable. crates.io is a local registry made of the index records local
caches already hold: what this checkout's own Cargo runs kept
(`scripts/cargo.sh`, `KEPT_CARGO_CACHE`), SeedDesk's shared dependency-record
cache (`scripts/dependency_record_cache.py`, `~/.cache/seeddesk/dependency-records/v1`),
and the invoking account's Cargo home (`~/.cargo`), in that order. The shared
dependency-record cache is read strictly read-only, ignoring advisory TTL
expiry and never deleting or rewriting entries; lockfile SHA-256 checksums
authenticate pinned releases. Nothing can reach the network, and Cargo is never
asked to download a crate. A release local caches hold no record of is named as
missing, never fetched.

Before anything is compared, the unmodified tree must re-resolve each lockfile
to exactly the bytes it holds. A lockfile that does not, or that cannot be
resolved, is reported as not compared, with the reason, rather than having a
difference counted as the change's. The exit status is 1 when any lockfile was
not compared.
"""

from __future__ import annotations

import sys

# Never write a bytecode cache beside the scripts: the checkout is only read.
sys.dont_write_bytecode = True

import argparse  # noqa: E402
from concurrent.futures import ThreadPoolExecutor  # noqa: E402
from dataclasses import dataclass  # noqa: E402
import hashlib  # noqa: E402
import json  # noqa: E402
import math  # noqa: E402
import os  # noqa: E402
from pathlib import Path, PurePosixPath  # noqa: E402
import pwd  # noqa: E402
import re  # noqa: E402
import shutil  # noqa: E402
import stat  # noqa: E402
import subprocess  # noqa: E402
import tempfile  # noqa: E402
from typing import Iterable, Sequence  # noqa: E402

_SCRIPTS_DIRECTORY = Path(__file__).resolve().parent
if str(_SCRIPTS_DIRECTORY) not in sys.path:
    sys.path.insert(0, str(_SCRIPTS_DIRECTORY))
import app_location  # noqa: E402
import atomic_file  # noqa: E402
import cargo_lockfile  # noqa: E402
from cargo_lockfile import Entry, LockfileError  # noqa: E402
import dependency_record_cache  # noqa: E402
from dependency_security import (  # noqa: E402
    CRATES_IO_INDEX,
    CRATES_IO_SOURCE,
    PACKAGE_NAME,
    PublicRecordCache,
    sparse_index_path,
)
import dependency_updates  # noqa: E402

REPORT_SCHEMA = 1
GIT = "/usr/bin/git"
COPIED_NAMES = cargo_lockfile.COPIED_NAMES | {app_location.APP_MANIFEST, app_location.REPOSITORY_SETTINGS, "programs.json"}

REGISTRY_NAME = "seeddesk-cached-index"
#: What `scripts/cargo.sh` keeps of a checkout's own Cargo runs (KEPT_CARGO_CACHE).
KEPT_CACHE = Path("target/seeddesk-kept-crates")
CACHED_INDEX = "registry/index/index.crates.io-*/.cache"
#: Binary record format from Cargo's sources/registry/index/cache.rs: version byte (3), u32le index
#: schema (2), revision, then NUL-terminated version and index-line pairs.
CACHE_VERSION = 3
INDEX_SCHEMA = 2
MAX_RECORD_BYTES = 64 * 1024 * 1024
MAX_RECORDS = 100_000
MAX_PATCH_BYTES = 64 * 1024 * 1024
MAX_TREE_PATHS = cargo_lockfile.MAX_GIT_PATHS
RECORD_KEY = re.compile(r"[0-9a-f]{64}\Z")
NO_MATCHING_PACKAGE = re.compile(r"no matching package named `([^`]+)` found")
NO_MATCHING_VERSION = re.compile(r"failed to select a version for the requirement `([^` ]+) = \"([^\"]*)\"`")
GIT_OFFLINE = "can't checkout from"
OFFLINE_REMINDERS = ("offline mode (via `--offline`) can sometimes", "retry without `--offline`",
                     "you're using offline mode")


class WhatIfError(RuntimeError):
    """The change cannot be measured at all."""




@dataclass(frozen=True)
class CachedRelease:
    version: str
    checksum: str | None
    line: bytes


@dataclass(frozen=True)
class MissingRecord:
    """One crates.io release or requirement absent from local caches."""

    name: str
    #: The exact locked version, a Cargo version requirement, or `None` when unknown.
    version: str | None
    detail: str

    def format_line(self) -> str:
        label = f"{self.name} {self.version}" if self.version else self.name
        return f"{label}: {self.detail}"


def dependency_record_key(name: str) -> str:
    """The filename `GlobalRecordCache` stores crates.io's sparse-index record
    of `name` under, matching `PublicRecords.registry_index_name`."""

    identity = PublicRecordCache.key("GET", f"{CRATES_IO_INDEX}/{sparse_index_path(name)}", None)
    return dependency_record_cache.GlobalRecordCache.key(identity)


def parse_sparse_index_record(name: str, data: bytes) -> dict[str, CachedRelease]:
    """Every release one crates.io sparse-index JSON-lines record of `name`
    holds, by version.

    Raises ValueError, in words, for a record this does not read.
    """

    releases: dict[str, CachedRelease] = {}
    for raw_line in data.splitlines():
        line = raw_line.rstrip(b"\r")
        if not line.strip():
            continue
        try:
            record = json.loads(line)
        except ValueError as error:
            raise ValueError(f"holds a line that is not JSON: {error}") from None
        if (not isinstance(record, dict) or not isinstance(record.get("name"), str)
                or record["name"].casefold() != name.casefold() or not isinstance(record.get("vers"), str)):
            raise ValueError("holds a line that is not a release of it")
        checksum = record.get("cksum")
        releases[record["vers"]] = CachedRelease(
            record["vers"], checksum if isinstance(checksum, str) else None, line)
    if not releases:
        raise ValueError("holds no releases")
    return releases


def _owned_readable_directory(path: Path) -> bool:
    try:
        metadata = path.lstat()
    except OSError:
        return False
    return (stat.S_ISDIR(metadata.st_mode) and metadata.st_uid == os.geteuid()
            and not (metadata.st_mode & 0o077))


def _read_dependency_record_body(path: Path) -> bytes | None:
    """Read one verified `GlobalRecordCache` payload strictly read-only,
    ignoring advisory TTL expiry and never modifying or unlinking it."""

    for _attempt in range(2):
        try:
            descriptor = os.open(path, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW | os.O_NONBLOCK)
        except OSError:
            return None
        try:
            with os.fdopen(descriptor, "rb") as stream:
                metadata = os.fstat(stream.fileno())
                if metadata.st_nlink == 0:
                    continue
                if (not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != os.geteuid()
                        or metadata.st_mode & 0o077 or metadata.st_nlink != 1
                        or metadata.st_size > (dependency_record_cache.MAX_RECORD_BYTES
                                               + dependency_record_cache.MAX_HEADER_BYTES)):
                    return None
                header_raw = stream.readline(dependency_record_cache.MAX_HEADER_BYTES + 1)
                if len(header_raw) > dependency_record_cache.MAX_HEADER_BYTES or not header_raw.endswith(b"\n"):
                    return None
                body = stream.read(dependency_record_cache.MAX_RECORD_BYTES + 1)
        except OSError:
            return None
        try:
            header = json.loads(header_raw)
        except ValueError:
            return None
        if not isinstance(header, dict):
            return None
        fetched, expires = header.get("fetched"), header.get("expires")
        if (header.get("key") != path.name or header.get("schema") != 1
                or type(fetched) not in (int, float) or type(expires) not in (int, float)
                or not math.isfinite(fetched) or not math.isfinite(expires)
                or not (dependency_record_cache.MIN_LIFETIME
                        <= expires - fetched
                        <= dependency_record_cache.MAX_LIFETIME)
                or len(body) > dependency_record_cache.MAX_RECORD_BYTES
                or hashlib.sha256(body).hexdigest() != header.get("sha256")):
            return None
        return body
    return None


def _sparse_index_crate_name(key: str, body: bytes) -> str | None:
    """The crate name `body` holds a crates.io sparse-index record for if
    `key` matches that crate's `GlobalRecordCache` key, else `None`."""

    first = next((line.rstrip(b"\r") for line in body.splitlines() if line.strip()), None)
    if first is None:
        return None
    try:
        record = json.loads(first)
    except ValueError:
        return None
    if not isinstance(record, dict):
        return None
    name = record.get("name")
    if (not isinstance(name, str) or not PACKAGE_NAME.fullmatch(name)
            or not isinstance(record.get("vers"), str)):
        return None
    if dependency_record_key(name) != key:
        return None
    return name


def _cargo_cache_directories(homes: Iterable[Path]) -> list[Path]:
    directories: list[Path] = []
    for home in homes:
        # Of one home's crates.io caches (one per Cargo release that named
        # them differently), the most recently written first.
        found = [path for path in home.glob(CACHED_INDEX) if path.is_dir() and not path.is_symlink()]
        directories += sorted(found, key=lambda path: (-path.stat().st_mtime, path.as_posix()))
    return directories


def parse_cached_record(name: str, data: bytes) -> dict[str, CachedRelease]:

    if len(data) < 5 or data[0] != CACHE_VERSION:
        version = data[0] if data else "nothing"
        raise ValueError(f"is in Cargo's cache format {version}, and this reads format {CACHE_VERSION}")
    schema = int.from_bytes(data[1:5], "little")
    if schema != INDEX_SCHEMA:
        raise ValueError(f"is of index schema {schema}, and this reads schema {INDEX_SCHEMA}")
    # The revision, then version and line in turn, each ended by NUL: the
    # split leaves one empty field after the last of them.
    fields = data[5:].split(b"\0")
    if len(fields) < 2 or fields[-1] != b"" or len(fields) % 2:
        raise ValueError("is truncated")
    releases: dict[str, CachedRelease] = {}
    for line in fields[2:-1:2]:
        try:
            record = json.loads(line)
        except ValueError as error:
            raise ValueError(f"holds a line that is not JSON: {error}") from None
        if not isinstance(record, dict) or not isinstance(record.get("name"), str) \
                or record["name"].casefold() != name.casefold() or not isinstance(record.get("vers"), str):
            raise ValueError("holds a line that is not a release of it")
        checksum = record.get("cksum")
        releases[record["vers"]] = CachedRelease(
            record["vers"], checksum if isinstance(checksum, str) else None, line)
    return releases


class CachedIndex:
    """Cached crates.io index (read once, never fetched) in priority order: kept checkout downloads,
    shared dependency-record caches (`dependency-records/v1`), then shared Cargo homes (first wins).
    """

    def __init__(self, directories: Sequence[Path] = (), *, record_caches: Sequence[Path] = ()) -> None:
        self.directories: tuple[Path, ...] = ()
        self.record_caches: tuple[Path, ...] = ()
        #: Every crate the caches hold a record of, by its lowercase name.
        self.records: dict[str, dict[str, CachedRelease]] = {}
        #: Records that could not be read, and why, by lowercase name.
        self.unreadable: dict[str, str] = {}
        self._count = 0
        self.add_cargo_directories(directories)
        for cache in record_caches:
            self.add_record_cache(cache)

    @classmethod
    def of_cargo_homes(cls, homes: Iterable[Path], *, record_caches: Iterable[Path] = ()) -> CachedIndex:
        return cls(_cargo_cache_directories(homes), record_caches=tuple(record_caches))

    @classmethod
    def of_local_caches(
        cls,
        kept_homes: Iterable[Path],
        record_caches: Iterable[Path],
        cargo_homes: Iterable[Path],
    ) -> CachedIndex:
        index = cls()
        index.add_cargo_directories(_cargo_cache_directories(kept_homes))
        for cache in record_caches:
            index.add_record_cache(cache)
        index.add_cargo_directories(_cargo_cache_directories(cargo_homes))
        return index

    def _count_record(self) -> None:
        self._count += 1
        if self._count > MAX_RECORDS:
            raise WhatIfError(f"Local caches hold more than {MAX_RECORDS} index records")

    def add_cargo_directories(self, directories: Sequence[Path]) -> None:
        self.directories = (*self.directories, *directories)
        for directory in directories:
            for current, directories_below, files in os.walk(directory):
                directories_below.sort()
                for file_name in sorted(files):
                    path = Path(current) / file_name
                    # Dot-named files are Cargo's own bookkeeping.
                    if file_name.startswith(".") or path.is_symlink() or not path.is_file():
                        continue
                    self._count_record()
                    self._add(file_name.lower(), path)

    def add_record_cache(self, directory: Path) -> None:
        """Load crates.io sparse-index records from a `GlobalRecordCache` store
        strictly read-only, ignoring advisory TTL expiry and non-index entries."""

        self.record_caches = (*self.record_caches, directory)
        records_dir = directory / "records"
        if not (_owned_readable_directory(directory) and _owned_readable_directory(records_dir)):
            return
        try:
            names = sorted(os.listdir(records_dir))
        except OSError:
            return
        for file_name in names:
            if not RECORD_KEY.fullmatch(file_name):
                continue
            path = records_dir / file_name
            self._count_record()
            self._add_dependency_record(path)

    def _add(self, name: str, path: Path) -> None:
        try:
            if path.stat().st_size > MAX_RECORD_BYTES:
                raise ValueError(f"is larger than {MAX_RECORD_BYTES} bytes")
            releases = parse_cached_record(name, path.read_bytes())
        except (OSError, ValueError) as error:
            self.unreadable.setdefault(name, f"{path} {error}")
            return
        self._merge(name, releases)

    def _add_dependency_record(self, path: Path) -> None:
        body = _read_dependency_record_body(path)
        if body is None:
            return
        name = _sparse_index_crate_name(path.name, body)
        if name is None:
            return
        lowered = name.lower()
        try:
            releases = parse_sparse_index_record(name, body)
        except ValueError as error:
            self.unreadable.setdefault(lowered, f"{path} {error}")
            return
        self._merge(lowered, releases)

    def _merge(self, name: str, releases: dict[str, CachedRelease]) -> None:
        known = self.records.setdefault(name, {})
        for version, release in releases.items():
            known.setdefault(version, release)

    def releases(self, name: str) -> dict[str, CachedRelease]:
        return self.records.get(name.lower(), {})

    def write_registry(self, destination: Path) -> None:

        for name, releases in self.records.items():
            path = destination / "index" / sparse_index_path(name)
            path.parent.mkdir(parents=True, exist_ok=True)
            atomic_file.write_bytes(path, b"".join(release.line + b"\n" for release in releases.values()))
        (destination / "index").mkdir(parents=True, exist_ok=True)

    def missing_records(self, entries: Iterable[Entry]) -> tuple[MissingRecord, ...]:

        found: list[MissingRecord] = []
        for entry in entries:
            if entry.source != CRATES_IO_SOURCE:
                continue
            releases = self.releases(entry.name)
            release = releases.get(entry.version)
            if not releases:
                why = self.unreadable.get(entry.name.lower())
                detail = (f"no local cache holds a readable index record of it ({why})" if why
                          else "no local cache holds an index record of it")
                found.append(MissingRecord(entry.name, entry.version, detail))
            elif release is None:
                found.append(MissingRecord(
                    entry.name, entry.version,
                    "the cached index record lists no such release; the cache predates it"))
            elif release.checksum != entry.checksum:
                found.append(MissingRecord(
                    entry.name, entry.version,
                    "the cached index record gives it another checksum than the lockfile"))
        return tuple(found)

    def missing(self, entries: Iterable[Entry]) -> list[str]:
        """What local caches lack of the crates.io releases `entries` hold."""

        return [record.format_line() for record in self.missing_records(entries)]


def account_cargo_home() -> Path:
    """The invoking account's Cargo home, the shared cache `scripts/cargo.sh`
    reads, found from the account database rather than the environment."""

    return Path(pwd.getpwuid(os.getuid()).pw_dir) / ".cargo"


def account_record_cache() -> Path:
    return dependency_record_cache.account_directory()


@dataclass(frozen=True)
class Checkout:

    name: str
    #: Where it stands in the composed tree: `.` or `app-repositories/<name>`.
    path: PurePosixPath
    directory: Path


@dataclass(frozen=True)
class Lockfile:

    label: str
    manifest: PurePosixPath
    root_workspace: bool


def checkouts_of(root: Path, repositories: Iterable[app_location.HostRepository]) -> tuple[Checkout, ...]:
    return (Checkout("SeedDesk", PurePosixPath("."), root),
            *(Checkout(repository.name, PurePosixPath(repository.path), repository.checkout)
              for repository in repositories))


def composed_path(checkouts: Sequence[Checkout], path: Path) -> PurePosixPath:

    # A checkout may be named through a link (a copy of canonical's `current`),
    # and the catalog may name its files through the link's target.
    path = Path(os.path.realpath(path))
    directories = {checkout: Path(os.path.realpath(checkout.directory)) for checkout in checkouts}
    owners = [checkout for checkout in checkouts if path.is_relative_to(directories[checkout])]
    if not owners:
        raise WhatIfError(f"{path} lies in no checkout this measures")
    owner = max(owners, key=lambda checkout: len(directories[checkout].parts))
    return owner.path / path.relative_to(directories[owner]).as_posix()


def source_path(checkouts: Sequence[Checkout], relative: PurePosixPath) -> Path | None:
    """The file on disk `relative` names in the composed tree, or `None` where
    it names an asset repository the host did not name."""

    if relative.is_absolute() or ".." in relative.parts:
        return None
    owners = [checkout for checkout in checkouts if relative.is_relative_to(checkout.path)]
    owner = max(owners, key=lambda checkout: len(checkout.path.parts))
    if owner.name == "SeedDesk" and relative.parts[:1] == (app_location.REPOSITORIES_DIRECTORY,):
        return None
    return owner.directory / relative.relative_to(owner.path)


def _tree_paths(directory: Path) -> list[Path]:
    """What a checkout holds: what Git would commit in a Git checkout, every
    file of a plain tree such as a copy of a commit."""

    if os.path.lexists(directory / ".git"):
        try:
            return cargo_lockfile._listed(directory)
        except LockfileError as error:
            raise WhatIfError(str(error)) from error
    paths: list[Path] = []
    for current, directories, files in os.walk(directory):
        below = Path(current).relative_to(directory)
        if below == Path("."):
            # Each named repository is mirrored from its own checkout.
            directories[:] = [name for name in directories if name != app_location.REPOSITORIES_DIRECTORY]
        for name in sorted(directories):
            if (Path(current) / name).is_symlink():
                paths.append(below / name)
        directories[:] = sorted(name for name in directories if not (Path(current) / name).is_symlink())
        paths.extend(below / name for name in sorted(files))
        if len(paths) > MAX_TREE_PATHS:
            raise WhatIfError(f"{directory} holds more than {MAX_TREE_PATHS} files")
    return paths


def mirror_working_trees(checkouts: Sequence[Checkout], destination: Path) -> None:

    for checkout in checkouts:
        try:
            cargo_lockfile.mirror_paths(checkout.directory, _tree_paths(checkout.directory),
                                        destination / checkout.path, copied_names=COPIED_NAMES)
        except (LockfileError, OSError) as error:
            raise WhatIfError(f"cannot mirror {checkout.name}: {error}") from error


def _git(directory: Path, *arguments: str, input_bytes: bytes | None = None) -> bytes:
    try:
        completed = subprocess.run([GIT, "-C", str(directory), *arguments], input=input_bytes,
                                   capture_output=True, check=True, timeout=600)
    except subprocess.CalledProcessError as error:
        raise WhatIfError(f"git {arguments[0]} failed in {directory}: "
                          f"{error.stderr.decode('utf-8', 'replace').strip()}") from error
    except (OSError, subprocess.SubprocessError) as error:
        raise WhatIfError(f"git {arguments[0]} failed in {directory}: {error}") from error
    return completed.stdout


def mirror_commit(checkout: Checkout, destination: Path) -> None:
    """Mirror a checkout's `HEAD` as `mirror_working_trees` mirrors its work
    tree: Cargo inputs and scope metadata as committed, other files empty."""

    if not os.path.lexists(checkout.directory / ".git"):
        raise WhatIfError(f"--worktree compares each checkout with its HEAD, and {checkout.name} "
                          f"({checkout.directory}) is no Git checkout")
    listing = _git(checkout.directory, "ls-tree", "-r", "-z", "--full-tree", "HEAD")
    files: list[tuple[str, str, str]] = []
    for record in listing.split(b"\0"):
        if not record:
            continue
        information, _, raw_path = record.partition(b"\t")
        mode, kind, object_name = information.decode("ascii").split(" ")
        relative = os.fsdecode(raw_path)
        if kind == "blob":
            files.append((mode, object_name, relative))
    if len(files) > MAX_TREE_PATHS:
        raise WhatIfError(f"{checkout.name}'s HEAD holds more than {MAX_TREE_PATHS} files")
    wanted = [(object_name, relative) for mode, object_name, relative in files
              if mode == "120000" or PurePosixPath(relative).name in COPIED_NAMES]
    contents: dict[str, bytes] = {}
    if wanted:
        output = _git(checkout.directory, "cat-file", "--batch",
                      input_bytes=b"".join(object_name.encode() + b"\n" for object_name, _ in wanted))
        offset = 0
        for object_name, _relative in wanted:
            end = output.index(b"\n", offset)
            header = output[offset:end].split(b" ")
            if len(header) != 3 or header[1] != b"blob":
                raise WhatIfError(f"git could not read {object_name} in {checkout.name}")
            size = int(header[2])
            contents[object_name] = output[end + 1:end + 1 + size]
            offset = end + 1 + size + 1
    root = destination / checkout.path
    for mode, object_name, relative in files:
        target = root / relative
        target.parent.mkdir(parents=True, exist_ok=True)
        if mode == "120000":
            target.symlink_to(os.fsdecode(contents[object_name]))
        else:
            atomic_file.write_bytes(target, contents.get(object_name, b""))


def _changed_inputs(baseline: Path, proposed: Path) -> list[str]:

    def inputs(mirror: Path) -> dict[str, bytes]:
        found: dict[str, bytes] = {}
        for current, _directories, files in os.walk(mirror):
            for name in files:
                path = Path(current) / name
                if name in COPIED_NAMES and not path.is_symlink():
                    found[path.relative_to(mirror).as_posix()] = path.read_bytes()
        return found

    before, after = inputs(baseline), inputs(proposed)
    return sorted(path for path in before.keys() | after.keys() if before.get(path) != after.get(path))




def _unquote(raw: bytes) -> str:
    """A path as Git writes it in a patch header, C-quoted or not."""

    if len(raw) >= 2 and raw.startswith(b'"') and raw.endswith(b'"'):
        escapes = {ord("a"): 7, ord("b"): 8, ord("t"): 9, ord("n"): 10, ord("v"): 11, ord("f"): 12,
                   ord("r"): 13}
        body, decoded, index = raw[1:-1], bytearray(), 0
        while index < len(body):
            if body[index] == ord("\\") and index + 1 < len(body):
                following = body[index + 1]
                if ord("0") <= following <= ord("7"):
                    decoded.append(int(body[index + 1:index + 4], 8) & 0xFF)
                    index += 4
                    continue
                decoded.append(escapes.get(following, following))
                index += 2
                continue
            decoded.append(body[index])
            index += 1
        raw = bytes(decoded)
    return os.fsdecode(raw)


def _git_apply(staging: Path, patch: bytes, *options: str) -> bytes:
    # The staging directory is no repository, and no repository around it is
    # looked for, so Git applies the patch as a plain patch program would.
    environment = {
        "PATH": "/usr/bin:/bin", "LANG": "C.UTF-8", "LC_ALL": "C.UTF-8", "HOME": str(staging),
        "GIT_CEILING_DIRECTORIES": str(staging.parent), "GIT_CONFIG_NOSYSTEM": "1",
        "GIT_CONFIG_GLOBAL": os.devnull,
    }
    try:
        completed = subprocess.run([GIT, "apply", *options, "-"], cwd=staging, env=environment, input=patch,
                                   capture_output=True, check=False, timeout=600)
    except (OSError, subprocess.SubprocessError) as error:
        raise WhatIfError(f"git apply failed: {error}") from error
    if completed.returncode != 0:
        detail = completed.stderr.decode("utf-8", "replace").strip()
        raise WhatIfError(f"the patch does not apply to the tree:\n{detail}")
    return completed.stdout


def _patch_paths(staging: Path, patch: bytes, options: Sequence[str], strip: int,
                 directory: str | None) -> tuple[list[PurePosixPath], list[PurePosixPath]]:
    """What the patch writes, as `git apply --numstat` lists it, and every
    path it may read, which that list leaves out for a rename or a copy."""

    written: list[PurePosixPath] = []
    for record in _git_apply(staging, patch, "--numstat", "-z", *options).split(b"\0"):
        if record:
            written.append(PurePosixPath(_unquote(record.split(b"\t", 2)[2])))
    read = list(written)
    prefix = PurePosixPath(directory) if directory else PurePosixPath(".")
    for line in patch.splitlines():
        if line.startswith((b"rename from ", b"copy from ")):
            read.append(prefix / _unquote(line.split(b" ", 2)[2]))
        elif line.startswith(b"--- "):
            name = _unquote(line[4:].split(b"\t", 1)[0].rstrip(b"\r"))
            parts = PurePosixPath(name).parts
            if name != "/dev/null" and len(parts) > strip:
                read.append(prefix / PurePosixPath(*parts[strip:]))
    return written, read


def apply_patch(patch: bytes, checkouts: Sequence[Checkout], proposed: Path, scratch: Path, *,
                strip: int = 1, directory: str | None = None) -> list[str]:

    staging = scratch / "patch"
    staging.mkdir()
    options = [f"-p{strip}", *([f"--directory={directory}"] if directory else [])]
    written, read = _patch_paths(staging, patch, options, strip, directory)
    for relative in written:
        if relative.is_absolute() or ".." in relative.parts or source_path(checkouts, relative) is None:
            raise WhatIfError(f"the patch writes {relative}, which lies in no checkout this measures: an app "
                              "repository's files are named below app-repositories/<name>/ for a "
                              "repository the host names")
    for relative in dict.fromkeys(read):
        source = source_path(checkouts, relative)
        if source is None or not os.path.lexists(source):
            continue
        target = staging / relative
        target.parent.mkdir(parents=True, exist_ok=True)
        if source.is_symlink():
            target.symlink_to(os.readlink(source))
        elif source.is_file():
            shutil.copyfile(source, target)
    _git_apply(staging, patch, *options)
    for relative in dict.fromkeys(written):
        staged, target = staging / relative, proposed / relative
        if target.is_symlink() or target.is_file():
            target.unlink()
        elif target.exists():
            raise WhatIfError(f"the patch writes {relative}, which is a directory in the tree")
        if staged.is_symlink():
            target.parent.mkdir(parents=True, exist_ok=True)
            target.symlink_to(os.readlink(staged))
        elif staged.is_file():
            target.parent.mkdir(parents=True, exist_ok=True)
            atomic_file.write_bytes(target, staged.read_bytes() if relative.name in COPIED_NAMES else b"")
    return [relative.as_posix() for relative in dict.fromkeys(written)]




@dataclass(frozen=True)
class Resolution:

    #: Whether the tree holds the lockfile's manifest at all.
    present: bool
    before: bytes | None = None
    after: bytes | None = None
    failure: str | None = None
    #: Crates.io index records local caches lacked for this resolution.
    missing_records: tuple[MissingRecord, ...] = ()


def _explain(detail: str, index: CachedIndex, registry: Path) -> tuple[str, tuple[MissingRecord, ...]]:

    # Cargo suggests trying again online, which this never does, and names
    # the throwaway registry where a person knows crates.io's cached index.
    detail = "\n".join(line for line in detail.splitlines()
                       if not any(reminder in line for reminder in OFFLINE_REMINDERS))
    detail = detail.replace(f"`{registry}` index", "the cached crates.io index").strip()
    notes: list[str] = []
    missing: list[MissingRecord] = []
    for name in dict.fromkeys(NO_MATCHING_PACKAGE.findall(detail)):
        if not index.releases(name):
            why = index.unreadable.get(name.lower())
            reason = (f"no local cache holds a readable index record of it ({why})" if why
                      else "no local cache holds an index record of it")
            missing.append(MissingRecord(name, None, reason))
            notes.append(f"No local cache holds a readable index record of {name} ({why}), and this never fetches one."
                         if why else f"No local cache holds an index record of {name}, and this never fetches one.")
    for name, requirement in dict.fromkeys(NO_MATCHING_VERSION.findall(detail)):
        releases = index.releases(name)
        if releases:
            missing.append(MissingRecord(
                name, requirement,
                f"the cached index record lists no release matching {requirement}; the cache may predate it"))
            notes.append(f"The cached index record of {name} lists no release matching {requirement}; "
                         "the cache may predate it, and this never fetches a newer one.")
    if GIT_OFFLINE in detail:
        notes.append("The change takes a package from a Git repository, which an offline resolution cannot "
                     "read and this never fetches.")
    return "\n".join([detail, *notes]).strip(), tuple(missing)


def resolve(root: Path, mirror: Path, scratch: Path, lockfile: Lockfile, registry: Path,
            index: CachedIndex) -> Resolution:

    manifest = mirror / lockfile.manifest
    if not manifest.is_file():
        return Resolution(False)
    try:
        before = cargo_lockfile._read_lockfile(manifest.parent / "Cargo.lock")
        if before is not None:
            entries = cargo_lockfile.read_entries(Path(lockfile.label), before)
            foreign = sorted({entry.source for entry in entries
                              if entry.source not in (None, CRATES_IO_SOURCE)})
            if foreign:
                return Resolution(True, before, failure=(
                    f"It takes packages from {', '.join(foreign)}, which an offline resolution from crates.io's "
                    "cached index cannot reach."))
            missing_records = index.missing_records(entries)
            if missing_records:
                return Resolution(
                    True, before,
                    failure="Local caches lack index entries it holds:\n"
                    + "\n".join(f"- {record.format_line()}" for record in missing_records),
                    missing_records=missing_records,
                )
        work = Path(tempfile.mkdtemp(prefix="lockfile-", dir=scratch))
        run = cargo_lockfile.cargo_update(
            root, mirror, work, manifest, label=lockfile.label, root_workspace=lockfile.root_workspace,
            crates_io=(f'source.crates-io.replace-with="{REGISTRY_NAME}"',
                       f"source.{REGISTRY_NAME}.local-registry={json.dumps(str(registry))}"),
            offline=True, shown_as="")
    except LockfileError as error:
        return Resolution(True, None, failure=str(error))
    except dependency_updates.UpdateAuditError as error:
        raise WhatIfError(str(error)) from error
    if run.returncode != 0:
        explanation, missing_records = _explain(run.detail or f"Cargo exited with {run.returncode}.",
                                                index, registry)
        return Resolution(True, before, failure=explanation, missing_records=missing_records)
    return Resolution(True, before, run.lockfile)




@dataclass(frozen=True)
class Identity:
    name: str
    version: str
    source: str | None

    @property
    def source_label(self) -> str:
        return source_label(self.source)


@dataclass(frozen=True)
class Move:
    name: str
    source: str | None
    before: str
    after: str


@dataclass(frozen=True)
class Difference:
    removed: tuple[Identity, ...] = ()
    added: tuple[Identity, ...] = ()
    moved: tuple[Move, ...] = ()

    def __bool__(self) -> bool:
        return bool(self.removed or self.added or self.moved)


def source_label(source: str | None) -> str:
    if source is None:
        return "path"
    return "crates.io" if source == CRATES_IO_SOURCE else source


def _version_key(version: str) -> tuple:
    try:
        return (0, dependency_updates.SemanticVersion.parse(version), version)
    except (dependency_updates.UpdateAuditError, ValueError):
        return (1, version, version)


def _line(version: str) -> tuple[int, ...] | None:
    try:
        return dependency_updates._compatibility_line(version)
    except (dependency_updates.UpdateAuditError, ValueError):
        return None


def _identity_key(identity: Identity) -> tuple:
    return (identity.name.casefold(), _version_key(identity.version), identity.source or "")


def identities(entries: Iterable[Entry]) -> set[Identity]:
    return {Identity(entry.name, entry.version, entry.source) for entry in entries}


def difference(before: set[Identity], after: set[Identity]) -> Difference:
    """Computes removed, added, and moved versions; pairs removed and added releases of the same
    crate and source as one move (same compatibility line first, otherwise newest with newest).
    """

    removed, added = before - after, after - before
    gone: dict[tuple[str, str | None], list[str]] = {}
    come: dict[tuple[str, str | None], list[str]] = {}
    for identity in removed:
        gone.setdefault((identity.name, identity.source), []).append(identity.version)
    for identity in added:
        come.setdefault((identity.name, identity.source), []).append(identity.version)
    moves: list[Move] = []
    for key in sorted(gone.keys() & come.keys(), key=lambda key: (key[0].casefold(), key[1] or "")):
        left = sorted(gone[key], key=_version_key, reverse=True)
        entered = sorted(come[key], key=_version_key, reverse=True)
        for version in list(left):
            line = _line(version)
            twin = next((other for other in entered if line is not None and _line(other) == line), None)
            if twin is not None:
                moves.append(Move(key[0], key[1], version, twin))
                left.remove(version)
                entered.remove(twin)
        moves.extend(Move(key[0], key[1], version, twin) for version, twin in zip(left, entered))
    moved_before = {Identity(move.name, move.before, move.source) for move in moves}
    moved_after = {Identity(move.name, move.after, move.source) for move in moves}
    return Difference(
        tuple(sorted(removed - moved_before, key=_identity_key)),
        tuple(sorted(added - moved_after, key=_identity_key)),
        tuple(sorted(moves, key=lambda move: (move.name.casefold(), _version_key(move.before), move.source or ""))),
    )


@dataclass(frozen=True)
class Comparison:

    lockfile: Lockfile
    #: `changed`, `unchanged` or `not-compared`.
    status: str
    difference: Difference = Difference()
    before: frozenset[Identity] = frozenset()
    after: frozenset[Identity] = frozenset()
    note: str | None = None
    #: Missing cached crates.io index records that prevented comparison.
    missing_records: tuple[MissingRecord, ...] = ()


def _describe(change: Difference) -> str:
    parts = [f"remove {identity.name} {identity.version}" for identity in change.removed]
    parts += [f"add {identity.name} {identity.version}" for identity in change.added]
    parts += [f"move {move.name} from {move.before} to {move.after}" for move in change.moved]
    return ", ".join(parts)


def compare(lockfile: Lockfile, baseline: Resolution, proposed: Resolution) -> Comparison:
    label = lockfile.label

    def entries(data: bytes | None) -> set[Identity]:
        return identities(cargo_lockfile.read_entries(Path(label), data)) if data is not None else set()

    if baseline.present:
        if baseline.failure is not None:
            return Comparison(
                lockfile, "not-compared",
                note=f"The unmodified tree cannot be re-resolved, so nothing about it is reported.\n{baseline.failure}",
                missing_records=baseline.missing_records,
            )
        if baseline.before is None:
            return Comparison(lockfile, "not-compared", note="The unmodified tree holds no such lockfile.")
        if baseline.after != baseline.before:
            drift = difference(entries(baseline.before), entries(baseline.after))
            what = (f"resolving it would {_describe(drift)}" if drift
                    else "Cargo would rewrite it with the same packages")
            return Comparison(lockfile, "not-compared", note=(
                f"The unmodified tree does not re-resolve to the lockfile it holds: {what}. Write it with "
                "`make lockfiles`, or measure against a tree whose lockfiles match their manifests."))
    if proposed.present and proposed.failure is not None:
        return Comparison(
            lockfile, "not-compared",
            note=f"With the change it cannot be resolved.\n{proposed.failure}",
            missing_records=proposed.missing_records,
        )
    before = entries(baseline.before) if baseline.present else set()
    after = entries(proposed.after) if proposed.present else set()
    change = difference(before, after)
    note = None
    if not baseline.present:
        note = "The change adds this dependency scope."
    elif not proposed.present:
        note = "The change removes this dependency scope."
    elif not change and proposed.after != baseline.before:
        note = "The same packages; only what depends on what changes."
    return Comparison(lockfile, "changed" if change or note else "unchanged", change,
                      frozenset(before), frozenset(after), note)




@dataclass(frozen=True)
class Report:
    root: Path
    change: str
    touched: tuple[str, ...]
    comparisons: tuple[Comparison, ...]
    #: Repositories whose lockfiles are not SeedDesk's to resolve, and why.
    left_out: tuple[str, ...]
    #: How many index records the cache offered.
    records: int

    @property
    def complete(self) -> bool:
        return all(comparison.status != "not-compared" for comparison in self.comparisons)


def lockfiles_of(root: Path, checkouts: Sequence[Checkout], repositories: tuple[app_location.HostRepository, ...]) -> tuple[Lockfile, ...]:
    """Every lockfile `make lockfiles` writes, named in the composed tree,
    found without writing `root`."""

    try:
        scopes = dependency_updates.scope_paths(root, repositories)
    except dependency_updates.UpdateAuditError as error:
        raise WhatIfError(str(error)) from error
    found = []
    for scope in scopes:
        manifest = composed_path(checkouts, scope.manifest)
        found.append(Lockfile((manifest.parent / "Cargo.lock").as_posix(), manifest,
                              manifest == PurePosixPath("Cargo.toml")))
    return tuple(found)


def measure(root: Path, *, patch: bytes | None = None, patch_name: str = "the patch", strip: int = 1,
            repository: str | None = None, cargo_homes: Sequence[Path] | None = None,
            record_caches: Sequence[Path] | None = None,
            resolvers: int = cargo_lockfile.MAX_RESOLVERS) -> Report:
    """Measure the change against `root`: `patch` against the tree as it
    stands, or the working trees against their `HEAD` when it is `None`."""

    root = Path(os.path.abspath(root))
    try:
        repositories = app_location.host_repositories()
        left_out = tuple(
            f"{repository.name} keeps its own dependencies (dependency_policy = false), so its lockfiles are not "
            "SeedDesk's to resolve" for repository in repositories
            if not app_location.repository_settings(repository.checkout).dependency_policy)
    except (app_location.HostInputError, OSError) as error:
        raise WhatIfError(f"cannot reach the asset repositories the host named: {error}") from error
    if repository is not None and repository not in {named.name for named in repositories}:
        raise WhatIfError(f"the host names no asset repository {repository}")
    checkouts = checkouts_of(root, repositories)
    effective_cargo_homes = cargo_homes if cargo_homes is not None else [account_cargo_home()]
    effective_record_caches = record_caches if record_caches is not None else [account_record_cache()]
    index = CachedIndex.of_local_caches([root / KEPT_CACHE], effective_record_caches, effective_cargo_homes)
    with tempfile.TemporaryDirectory(prefix="seeddesk-dependency-what-if-") as temporary:
        scratch = Path(temporary)
        baseline, proposed = scratch / "baseline", scratch / "proposed"
        if patch is None:
            change = "the uncommitted edits of the working trees, against their HEAD"
            for checkout in checkouts:
                mirror_commit(checkout, baseline)
            mirror_working_trees(checkouts, proposed)
        else:
            change = f"{patch_name}, against the tree as it stands"
            mirror_working_trees(checkouts, baseline)
            shutil.copytree(baseline, proposed, symlinks=True)
            directory = (PurePosixPath(app_location.REPOSITORIES_DIRECTORY) / repository).as_posix() \
                if repository else None
            apply_patch(patch, checkouts, proposed, scratch, strip=strip, directory=directory)
        def inventory(mirror):
            side_repositories = tuple(app_location.HostRepository(named.name, mirror / named.path, named.base)
                                      for named in repositories)
            side_checkouts = checkouts_of(mirror, side_repositories)
            return {lockfile.label: lockfile for lockfile in lockfiles_of(mirror, side_checkouts, side_repositories)}
        try:
            for named in repositories:
                before_policy = app_location.repository_settings(baseline / named.path).dependency_policy
                after_policy = app_location.repository_settings(proposed / named.path).dependency_policy
                if before_policy != after_policy:
                    raise WhatIfError(f"{named.name}: dependency_policy changes are not supported by this "
                                      "measurement; ceasing to audit a scope does not remove its dependencies")
            before_scopes, after_scopes = inventory(baseline), inventory(proposed)
        except (app_location.HostInputError, OSError) as error:
            raise WhatIfError(f"cannot discover the mirrored dependency scopes: {error}") from error
        lockfiles = tuple((before_scopes | after_scopes)[label] for label in sorted(before_scopes.keys() | after_scopes.keys()))
        touched = tuple(_changed_inputs(baseline, proposed))
        if not touched and before_scopes.keys() == after_scopes.keys():
            return Report(root, change, (), (), left_out, len(index.records))
        registry = scratch / "registry"
        index.write_registry(registry)
        work = scratch / "work"
        work.mkdir()
        tasks = [(lockfile, mirror, scopes) for lockfile in lockfiles
                 for mirror, scopes in ((baseline, before_scopes), (proposed, after_scopes))]
        with ThreadPoolExecutor(max_workers=max(1, min(resolvers, len(tasks))),
                                thread_name_prefix="seeddesk-what-if") as pool:
            resolutions = list(pool.map(
                lambda task: resolve(root, task[1], work, task[0], registry, index)
                if task[0].label in task[2] else Resolution(False), tasks))
    comparisons = tuple(compare(lockfile, resolutions[2 * position], resolutions[2 * position + 1])
                        for position, lockfile in enumerate(lockfiles))
    return Report(root, change, touched, comparisons, left_out, len(index.records))




@dataclass(frozen=True)
class Spread:

    identity: Identity
    lockfiles: tuple[str, ...]
    #: How many compared lockfiles hold it on the other side: afterwards for
    #: one that left, beforehand for one that entered.
    elsewhere: int


@dataclass(frozen=True)
class MoveSpread:
    move: Move
    lockfiles: tuple[str, ...]


@dataclass(frozen=True)
class Summary:
    removed: tuple[Spread, ...]
    added: tuple[Spread, ...]
    moved: tuple[MoveSpread, ...]
    compared: int
    not_compared: int
    #: Distinct third-party identities the compared lockfiles hold.
    third_party_before: int
    third_party_after: int


def summarize(report: Report) -> Summary:
    compared = [comparison for comparison in report.comparisons if comparison.status != "not-compared"]
    removed: dict[Identity, list[str]] = {}
    added: dict[Identity, list[str]] = {}
    moved: dict[Move, list[str]] = {}
    for comparison in compared:
        label = comparison.lockfile.label
        for identity in comparison.difference.removed:
            removed.setdefault(identity, []).append(label)
        for identity in comparison.difference.added:
            added.setdefault(identity, []).append(label)
        for move in comparison.difference.moved:
            moved.setdefault(move, []).append(label)

    def held(identity: Identity, side: str) -> int:
        return sum(identity in getattr(comparison, side) for comparison in compared)

    def spreads(found: dict[Identity, list[str]], side: str) -> tuple[Spread, ...]:
        return tuple(Spread(identity, tuple(labels), held(identity, side))
                     for identity, labels in sorted(found.items(), key=lambda item: _identity_key(item[0])))

    before = {identity for comparison in compared for identity in comparison.before if identity.source}
    after = {identity for comparison in compared for identity in comparison.after if identity.source}
    return Summary(
        spreads(removed, "after"), spreads(added, "before"),
        tuple(MoveSpread(move, tuple(labels)) for move, labels in sorted(
            moved.items(), key=lambda item: (item[0].name.casefold(), _version_key(item[0].before)))),
        len(compared), len(report.comparisons) - len(compared), len(before), len(after))




def _plural(count: int, word: str) -> str:
    return f"{count} {word}{'' if count == 1 else 's'}"


def _identity_text(identity: Identity) -> str:
    return f"{identity.name} {identity.version} ({identity.source_label})"


def _missing_record_key(item: tuple[MissingRecord, list[str]]) -> tuple:
    record = item[0]
    version_key = (1, *_version_key(record.version)) if record.version is not None else (0,)
    return (record.name.casefold(), version_key, record.detail)


def text_report(report: Report) -> str:
    lines = [f"Change: {report.change}.", f"Tree: {report.root}"]
    for reason in report.left_out:
        lines.append(f"Left out: {reason}.")
    if not report.touched:
        lines.append("The change touches no Cargo manifest or lockfile, so no lockfile can change.")
        return "\n".join(lines) + "\n"
    lines.append(f"It touches {', '.join(report.touched)}.")
    lines.append(f"Resolved {_plural(len(report.comparisons), 'lockfile')} offline from the "
                 f"{report.records} index records in local caches.")
    unchanged = [comparison.lockfile.label for comparison in report.comparisons if comparison.status == "unchanged"]
    for comparison in report.comparisons:
        if comparison.status != "changed":
            continue
        lines += ["", comparison.lockfile.label]
        if comparison.note:
            lines.append(f"  {comparison.note}")
        lines += [f"  - {_identity_text(identity)}" for identity in comparison.difference.removed]
        lines += [f"  + {_identity_text(identity)}" for identity in comparison.difference.added]
        lines += [f"  ~ {move.name} {move.before} -> {move.after} ({source_label(move.source)})"
                  for move in comparison.difference.moved]
    if unchanged:
        lines += ["", f"Unchanged: {', '.join(unchanged)}."]
    not_compared = [comparison for comparison in report.comparisons if comparison.status == "not-compared"]
    if not_compared:
        lines += ["", "Not compared:"]
        cache_missing = [comparison for comparison in not_compared if comparison.missing_records]
        other_not_compared = [comparison for comparison in not_compared if not comparison.missing_records]
        if cache_missing:
            grouped: dict[MissingRecord, list[str]] = {}
            for comparison in cache_missing:
                for record in comparison.missing_records:
                    grouped.setdefault(record, []).append(comparison.lockfile.label)
            lines.append(
                f"  {_plural(len(cache_missing), 'lockfile')} could not be resolved offline because local caches "
                "lack crates.io index records:"
            )
            for record, scopes in sorted(grouped.items(), key=_missing_record_key):
                unique_scopes = tuple(dict.fromkeys(scopes))
                lines.append(
                    f"    - {record.format_line()} "
                    f"({_plural(len(unique_scopes), 'scope')}: {', '.join(unique_scopes)})"
                )
            lines.append(
                "  Cache diagnostic: offline resolution reads target/seeddesk-kept-crates, "
                "~/.cache/seeddesk/dependency-records/v1 and ~/.cargo/registry/index and never fetches from the "
                "network. For already-locked crates, warm ~/.cache/seeddesk/dependency-records/v1 with "
                "`make lockfiles CHECK=1` (or `./scripts/cargo.sh lock --all --check`), then re-run this check."
            )
        for comparison in other_not_compared:
            lines.append(f"  {comparison.lockfile.label}:")
            lines += [f"    {line}" for line in (comparison.note or "").splitlines()]
    summary = summarize(report)
    lines += ["", f"Across the {_plural(summary.compared, 'compared lockfile')} (name, version, source):"]
    if not (summary.removed or summary.added or summary.moved):
        lines.append("  No package appears, disappears or changes version.")
    for spread in summary.removed:
        remaining = (f"{spread.elsewhere} still hold it" if spread.elsewhere
                     else "no lockfile holds it any more")
        lines.append(f"  - {_identity_text(spread.identity)}: leaves {_plural(len(spread.lockfiles), 'lockfile')}; "
                     f"{remaining}")
    for spread in summary.added:
        earlier = (f"{spread.elsewhere} held it already" if spread.elsewhere
                   else "no lockfile held it before")
        lines.append(f"  + {_identity_text(spread.identity)}: enters {_plural(len(spread.lockfiles), 'lockfile')}; "
                     f"{earlier}")
    for spread in summary.moved:
        move = spread.move
        lines.append(f"  ~ {move.name} {move.before} -> {move.after} ({source_label(move.source)}): in "
                     f"{_plural(len(spread.lockfiles), 'lockfile')}")
    lines.append(f"  Distinct third-party packages: {summary.third_party_before} before, "
                 f"{summary.third_party_after} after.")
    if summary.not_compared:
        lines.append(f"  This leaves out the {_plural(summary.not_compared, 'lockfile')} not compared.")
    return "\n".join(lines) + "\n"


def _identity_json(identity: Identity) -> dict[str, str]:
    return {"name": identity.name, "version": identity.version, "source": identity.source_label}


def _move_json(move: Move) -> dict[str, str]:
    return {"name": move.name, "source": source_label(move.source), "from": move.before, "to": move.after}


def json_report(report: Report) -> dict:
    summary = summarize(report)
    return {
        "schema": REPORT_SCHEMA,
        "root": str(report.root),
        "change": report.change,
        "complete": report.complete,
        "touched": list(report.touched),
        "left_out": list(report.left_out),
        "index_records": report.records,
        "lockfiles": [
            {
                "lockfile": comparison.lockfile.label,
                "status": comparison.status,
                "note": comparison.note,
                "removed": [_identity_json(identity) for identity in comparison.difference.removed],
                "added": [_identity_json(identity) for identity in comparison.difference.added],
                "changed": [_move_json(move) for move in comparison.difference.moved],
            }
            for comparison in report.comparisons
        ],
        "summary": {
            "compared": summary.compared,
            "not_compared": summary.not_compared,
            "removed": [{**_identity_json(spread.identity), "lockfiles": list(spread.lockfiles),
                         "still_held_by": spread.elsewhere} for spread in summary.removed],
            "added": [{**_identity_json(spread.identity), "lockfiles": list(spread.lockfiles),
                       "already_held_by": spread.elsewhere} for spread in summary.added],
            "changed": [{**_move_json(spread.move), "lockfiles": list(spread.lockfiles)}
                        for spread in summary.moved],
            "third_party_before": summary.third_party_before,
            "third_party_after": summary.third_party_after,
        },
    }


def _read_patch(name: str) -> bytes:
    try:
        if name == "-":
            data = sys.stdin.buffer.read(MAX_PATCH_BYTES + 1)
        else:
            with open(name, "rb") as stream:
                data = stream.read(MAX_PATCH_BYTES + 1)
    except OSError as error:
        raise WhatIfError(f"cannot read the patch {name}: {error}") from error
    if len(data) > MAX_PATCH_BYTES:
        raise WhatIfError(f"the patch {name} is larger than {MAX_PATCH_BYTES} bytes")
    return data


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__.split("\n\n", 1)[0])
    parser.add_argument("--root", type=Path, default=_SCRIPTS_DIRECTORY.parent,
                        help="SeedDesk's checkout (default: the one this script lies in); only read")
    change = parser.add_mutually_exclusive_group(required=True)
    change.add_argument("--patch", metavar="FILE",
                        help="the change as a patch against the tree, as `git diff` writes one; - reads it from "
                             "standard input")
    change.add_argument("--worktree", action="store_true",
                        help="the change is the uncommitted edits of SeedDesk's and every named asset repository's "
                             "working tree, measured against their HEAD")
    parser.add_argument("--repository", metavar="NAME",
                        help="the patch's paths are relative to this asset repository rather than to SeedDesk")
    parser.add_argument("-p", dest="strip", type=int, default=1, metavar="N",
                        help="leading path components to strip from the patch's paths, as git apply -p (default 1)")
    parser.add_argument("--cargo-home", type=Path, action="append",
                        help="read index records from this Cargo home instead of the invoking account's")
    parser.add_argument("--record-cache", type=Path, action="append",
                        help="read crates.io sparse-index records from this dependency-record cache instead of "
                             "the invoking account's")
    parser.add_argument("--json", action="store_true", help="print the report as JSON")
    arguments = parser.parse_args(argv)
    if arguments.repository is not None and arguments.patch is None:
        parser.error("--repository places a patch's paths, so it needs --patch")
    if arguments.strip < 0:
        parser.error("-p takes a count of path components")
    try:
        patch = _read_patch(arguments.patch) if arguments.patch is not None else None
        report = measure(arguments.root, patch=patch,
                         patch_name="standard input" if arguments.patch == "-" else f"the patch {arguments.patch}",
                         strip=arguments.strip, repository=arguments.repository, cargo_homes=arguments.cargo_home,
                         record_caches=arguments.record_cache)
    except WhatIfError as error:
        print(f"Cannot measure the change: {error}", file=sys.stderr)
        return 1
    if arguments.json:
        print(json.dumps(json_report(report), indent=2))
    else:
        print(text_report(report), end="")
    return 0 if report.complete else 1


if __name__ == "__main__":
    raise SystemExit(main())
