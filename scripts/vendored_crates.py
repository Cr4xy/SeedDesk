#!/usr/bin/env python3
"""
Carry SeedDesk's `third-party/` `[patch.crates-io]` changes onto newer crates.io releases via 3-way
merge (`git merge-file`) against `upstream-base.json`, keeping `tjm.json` updates, SeedDesk-first
conflict markers, and missing-target conflicts unresolved.
Archives are verified against `upstream-base.json` or crates.io SHA-256 before decompression,
unpacked in memory, and refuse links, devices, escaping paths, and oversized crates.
"""

from __future__ import annotations

from collections import Counter
from dataclasses import dataclass, field
import gzip
import hashlib
import argparse
import difflib
import io
import json
import os
from pathlib import Path, PurePosixPath
import pwd
import re
import shutil
import stat
import subprocess
import sys
import tarfile
import tempfile
import tomllib


_SCRIPTS_DIRECTORY = Path(__file__).resolve().parent
if str(_SCRIPTS_DIRECTORY) not in sys.path:
    sys.path.insert(0, str(_SCRIPTS_DIRECTORY))
import atomic_file  # noqa: E402


BASE_RECORD = "upstream-base.json"
MAPPING_FILE = "tjm.json"
#: The files this repository keeps beside a vendored source, never upstream's.
SEEDDESK_FILES = frozenset({BASE_RECORD, MAPPING_FILE})
CRATE_URL = "https://static.crates.io/crates/{name}/{name}-{version}.crate"
BASE_SCHEMA = 1
BASE_FIELDS = ("schema", "name", "version", "url", "sha256")
VERSION = re.compile(r"[0-9][0-9A-Za-z.+-]*\Z")
SHA256 = re.compile(r"[0-9a-f]{64}\Z")
MAX_RECORD_BYTES = 4096
MAX_CRATE_BYTES = 64 * 1024 * 1024
MAX_UNPACKED_BYTES = 256 * 1024 * 1024
MAX_MEMBERS = 20_000
UNVENDORED_FILES = frozenset({"Cargo.toml.orig", "Cargo.lock", "CHANGELOG.md", "CONTRIBUTING.md",
                              "rustfmt.toml", "clippy.toml"})
UNVENDORED_DIRECTORIES = frozenset({"examples", "benches"})
TARGET_TABLES = ("lib", "bin", "example", "test", "bench")
#: What a new file is mapped to when nothing like it exists in the crate: the
#: job that checks the third-party notices every vendored file is read into.
INVENTORY_ENTRY = {"jobs": ["py-apps-catalog"]}


class VendoringError(RuntimeError):
    """A vendored crate or one of its archives could not be read exactly."""


@dataclass(frozen=True)
class UpstreamFile:
    data: bytes
    executable: bool = False


Tree = dict[str, UpstreamFile]


@dataclass(frozen=True)
class VendoredCrate:

    name: str
    #: The directory, relative to the checkout.
    path: str
    version: str
    url: str
    sha256: str

    @property
    def record(self) -> str:
        return f"{self.path}/{BASE_RECORD}"


@dataclass(frozen=True)
class Conflict:
    path: str
    reason: str


@dataclass
class CarryOver:

    crate: VendoredCrate
    version: str
    sha256: str
    #: Every file of the carried-over tree, by its path inside the crate.
    files: Tree = field(default_factory=dict)
    conflicts: list[Conflict] = field(default_factory=list)
    #: The files SeedDesk changes, adds or removes relative to its base.
    changed: tuple[str, ...] = ()

    @property
    def clean(self) -> bool:
        return not self.conflicts




def vendored_crates(root: Path) -> tuple[VendoredCrate, ...]:
    """Every crate the root manifest patches with a directory below
    `third-party/`, read from its record. A patched directory without a
    readable, valid record is an error, never a crate silently left behind."""

    try:
        document = tomllib.loads((root / "Cargo.toml").read_text(encoding="utf-8"))
    except (OSError, UnicodeDecodeError, tomllib.TOMLDecodeError) as error:
        raise VendoringError(f"cannot read the root Cargo manifest: {error}") from error
    patches = document.get("patch", {}).get("crates-io", {})
    found = []
    for name, value in sorted(patches.items()):
        if not isinstance(value, dict) or not isinstance(value.get("path"), str):
            continue
        path = PurePosixPath(value["path"])
        if path.is_absolute() or ".." in path.parts or path.parts[:1] != ("third-party",):
            continue
        record = root / path / BASE_RECORD
        try:
            raw = record.read_bytes()
        except OSError as error:
            raise VendoringError(f"vendored {name} has no readable {BASE_RECORD}: {error}") from error
        if len(raw) > MAX_RECORD_BYTES:
            raise VendoringError(f"{path}/{BASE_RECORD} is larger than a base record can be")
        try:
            text = raw.decode("utf-8")
        except UnicodeDecodeError as error:
            raise VendoringError(f"{path}/{BASE_RECORD} is not UTF-8") from error
        version, url, sha256 = read_base(text, name)
        found.append(VendoredCrate(name, path.as_posix(), version, url, sha256))
    return tuple(found)


def read_base(text: str, name: str) -> tuple[str, str, str]:

    where = f"{BASE_RECORD} for {name}"

    def unique(pairs):
        keys = [key for key, _ in pairs]
        if len(set(keys)) != len(keys):
            raise VendoringError(f"{where} names a field more than once")
        return dict(pairs)

    try:
        document = json.loads(text, object_pairs_hook=unique)
    except ValueError as error:
        raise VendoringError(f"{where} is not valid JSON: {error}") from error
    if not isinstance(document, dict) or sorted(document) != sorted(BASE_FIELDS):
        raise VendoringError(f"{where} must be one JSON object with exactly the fields "
                             f"{', '.join(BASE_FIELDS)}")
    schema = document["schema"]
    if type(schema) is not int or schema != BASE_SCHEMA:
        raise VendoringError(f"{where} has schema {schema!r}; this tool reads schema {BASE_SCHEMA}")
    if not all(isinstance(document[key], str) for key in BASE_FIELDS[1:]):
        raise VendoringError(f"{where} must give name, version, url and sha256 as strings")
    if document["name"] != name:
        raise VendoringError(f"{where} names the crate {document['name']!r}")
    version, url, sha256 = document["version"], document["url"], document["sha256"]
    if not VERSION.match(version):
        raise VendoringError(f"{where} names {version!r}, which is not a crate version")
    if url != CRATE_URL.format(name=name, version=version):
        raise VendoringError(f"{where} names {url}, which is not crates.io's archive of {name} {version}")
    if not SHA256.match(sha256):
        raise VendoringError(f"{where} gives a SHA-256 that is not 64 lowercase hexadecimal digits")
    return version, url, sha256


def render_base(name: str, version: str, sha256: str) -> str:

    document = {"schema": BASE_SCHEMA, "name": name, "version": version,
                "url": CRATE_URL.format(name=name, version=version), "sha256": sha256}
    text = json.dumps(document, indent=2) + "\n"
    read_base(text, name)
    return text


def rewrite_base(text: str, name: str, version: str, sha256: str) -> str:

    if read_base(text, name) == (version, CRATE_URL.format(name=name, version=version), sha256):
        return text
    return render_base(name, version, sha256)




def read_crate(raw: bytes, name: str, version: str, sha256: str) -> Tree:
    """
    Read `.crate` files after verifying SHA-256 against `sha256` before decompressing a single byte.
    Every archive member must be a regular file or directory inside `{name}-{version}/`.
    """

    if len(raw) > MAX_CRATE_BYTES:
        raise VendoringError(f"{name} {version} is larger than SeedDesk reads")
    found = hashlib.sha256(raw).hexdigest()
    if found != sha256:
        raise VendoringError(f"the {name} {version} archive hashes to {found}, not the expected {sha256}")
    prefix = f"{name}-{version}"
    files: Tree = {}
    total = 0
    try:
        with tarfile.open(fileobj=io.BytesIO(raw), mode="r:gz") as archive:
            for count, member in enumerate(archive, start=1):
                if count > MAX_MEMBERS:
                    raise VendoringError(f"{name} {version} holds more files than SeedDesk reads")
                path = PurePosixPath(member.name)
                if path.is_absolute() or ".." in path.parts or path.parts[:1] != (prefix,):
                    raise VendoringError(f"{name} {version} holds a path outside {prefix}/: {member.name}")
                if member.isdir():
                    continue
                if not member.isfile():
                    raise VendoringError(f"{name} {version} holds something other than a file: {member.name}")
                inner = PurePosixPath(*path.parts[1:]).as_posix()
                if not inner or inner == ".":
                    continue
                total += member.size
                if total > MAX_UNPACKED_BYTES:
                    raise VendoringError(f"{name} {version} unpacks larger than SeedDesk reads")
                stream = archive.extractfile(member)
                if stream is None:
                    raise VendoringError(f"{name} {version} has an unreadable member: {member.name}")
                files[inner] = UpstreamFile(stream.read(), bool(member.mode & 0o111))
    except (tarfile.TarError, gzip.BadGzipFile, EOFError, OSError) as error:
        raise VendoringError(f"cannot read the {name} {version} archive: {error}") from error
    if "Cargo.toml" not in files:
        raise VendoringError(f"the {name} {version} archive has no Cargo.toml")
    return files


def _cargo_caches() -> list[Path]:

    homes = [os.environ.get("HOME")]
    try:
        homes.append(pwd.getpwuid(os.geteuid()).pw_dir)
    except KeyError:
        pass
    found: list[Path] = []
    for home in dict.fromkeys(home for home in homes if home):
        try:
            found.extend(sorted(entry for entry in (Path(home) / ".cargo/registry/cache").iterdir()
                                if entry.is_dir()))
        except OSError:
            continue
    return found


def cached_crate(name: str, version: str, sha256: str, *, store_root: Path | None = None) -> bytes | None:
    """The archive from a local cache, when one holds these exact bytes:
    Cargo's registry cache, else the account's shared crate archive store
    (`crate_archive_store`, below `store_root` when given). Never the network."""

    for cache in _cargo_caches():
        try:
            raw = (cache / f"{name}-{version}.crate").read_bytes()
        except OSError:
            continue
        if hashlib.sha256(raw).hexdigest() == sha256:
            return raw
    import crate_archive_store
    import shared_build_cache

    try:
        store = crate_archive_store.open_cache(store_root)
    except (shared_build_cache.Unavailable, OSError, RuntimeError):
        return None  # No store is no archive, never an error.
    with tempfile.TemporaryDirectory(prefix="seeddesk-vendored-base-") as scratch:
        destination = Path(scratch) / f"{name}-{version}.crate"
        if not store.restore(sha256, destination):
            return None
        raw = destination.read_bytes()
    return raw if hashlib.sha256(raw).hexdigest() == sha256 else None


def fetch_crate(name: str, version: str, sha256: str, scratch: Path) -> bytes:

    cached = cached_crate(name, version, sha256)
    if cached is not None:
        return cached
    import third_party_archives  # The one place this module fetches.

    scratch.mkdir(parents=True, exist_ok=True)
    destination = scratch / f"{name}-{version}.crate"
    try:
        third_party_archives.download_crate(name, version, sha256, destination)
    except third_party_archives.FetchFailure as failure:
        raise VendoringError(failure.detail) from failure
    return destination.read_bytes()


def read_tree(directory: Path) -> Tree:

    files: Tree = {}
    for parent, directories, names in os.walk(directory):
        directories.sort()
        for name in sorted(names):
            path = Path(parent) / name
            metadata = path.lstat()
            if not stat.S_ISREG(metadata.st_mode):
                raise VendoringError(f"{path} is not a regular file")
            relative = path.relative_to(directory).as_posix()
            files[relative] = UpstreamFile(path.read_bytes(), bool(metadata.st_mode & 0o111))
    return files


def write_tree(directory: Path, files: Tree) -> None:

    present = read_tree(directory) if directory.exists() else {}
    for relative in sorted(set(present) - set(files)):
        (directory / relative).unlink()
    for relative, upstream in sorted(files.items()):
        if present.get(relative) == upstream:
            continue
        path = directory / relative
        path.parent.mkdir(parents=True, exist_ok=True)
        atomic_file.write_bytes(path, upstream.data)
        os.chmod(path, 0o755 if upstream.executable else 0o644)
    for parent, directories, names in sorted(os.walk(directory), key=lambda item: -len(item[0])):
        if parent != os.fspath(directory) and not os.listdir(parent):
            os.rmdir(parent)




def upstream_files(files: Tree) -> Tree:
    return {path: upstream for path, upstream in files.items()
            if PurePosixPath(path).name not in SEEDDESK_FILES}


def unvendored(path: str) -> bool:
    """
    Return whether `path` is upstream packaging/dev material (`UNVENDORED_FILES`,
    `UNVENDORED_DIRECTORIES`, or top-level dotfiles/dirs) that SeedDesk does not vendor.
    None of it is read by builds, tests, or third-party notices, which come from the
    checksum-checked archive itself.
    """

    parts = PurePosixPath(path).parts
    return (parts[0].startswith(".") or parts[0] in UNVENDORED_DIRECTORIES
            or (len(parts) == 1 and parts[0] in UNVENDORED_FILES))


def missing_targets(files: Tree) -> list[str]:
    """Each target the manifest in `files` declares whose source `files`
    does not hold, described for a conflict; none for a manifest that is not
    readable TOML, which its own conflict already names."""

    manifest = files.get("Cargo.toml")
    try:
        document = tomllib.loads(manifest.data.decode("utf-8")) if manifest is not None else {}
    except (UnicodeDecodeError, tomllib.TOMLDecodeError):
        return []
    found = []
    for kind in TARGET_TABLES:
        declared = document.get(kind, [])
        for target in [declared] if isinstance(declared, dict) else declared:
            if not isinstance(target, dict) or not isinstance(target.get("path"), str):
                continue
            path = PurePosixPath(target["path"]).as_posix()
            if path not in files:
                found.append(f"it declares the {kind} {target.get('name', path)!r} at {path}, which "
                             "SeedDesk does not vendor; remove that declaration or vendor its source")
    return found


def merge_file(ours: bytes, base: bytes, theirs: bytes, labels: tuple[str, str, str]) -> tuple[bytes, int]:
    """
    Three-way merge SeedDesk's changes from `base` onto `theirs` via `git merge-file`, returning
    `(merged_bytes, conflict_count)`.
    Conflict markers place SeedDesk first, the recorded release in the middle, and the new release
    last.
    """

    with tempfile.TemporaryDirectory(prefix="seeddesk-carry-over-") as directory:
        paths = []
        for label, data in zip(("ours", "base", "theirs"), (ours, base, theirs), strict=True):
            path = Path(directory) / label
            atomic_file.write_bytes(path, data)
            paths.append(os.fspath(path))
        completed = subprocess.run(
            ["/usr/bin/git", "merge-file", "-p", "--diff3",
             "-L", labels[0], "-L", labels[1], "-L", labels[2], *paths],
            capture_output=True, check=False, env={"PATH": "/usr/bin:/bin", "LC_ALL": "C"},
        )
    if completed.returncode < 0 or completed.returncode > 127:
        raise VendoringError(f"git merge-file failed: {completed.stderr.decode('utf-8', 'replace').strip()}")
    return completed.stdout, completed.returncode


def carry_over(crate: VendoredCrate, base: Tree, tree: Tree, release: Tree, version: str,
               sha256: str) -> CarryOver:

    ours = upstream_files(tree)

    def vendored(files: Tree) -> Tree:
        return {path: upstream for path, upstream in upstream_files(files).items()
                if path in ours or not unvendored(path)}

    original, theirs = vendored(base), vendored(release)
    result = CarryOver(crate, version, sha256)
    files: Tree = dict(theirs)
    changed = []
    labels = (f"SeedDesk's {crate.name} {crate.version}", f"upstream {crate.name} {crate.version}",
              f"upstream {crate.name} {version}")
    for path in sorted(set(original) | set(ours)):
        before, mine, upstream = original.get(path), ours.get(path), theirs.get(path)
        if before == mine:
            continue
        changed.append(path)
        if mine is None:
            # SeedDesk removed it, whatever upstream did with it since.
            files.pop(path, None)
        elif before is None:
            if upstream is not None and upstream.data != mine.data:
                result.conflicts.append(Conflict(path, f"SeedDesk adds this file, and {crate.name} "
                                                       f"{version} now ships a different one"))
            files[path] = mine
        elif upstream is None:
            result.conflicts.append(Conflict(path, f"SeedDesk changes this file, and {crate.name} "
                                                   f"{version} no longer ships it"))
            files[path] = mine
        else:
            merged, count = merge_file(mine.data, before.data, upstream.data, labels)
            if count:
                result.conflicts.append(Conflict(path, f"{count} of SeedDesk's changes here overlap "
                                                       f"what {crate.name} {version} changed"))
            executable = upstream.executable if mine.executable == before.executable else mine.executable
            files[path] = UpstreamFile(merged, executable)
    result.conflicts += [Conflict("Cargo.toml", reason) for reason in missing_targets(files)]
    files[BASE_RECORD] = UpstreamFile(
        rewrite_base(tree[BASE_RECORD].data.decode("utf-8"), crate.name, version, sha256).encode("utf-8"))
    files.update(test_job_mappings(tree, files))
    result.files = files
    result.changed = tuple(changed)
    return result


def entry_for_new_file(path: str, mappings: dict[str, dict]) -> dict:
    """
    Map a new upstream file using the commonest `tjm.json` entry among same-directory then
    crate-wide neighbors of the same kind, else `INVENTORY_ENTRY`.
    Files of one kind in a crate feed the same jobs (Rust sources for root builds, everything else
    only third-party notices), never requiring code inspection.
    """

    posix = PurePosixPath(path)
    kind = posix.suffix or posix.name

    def commonest(candidates):
        counted = Counter(json.dumps(entry, sort_keys=True) for entry in candidates)
        return json.loads(counted.most_common(1)[0][0]) if counted else None

    def same_kind(other: str) -> bool:
        other_path = PurePosixPath(other)
        return (other_path.suffix or other_path.name) == kind

    siblings = [entry for other, entry in mappings.items()
                if PurePosixPath(other).parent == posix.parent and same_kind(other)]
    found = commonest(siblings) or commonest(entry for other, entry in mappings.items() if same_kind(other))
    return found or dict(INVENTORY_ENTRY)


def test_job_mappings(tree: Tree, files: Tree) -> Tree:

    existing: dict[str, dict] = {}
    documents: dict[PurePosixPath, tuple[dict, bytes]] = {}
    for path, upstream in tree.items():
        posix = PurePosixPath(path)
        if posix.name != MAPPING_FILE:
            continue
        try:
            document = json.loads(upstream.data)
        except ValueError as error:
            raise VendoringError(f"{path} is not valid JSON") from error
        documents[posix.parent] = (document, upstream.data)
        for name, entry in document.items():
            existing[(posix.parent / name).as_posix()] = entry
    directories: dict[PurePosixPath, dict[str, dict]] = {}
    for path in sorted(files):
        posix = PurePosixPath(path)
        if posix.name == MAPPING_FILE:
            continue
        entry = existing.get(path) or entry_for_new_file(path, existing)
        directories.setdefault(posix.parent, {})[posix.name] = entry
    def written(directory: PurePosixPath, entries: dict[str, dict]) -> bytes:
        # A directory whose entries did not change keeps its file exactly as
        # it was written, whatever its layout.
        document, raw = documents.get(directory, (None, b""))
        return raw if document == entries else (json.dumps(entries, indent=2, sort_keys=True) + "\n").encode()

    return {
        (directory / MAPPING_FILE).as_posix() if directory != PurePosixPath(".") else MAPPING_FILE:
            UpstreamFile(written(directory, entries))
        for directory, entries in directories.items()
    }


def describe_conflicts(carry: CarryOver, merged: Path | None = None) -> str:

    crate = carry.crate
    lines = [f"SeedDesk's changes to {crate.name} do not all apply to {crate.name} {carry.version}:"]
    lines += [f"- {crate.path}/{conflict.path}: {conflict.reason}." for conflict in carry.conflicts]
    lines += [
        "",
        f"`python3 scripts/vendored_crates.py diff {crate.name}` shows every one of SeedDesk's changes "
        f"against the {crate.version} base its {BASE_RECORD} records; the comments beside each change "
        f"and `git log -- {crate.path}` say why it exists. Keep every one of them, written against the "
        "new release, when resolving these.",
    ]
    if merged is not None:
        lines.append(f"The merged tree, with conflict markers (SeedDesk's side first, the "
                     f"{crate.version} base in the middle, {carry.version} last), is in {merged}.")
    return "\n".join(lines)




def _text_lines(data: bytes) -> list[str] | None:

    if b"\0" in data:
        return None
    try:
        return data.decode("utf-8").splitlines(keepends=True)
    except UnicodeDecodeError:
        return None


def _mode(upstream: UpstreamFile) -> str:
    return "100755" if upstream.executable else "100644"


@dataclass(frozen=True)
class FileChange:

    path: str
    before: UpstreamFile | None
    after: UpstreamFile | None

    def lines(self) -> tuple[list[str], int, int] | None:

        old = [] if self.before is None else _text_lines(self.before.data)
        new = [] if self.after is None else _text_lines(self.after.data)
        if old is None or new is None:
            return None
        hunks = list(difflib.unified_diff(old, new, n=3))[2:]
        added = sum(1 for line in hunks if line.startswith("+"))
        removed = sum(1 for line in hunks if line.startswith("-"))
        return hunks, added, removed


def changes(base: Tree, tree: Tree) -> list[FileChange]:

    original, ours = upstream_files(base), upstream_files(tree)
    return [FileChange(path, original.get(path), ours.get(path))
            for path in sorted(set(original) | set(ours)) if original.get(path) != ours.get(path)]


def render_diff(crate: VendoredCrate, found: list[FileChange]) -> str:
    """A Git-style unified diff, paths relative to the checkout, that
    `git apply` takes."""

    out: list[str] = []
    for change in found:
        path = f"{crate.path}/{change.path}"
        before, after = change.before, change.after
        out.append(f"diff --git a/{path} b/{path}\n")
        if before is None:
            out.append(f"new file mode {_mode(after)}\n")
        elif after is None:
            out.append(f"deleted file mode {_mode(before)}\n")
        elif before.executable != after.executable:
            out += [f"old mode {_mode(before)}\n", f"new mode {_mode(after)}\n"]
        if before is not None and after is not None and before.data == after.data:
            continue
        old_name = "/dev/null" if before is None else f"a/{path}"
        new_name = "/dev/null" if after is None else f"b/{path}"
        shown = change.lines()
        if shown is None:
            out.append(f"Binary files {old_name} and {new_name} differ\n")
            continue
        out += [f"--- {old_name}\n", f"+++ {new_name}\n"]
        for line in shown[0]:
            out.append(line if line.endswith("\n") else line + "\n\\ No newline at end of file\n")
    return "".join(out)


def render_stat(crate: VendoredCrate, found: list[FileChange]) -> str:

    out = [f"{crate.name} {crate.version} ({crate.url}, SHA-256 {crate.sha256}):\n"]
    width = max((len(change.path) for change in found), default=0)
    insertions = deletions = 0
    for change in found:
        shown = change.lines()
        before, after = change.before, change.after
        kind = ("new" if before is None else "removed" if after is None
                else f"mode {_mode(before)} -> {_mode(after)}" if before.executable != after.executable else "")
        if shown is None:
            counts = "binary"
        else:
            _, added, removed = shown
            insertions, deletions = insertions + added, deletions + removed
            counts = f"+{added} -{removed}"
        out.append(f"  {change.path.ljust(width)} | {counts}{f' ({kind})' if kind else ''}\n")
    out.append(f"  {len(found)} file{'s' if len(found) != 1 else ''} changed, "
               f"{insertions} insertion{'s' if insertions != 1 else ''}(+), "
               f"{deletions} deletion{'s' if deletions != 1 else ''}(-)\n")
    return "".join(out)


def base_archive(crate: VendoredCrate, *, fetch: bool, scratch: Path, store_root: Path | None = None) -> bytes:

    cached = cached_crate(crate.name, crate.version, crate.sha256, store_root=store_root)
    if cached is not None:
        return cached
    if not fetch:
        raise VendoringError(
            f"no local cache holds {crate.name} {crate.version} with SHA-256 {crate.sha256} (looked in "
            "~/.cargo/registry/cache and the shared crate archive store of ~/.cache/seeddesk/shared-build-cache); "
            "rerun with --fetch to download it from static.crates.io")
    return fetch_crate(crate.name, crate.version, crate.sha256, scratch)


def diff(root: Path, names: list[str], *, stat_only: bool = False, fetch: bool = False,
         store_root: Path | None = None) -> str:

    crates = {crate.name: crate for crate in vendored_crates(root)}
    unknown = [name for name in names if name not in crates]
    if unknown:
        raise VendoringError(f"not a vendored crate: {', '.join(unknown)}; the vendored crates are "
                             f"{', '.join(sorted(crates))}")
    out = []
    with tempfile.TemporaryDirectory(prefix="seeddesk-vendored-diff-") as scratch:
        for name in dict.fromkeys(names or sorted(crates)):
            crate = crates[name]
            base = read_crate(base_archive(crate, fetch=fetch, scratch=Path(scratch), store_root=store_root),
                              crate.name, crate.version, crate.sha256)
            found = changes(base, read_tree(root / crate.path))
            out.append(render_stat(crate, found) if stat_only else render_diff(crate, found))
    return "".join(out)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description="Show SeedDesk's changes to its vendored crates.")
    commands = parser.add_subparsers(dest="command", required=True)
    shown = commands.add_parser(
        "diff", help="the exact diff of each vendored crate against the pristine release its upstream-base.json records",
        description="Print the unified diff (paths relative to the checkout) from each crate's recorded, "
                    "SHA-256-checked crates.io release to its tree below third-party/, leaving out the "
                    "upstream-base.json and tjm.json files SeedDesk keeps beside it.")
    shown.add_argument("crates", nargs="*", metavar="CRATE", help="crates to show; every vendored crate when omitted")
    shown.add_argument("--stat", action="store_true", help="one line per changed file instead of the diff")
    shown.add_argument("--fetch", action="store_true",
                       help="download a base no local cache holds from static.crates.io")
    shown.add_argument("--root", type=Path, default=_SCRIPTS_DIRECTORY.parent, help=argparse.SUPPRESS)
    arguments = parser.parse_args(argv)
    try:
        text = diff(arguments.root, arguments.crates, stat_only=arguments.stat, fetch=arguments.fetch)
    except VendoringError as error:
        print(f"vendored_crates.py: {error}", file=sys.stderr)
        return 1
    try:
        sys.stdout.write(text)
        sys.stdout.flush()
    except BrokenPipeError:
        # A pager that quit early is no failure.
        os.dup2(os.open(os.devnull, os.O_WRONLY), sys.stdout.fileno())
    return 0


if __name__ == "__main__":
    sys.exit(main())
