#!/usr/bin/env python3
"""Read redistribution evidence from locked archives and an owner's own files.

This is a notice collector, not a legal clearance or a linker reachability proof.
The inventory deliberately covers all locked target/build/test alternatives.
Read THIRD_PARTY.md for the reviewed scope and unresolved distribution questions.

Nothing here is committed. Each owner's complete inventory — the desktop, its
native programs, every app and shared app crate — is read when it is needed:
`export` for a build that embeds it, `check` for a gate, `aggregate` for a
distribution. A crate's evidence (its declared license, repository, authors
and notice texts) is read from its archive once per account and kept in the
shared notice cache under the archive's SHA-256 (`NoticeCache`); the archive
comes from Cargo's account cache, the checkout's kept downloads or the shared
crate archive store, and only otherwise from crates.io, and is always checked
against the checksum its lockfile records. Pinned native sources are read the
same way. An owner's own third-party material is read from its directory.

An app's or a shared app crate's inventory records every path relative to its
own directory and names its scope by that directory's name, never by where the
directory lies. `export --app-directory` and `check --app-directory` read an
app wherever it is. The desktop's own scope, `.`, is the checkout itself. The
distribution `aggregate` assembles names every path from the checkout again.

The apps of the asset repositories the trusted host names are scopes too, named
`app-repositories/<name>/<id>` as the job model names their directories
(`scripts/app_location.py`), so `check` reads their evidence as it reads
SeedDesk's own. They stay out of SeedDesk's own distribution.
"""

from __future__ import annotations

import argparse
from collections.abc import Callable, Iterable
from dataclasses import dataclass
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import re
import sys
import tarfile
import tomllib

# App Makefiles use an isolated interpreter, just like the catalog does.
SCRIPTS = Path(__file__).resolve().parent
if str(SCRIPTS) not in sys.path:
    sys.path.insert(0, str(SCRIPTS))
from app_location import (  # noqa: E402
    APPS_DIRECTORY,
    AppRoots,
    application_named_by,
    host_repositories,
    repository_of,
)
from xwayland_server import SOURCES  # noqa: E402
import xwayland_server as _recipe  # noqa: E402
import atomic_file  # noqa: E402
from third_party_archives import NATIVE_ARCHIVES  # noqa: E402

#: The recipe this process imported `SOURCES` from, as it read it. A checkout
#: whose recipe still holds these bytes pins exactly `SOURCES`, even when it
#: is this script's own checkout and the file changed since.
_IMPORTED_RECIPE = Path(_recipe.__file__).read_bytes()

ROOT = Path(__file__).resolve().parents[1]
REGISTRY = "registry+https://github.com/rust-lang/crates.io-index"
NOTICE_PREFIXES = ("license", "licence", "copying", "copyright", "notice", "authors")
# SQLite's amalgamation has its own dedication, distinct from its MIT Rust
# bindings. Only these members belong to the approved bundled build; optional
# sources such as the WASI VFS receive no approval through this declaration.
SQLITE_CRATE = "libsqlite3-sys"
SQLITE_LICENSE = "LicenseRef-SQLite-Public-Domain"
SQLITE_MEMBERS = frozenset({"sqlite3/sqlite3.c", "sqlite3/sqlite3.h", "sqlite3/sqlite3ext.h"})
# What a member is labelled when its text is not under SQLite's dedication alone.
SQLITE_UNRECOGNISED = "UNRECOGNISED"
# SQLite's license as it stands: its authors' public-domain dedication, which
# every source file states with this blessing or, in a few, as its first
# sentence alone, and the older public-domain note on its printf code. SeedDesk's maintainer approved SQLite at every version
# for as long as these remain its only license statements, so changing this
# text is a license policy decision, never a repair.
SQLITE_DEDICATION = ("The author disclaims copyright to this source code. In place of a legal "
                     "notice, here is a blessing: May you do good and not evil. May you find "
                     "forgiveness for yourself and forgive others. May you share freely, never "
                     "taking more than you give.")
SQLITE_STATEMENTS = (SQLITE_DEDICATION, "The author disclaims copyright to this source code.",
                     "The \"printf\" code that follows dates from the 1980's. It is in the public domain.")
# Wording that would make a statement about terms. Outside the statements
# above, any of it means the member is under something other than SQLite's dedication.
SQLITE_LICENSE_WORDS = re.compile(
    r"copyright|licen[cs]|spdx|permission is hereby|rights reserved|public domain|blessing"
    r"|\b(?:l?gpl|warrant|patent|trademark)", re.I)
# Comment decoration and whitespace, which a statement may be wrapped across.
SQLITE_LAYOUT = re.compile(r"[\s*/]+")
COMMENT = re.compile(r"/\*.*?\*/|<!--.*?-->|<copyright>.*?</copyright>", re.DOTALL)
LICENSE_WORDS = re.compile(r"copyright|permission is hereby|SPDX-License-Identifier", re.I)
# A local license text named by its SPDX identifier, such as `MPL-2.0.txt`.
SPDX_LICENSE_TEXT = re.compile(r"[A-Z][A-Za-z]*(?:-[A-Za-z]+)*-\d+(?:\.\d+)*\.txt")
# Local directories that hold assets whose provenance and licenses are recorded,
# including original project artwork and upstream data embedded by an app.
THIRD_PARTY_DIRECTORIES = ("third-party", "fonts", "fixtures", "data", "icons")

#: The one inventory format: complete and self-contained, texts included.
SCHEMA = 2
#: What an export writes. Below an owner's `third-party` directory these names,
#: and the text store older revisions committed, are never third-party material.
OUTPUT_NAMES = {"inventory.json", "NOTICES.txt", "INVENTORY.md", "notice-texts.json"}
# Every directory's `tjm.json` names the test jobs its files feed
# (`test_job_model.MAPPING_FILE`). It is this repository's own configuration,
# never third-party material, even beside a font or a vendored notice.
TEST_JOB_MAPPING = "tjm.json"
# Beyond its lockfile, the desktop's inventory reads these trees' third-party
# material. The controller embeds the notice texts read from them:
# `desktop_notice_input` in `crates/seeddesk-workflow/src/preview_closure.rs`
# mirrors which of the files `hashes(".", path)` selects `_local_notices` takes
# text from, and must stay in step with both.
ROOT_INPUT_TREES = ("crates", "third-party", "sdscheduler")
SKIPPED_DIRECTORIES = ("target", ".git", "__pycache__")
SCOPE_MANIFEST = re.compile(r"((?:crates/)?apps/[^/]+|app-repositories/[^/]+/[^/]+)/Cargo\.toml")


def digest(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def scopes(root: Path, *, repositories: bool = True) -> list[str]:
    """Ownership follows the same app/shared-app directories as gate selection,
    and, with `repositories`, every app of an asset repository the host names; a
    built-in app one of those takes the place of is no scope then."""
    import native_programs
    native = {Path(program.manifest).parent.as_posix() for program in native_programs.load(root)
              if program.manifest != "Cargo.toml"}
    own = [".", *sorted(native), *sorted(p.parent.relative_to(root).as_posix()
                        for pattern in (f"{APPS_DIRECTORY}/*/Cargo.toml", "crates/apps/*/Cargo.toml")
                        for p in root.glob(pattern))]
    named = host_repositories() if repositories else ()
    if not named:
        return own
    roots = AppRoots(root, named)
    shadowed = roots.shadowed()
    return [*(scope for scope in own if application_named_by(scope) not in shadowed or scope.startswith("crates/")),
            *sorted(location.path for location in roots.from_repositories.values()
                    if (location.directory / "Cargo.toml").is_file())]


@dataclass(frozen=True)
class Owner:
    """One notice scope: the name its inventory records and where it lies."""

    #: `.` for the desktop; an app's or a shared crate's directory name.
    name: str
    #: The scope's own directory, which every path its inventory records is
    #: relative to.
    directory: Path

    @property
    def desktop(self) -> bool:
        return self.name == "."


def owner_of(root: Path, scope: str) -> Owner:
    """The owner of one of this checkout's scopes: `.`, apps/<id> or crates/apps/<id>."""
    directory = scope_directory(root, scope)
    return Owner("." if scope == "." else PurePosixPath(scope).name, directory)


def app_owner(directory: Path) -> Owner:
    """The owner of one app's own scope, wherever the app's directory lies."""
    directory = directory.absolute()
    if directory.is_symlink() or not directory.is_dir():
        raise ValueError(f"an app directory must be a real directory: {directory}")
    for required in ("Cargo.toml", "seeddesk-app.toml"):
        if not (directory / required).is_file():
            raise ValueError(f"{directory} is no app directory: it has no {required}")
    return Owner(directory.name, directory)


def scope_directory(root: Path, scope: str) -> Path:
    named = repository_of(scope)
    if named is not None:
        return _repository_scope_directory(root, scope, *named)
    parts = PurePosixPath(scope).parts
    import native_programs
    native = {Path(program.manifest).parent.as_posix() for program in native_programs.load(root)
              if program.manifest != "Cargo.toml"}
    if scope != "." and not (
        application_named_by(scope) is not None
        or len(parts) == 3 and parts[:2] == ("crates", "apps")
        or scope in native
    ):
        raise ValueError(f"invalid notice scope: {scope!r}")
    if scope != "." and (PurePosixPath(scope).as_posix() != scope
                          or any(p in (".", "..") for p in parts)):
        raise ValueError(f"invalid notice scope: {scope!r}")
    directory = root / scope
    if directory.resolve() != root.resolve().joinpath(*parts):
        raise ValueError(f"notice scope must not traverse a symbolic link: {scope!r}")
    if scope != "." and not (directory / "Cargo.toml").is_file():
        raise ValueError(f"notice scope has no Cargo.toml: {scope}")
    return directory


def lockfiles(root: Path, scope: str | None = None) -> list[Path]:
    if scope is None:
        return sorted(lock for each in scopes(root) for lock in lockfiles(root, each))
    lock = scope_directory(root, scope) / "Cargo.lock"
    if scope.startswith("crates/apps/") and not lock.exists():
        return []  # These crates can resolve entirely through their consumers.
    if not lock.is_file():
        raise ValueError(f"notice scope has no Cargo.lock: {scope}")
    return [lock]


def _owned_lockfiles(scope: Owner) -> list[Path]:
    lock = scope.directory / "Cargo.lock"
    if not lock.is_file():
        raise ValueError(f"notice scope has no Cargo.lock: {scope.directory}")
    return [lock]


def packages(root: Path, scope: str) -> list[dict]:
    """Every crates.io package one scope locks, with the lockfiles, relative to
    the scope's directory, that lock it."""
    return _packages(root, owner_of(root, scope), lockfiles(root, scope))


def _packages(root: Path, scope: Owner, locks: list[Path]) -> list[dict]:
    # A patched path dependency still owes its upstream copyright notices.
    # Resolve its verified base through the updater's record, so application
    # inventories retain that evidence when Cargo stops naming the registry.
    from vendored_crates import vendored_crates
    vendored = {crate.name: crate for crate in vendored_crates(root)} if (root / "Cargo.toml").is_file() else {}
    found: dict[tuple[str, str, str], dict] = {}
    for lock in locks:
        for package in tomllib.loads(lock.read_text()).get("package", []):
            if "source" not in package:
                crate = vendored.get(package["name"])
                if crate is None:
                    continue
                if crate.version != package["version"]:
                    raise ValueError(f"vendored {crate.name} base {crate.version} differs from "
                                     f"its locked version {package['version']} in {lock}")
                checksum = crate.sha256
            else:
                if package["source"] != REGISTRY:
                    raise ValueError(f"review the non-registry source in {lock}: {package['name']}")
                checksum = package["checksum"]
            key = (package["name"], package["version"], checksum)
            entry = found.setdefault(key, {
                "name": key[0], "version": key[1], "sha256": key[2], "lockfiles": [],
                "url": f"https://static.crates.io/crates/{key[0]}/{key[0]}-{key[1]}.crate",
            })
            entry["lockfiles"].append(lock.relative_to(scope.directory).as_posix())
    return [found[key] for key in sorted(found)]


def _located(scope: str, path: str) -> str:
    """The checkout's own path of a path one of its scopes records."""
    return path if scope == "." else f"{scope}/{path}"


def pinned_sources(root: Path | None = None) -> tuple:
    """The native sources the recipe of the checkout at `root` pins.

    A checkout's inventory records its own recipe's pins. This process
    imported the recipe beside this script, which is that very file whenever
    `root` is this script's own checkout or holds an identical recipe. Another
    checkout's differing recipe — the dependency upgrade's preparation copy,
    whose pins it just moved — is read from that checkout, under a name of its
    own, so this process's own pins never change.
    """

    if root is None:
        return SOURCES
    recipe = root / "scripts" / "xwayland_server.py"
    try:
        raw = recipe.read_bytes()
    except OSError:
        return SOURCES
    if raw == _IMPORTED_RECIPE:
        return SOURCES
    import importlib.util

    name = "_seeddesk_recipe_" + digest(raw)[:16]
    module = sys.modules.get(name)
    if module is None:
        spec = importlib.util.spec_from_loader(name, loader=None, origin=os.fspath(recipe))
        module = importlib.util.module_from_spec(spec)
        module.__file__ = os.fspath(recipe)
        # Dataclasses look their own module up while they are being defined.
        sys.modules[name] = module
        try:
            exec(compile(raw, os.fspath(recipe), "exec"), module.__dict__)  # noqa: S102 - that checkout's recipe
        except BaseException:
            sys.modules.pop(name, None)
            raise
    return tuple(module.SOURCES)


def native_sources(root: Path | None = None) -> list[dict]:
    return [{"name": s.name, "version": s.version, "sha256": s.sha256,
             "url": s.url, "purpose": s.purpose} for s in pinned_sources(root)]


def _under(path: str, directory: str) -> bool:
    return path == directory or path.startswith(directory + "/")


def hashes(scope: str, path: str) -> bool:
    """Whether `scope`'s evidence is read from the repository path `path`.

    `local_inputs` walks the checkout with this rule, and `make tree-check` holds
    every tracked file it selects to naming the job that checks that evidence.
    """
    if scope == ".":
        if path == "Cargo.lock":
            return True
        if not any(_under(path, tree) for tree in ROOT_INPUT_TREES) or _under(path, "crates/apps"):
            return False
        return _material(PurePosixPath(path), desktop=True)
    if path == f"{scope}/Cargo.lock":
        return True
    if not _under(path, scope):
        return False
    return _material(PurePosixPath(path).relative_to(scope), desktop=False)


def _material(relative: PurePosixPath, *, desktop: bool) -> bool:
    """Whether a file at `relative` in a scope's directory is third-party
    material its evidence is read from."""
    if any(part in SKIPPED_DIRECTORIES for part in relative.parts[:-1]):
        return False
    if relative.name == TEST_JOB_MAPPING or (
            relative.parent == PurePosixPath("third-party") and relative.name in OUTPUT_NAMES):
        return False
    return any(part in THIRD_PARTY_DIRECTORIES for part in relative.parts)


def _repository_scope_directory(root: Path, scope: str, name: str, app: str) -> Path:
    """The directory of a named asset repository's app, from the host input."""
    repositories = host_repositories()
    location = AppRoots(root, repositories).from_repositories.get(app) if repositories else None
    if location is None or location.repository is None or location.repository.name != name \
            or scope != location.path:
        raise ValueError(f"invalid notice scope: {scope!r} is no app of an asset repository the host names")
    if not (location.directory / "Cargo.toml").is_file():
        raise ValueError(f"notice scope has no Cargo.toml: {scope}")
    return location.directory


def tracked_inputs(files: Iterable[str]) -> dict[str, str]:
    """Each of these repository paths that an inventory hashes, with its scope."""
    files = list(files)
    owners = [".", *sorted(m.group(1) for f in files if (m := SCOPE_MANIFEST.fullmatch(f)))]
    return {path: scope for path in files for scope in owners if hashes(scope, path)}


def local_inputs(root: Path, scope: str = ".") -> list[Path]:
    if scope != ".":
        return _owned_inputs(owner_of(root, scope), lockfiles(root, scope))
    paths = set(lockfiles(root, scope))
    for tree in ROOT_INPUT_TREES:
        for parent, directories, files in os.walk(root / tree):
            directories[:] = sorted(d for d in directories
                                    if d not in SKIPPED_DIRECTORIES
                                    and Path(parent) / d != root / "crates/apps")
            for name in files:
                path = Path(parent) / name
                if hashes(scope, path.relative_to(root).as_posix()):
                    paths.add(path)
    return sorted(paths)


def _owned_inputs(scope: Owner, locks: list[Path]) -> list[Path]:
    """An app's or a shared crate's inputs: its lockfile and its material."""
    paths = set(locks)
    for parent, directories, files in os.walk(scope.directory):
        directories[:] = sorted(d for d in directories if d not in SKIPPED_DIRECTORIES)
        for name in files:
            path = Path(parent) / name
            if _material(PurePosixPath(path.relative_to(scope.directory).as_posix()), desktop=False):
                paths.add(path)
    return sorted(paths)


def input_hashes(root: Path, scope: str = ".") -> dict[str, str]:
    return _input_hashes(owner_of(root, scope), local_inputs(root, scope))


def _input_hashes(scope: Owner, inputs: list[Path]) -> dict[str, str]:
    return {p.relative_to(scope.directory).as_posix(): digest(p.read_bytes()) for p in inputs}


def notice_file(name: str) -> bool:
    leaf = PurePosixPath(name).name.lower()
    return (leaf.startswith(NOTICE_PREFIXES) or leaf == "ofl.txt"
            or any(part in NOTICE_PREFIXES for part in re.split(r"[-_.\s]+", leaf)))


def source_notice_blocks(text: str) -> list[str]:
    blocks = [m.group() for m in COMMENT.finditer(text) if LICENSE_WORDS.search(m.group())]
    # Rust line-comment copyright and SPDX headers, including generated bindings.
    blocks.extend(m.group() for m in re.finditer(r"(?m)(?:(?:[ \t]*//[^\n]*)\n)+", text)
                  if LICENSE_WORDS.search(m.group()))
    return blocks


def sqlite_license(text: str) -> tuple[str, list[str]]:
    """The license a bundled SQLite member is under, and any other statement of terms in it.

    The member is under SQLite's dedication only when it states the blessing
    and every word about copyright, licenses, warranties, patents, trademarks
    or the public domain belongs to one of `SQLITE_STATEMENTS`, the longest
    first. The whole text is read, code as well as comments, with its comment
    layout flattened. Each other statement is quoted with its surroundings.
    """
    flat = SQLITE_LAYOUT.sub(" ", text)
    dedicated = SQLITE_DEDICATION in flat
    for statement in SQLITE_STATEMENTS:
        flat = flat.replace(statement, " ")
    others: list[str] = []
    end = 0
    for match in SQLITE_LICENSE_WORDS.finditer(flat):
        if match.start() < end:
            continue  # Already quoted with the statement before it.
        end = match.end() + 80
        others.append(flat[max(0, match.start() - 80):end].strip())
    others = others[:8]
    if not dedicated:
        others.insert(0, "the file does not state SQLite's public-domain dedication")
    return (SQLITE_LICENSE if not others else SQLITE_UNRECOGNISED), others


def archive_notices(path: Path, expected: str, *, mesa: bool = False) -> tuple[dict, dict]:
    data = path.read_bytes()
    if digest(data) != expected:
        raise ValueError(f"archive checksum differs from its reviewed pin: {path}")
    notices: dict[str, str] = {}
    manifest = {}
    bundled_files: dict[str, dict] = {}
    bundled_version = None
    with tarfile.open(path) as archive:
        for member in archive.getmembers():
            if not member.isfile():
                continue
            relative = PurePosixPath(member.name)
            if len(relative.parts) < 2:
                continue
            name = PurePosixPath(*relative.parts[1:]).as_posix()
            if mesa and name != "include/GL/internal/dri_interface.h":
                continue  # Only this header enters SeedDesk's build, never Mesa's implementation.
            if name == "Cargo.toml":
                manifest = tomllib.loads(archive.extractfile(member).read().decode())["package"]
            is_notice = notice_file(name)
            if not is_notice and relative.suffix not in (".rs", ".c", ".h", ".xml", ".S"):
                continue
            contents = archive.extractfile(member).read()
            if name in SQLITE_MEMBERS and name in bundled_files:
                raise ValueError(f"duplicate bundled archive member: {name}")
            try:
                text = contents.decode("utf-8")
            except UnicodeDecodeError:
                # Legacy X.Org copyright headers use Latin-1; preserve their
                # author names instead of substituting replacement characters.
                text = contents.decode("latin-1")
            if name in SQLITE_MEMBERS:
                license, others = sqlite_license(text)
                bundled_files[name] = {"sha256": digest(contents), "license": license, "statements": others}
            if name == "sqlite3/sqlite3.h":
                versions = re.findall(r'(?m)^#define SQLITE_VERSION\s+"([0-9.]+)"\s*$', text)
                bundled_version = versions[0] if len(versions) == 1 else None
            if is_notice:
                notices[name] = text
            else:
                for i, block in enumerate(source_notice_blocks(text)):
                    notices[f"{name} (notice {i + 1})"] = block
    # This reserved evidence field is computed here, never trusted from Cargo.toml.
    manifest.pop("_bundled_files", None)
    manifest.pop("_bundled_version", None)
    if manifest.get("name") == SQLITE_CRATE:
        manifest["_bundled_files"] = bundled_files
        manifest["_bundled_version"] = bundled_version
    return manifest, notices


def _extraction_identity() -> str:
    """What the archive-derived evidence depends on besides the archive.

    A cached crate's evidence is keyed by this as well as the archive's own
    SHA-256, so changing how notices are read never reuses evidence an
    earlier reader produced: the source of the reading functions and the
    patterns they apply, nothing a person must remember to bump.
    """
    import inspect

    parts = [inspect.getsource(function) for function in
             (archive_notices, notice_file, source_notice_blocks, sqlite_license)]
    parts += [COMMENT.pattern, LICENSE_WORDS.pattern, repr(NOTICE_PREFIXES),
              SQLITE_CRATE, repr(sorted(SQLITE_MEMBERS)), SQLITE_LICENSE, SQLITE_UNRECOGNISED,
              repr(SQLITE_STATEMENTS), SQLITE_LICENSE_WORDS.pattern, SQLITE_LAYOUT.pattern]
    return digest("\0".join(parts).encode())[:16]


EXTRACTION = _extraction_identity()
#: The namespace of `shared_build_cache.py` holding read archive evidence.
NOTICE_NAMESPACE = "crate-notices-v1"
#: Where a checkout keeps the same evidence while the shared store is absent.
LOCAL_NOTICES = Path("target/seeddesk-third-party-notices")
#: Every locked crate of every SeedDesk and app lockfile is well below a
#: thousand entries of a few kilobytes; old versions are evicted beyond this.
MAX_NOTICE_ENTRIES = 16384
HEX = re.compile(r"[0-9a-f]{64}\Z")


class NoticeCache:
    """Evidence read from checked archives, by the archive's SHA-256.

    An entry holds exactly what `archive_notices` returned for those bytes,
    so it can be reused by every checkout and owner that locks the same
    archive. It decides nothing by itself: the checksum it is filed under
    comes from the lockfile, and a damaged or foreign entry is read again
    from the archive.
    """

    def __init__(self, root: Path, directory: Path | None = None):
        self.directory = directory if directory is not None else self._default(root)
        self.objects = self.directory / "objects"
        self._memory: dict[str, tuple[dict, dict]] = {}
        #: Whether entries can be kept; nothing is created before the first.
        self._writable = True

    @staticmethod
    def _default(root: Path) -> Path:
        import shared_build_cache

        base = shared_build_cache.default_root()
        try:
            shared_build_cache.require_private(base)
        except shared_build_cache.Unavailable:
            return root / LOCAL_NOTICES
        return base / NOTICE_NAMESPACE

    def _path(self, checksum: str) -> Path:
        if HEX.fullmatch(checksum) is None:
            raise ValueError(f"an archive's SHA-256 must be 64 lowercase hexadecimal digits: {checksum!r}")
        return self.objects / f"{EXTRACTION}-{checksum}.json"

    def get(self, checksum: str, identity: tuple[str, str] | None) -> tuple[dict, dict] | None:
        """The manifest and notices read from the archive, or None."""
        if checksum in self._memory:
            return self._memory[checksum]
        path = self._path(checksum)
        try:
            document = json.loads(path.read_bytes())
            manifest, notices = document["manifest"], document["notices"]
            valid = (document["schema"] == 1 and document["sha256"] == checksum
                     and document["extraction"] == EXTRACTION
                     and isinstance(manifest, dict) and isinstance(notices, dict)
                     and all(isinstance(k, str) and isinstance(v, str) for k, v in notices.items())
                     and (identity is None
                          or (manifest.get("name"), manifest.get("version")) == identity))
            if valid:
                bundled_material(manifest)  # Incomplete or damaged member evidence is a cache miss.
        except FileNotFoundError:
            return None
        except (OSError, ValueError, KeyError, TypeError):
            valid = False
        if not valid:
            path.unlink(missing_ok=True)
            return None
        try:
            os.utime(path, None)  # Recently used entries outlive eviction.
        except OSError:
            pass
        self._memory[checksum] = (manifest, notices)
        return manifest, notices

    def put(self, checksum: str, manifest: dict, notices: dict) -> None:
        self._memory[checksum] = (manifest, notices)
        if not self._writable:
            return
        document = {"schema": 1, "sha256": checksum, "extraction": EXTRACTION,
                    "manifest": manifest, "notices": notices}
        try:
            # Private: the shared store's namespaces are this account's alone.
            self.directory.mkdir(mode=0o700, parents=True, exist_ok=True)
            self.objects.mkdir(mode=0o700, exist_ok=True)
            atomic_file.write_bytes(self._path(checksum),
                                    json.dumps(document, ensure_ascii=False, sort_keys=True).encode())
            self._evict()
        except OSError as error:
            # The evidence is in hand; only the next reader pays for this.
            print(f"Third-party notice evidence could not be kept: {error}", file=sys.stderr)
            self._writable = False

    def _evict(self) -> None:
        entries = list(os.scandir(self.objects))
        if len(entries) <= MAX_NOTICE_ENTRIES:
            return
        entries.sort(key=lambda entry: entry.stat(follow_symlinks=False).st_mtime_ns)
        for entry in entries[:len(entries) - MAX_NOTICE_ENTRIES * 9 // 10]:
            try:
                os.unlink(entry.path)
            except FileNotFoundError:
                pass


def _account_crate_caches() -> list[Path]:
    """Cargo's own archive caches of this account, `HOME`'s and NSS's."""
    import pwd

    homes = [os.environ.get("HOME"), pwd.getpwuid(os.geteuid()).pw_dir]
    found: list[Path] = []
    for home in dict.fromkeys(h for h in homes if h):
        registry = Path(home) / ".cargo/registry/cache"
        if registry.is_dir():
            found.extend(sorted(entry for entry in registry.iterdir() if entry.is_dir()))
    return found


def _sha256_file(path: Path) -> str:
    accumulator = hashlib.sha256()
    with path.open("rb") as stream:
        for block in iter(lambda: stream.read(1024 * 1024), b""):
            accumulator.update(block)
    return accumulator.hexdigest()


def crate_archive(root: Path, package: dict) -> Path:
    """One locked crate's archive, checked against its lockfile checksum.

    Reused from Cargo's account cache, this checkout's kept downloads or the
    account's shared crate archive store, and otherwise fetched from
    crates.io and published to that store for every other checkout.
    """
    import crate_archive_store
    import third_party_archives

    name, version, checksum = package["name"], package["version"], package["sha256"]
    leaf = f"{name}-{version}.crate"
    kept = root / "target/seeddesk-kept-crates/registry/cache"
    candidates = [cache / leaf for cache in _account_crate_caches()]
    if kept.is_dir():
        candidates += [index / leaf for index in sorted(kept.iterdir()) if index.is_dir()]
    local = root / third_party_archives.CRATE_ARCHIVES / leaf
    candidates.append(local)
    for candidate in candidates:
        try:
            if candidate.is_file() and _sha256_file(candidate) == checksum:
                return candidate
        except OSError:
            continue
    local.parent.mkdir(parents=True, exist_ok=True)
    with crate_archive_store.session(checksum) as store:
        if store is not None and store.restore(checksum, local):
            return local
        local.unlink(missing_ok=True)
        try:
            third_party_archives.download_crate(name, version, checksum, local)
        except third_party_archives.FetchFailure as failure:
            raise ValueError(f"the archive of {name} {version}, which its notices are read from, "
                             f"could not be fetched: {failure.detail}") from failure
        if store is not None:
            store.publish(checksum, local)
    return local


def crate_evidence(root: Path, packages: list[dict], cache: NoticeCache) -> dict[str, tuple[dict, dict]]:
    """Each package's archive manifest and notices, by archive SHA-256.

    Only archives no cache has read yet are collected — several at once, as
    that is mostly waiting on the network — and then read one by one.
    """
    from concurrent.futures import ThreadPoolExecutor

    found: dict[str, tuple[dict, dict]] = {}
    missing: dict[str, dict] = {}
    for package in packages:
        checksum = package["sha256"]
        cached = cache.get(checksum, (package["name"], package["version"]))
        if cached is not None:
            found[checksum] = cached
        else:
            missing.setdefault(checksum, package)
    if missing:
        with ThreadPoolExecutor(max_workers=8) as pool:
            archives = dict(zip(missing, pool.map(lambda package: crate_archive(root, package),
                                                  missing.values())))
        for checksum, package in missing.items():
            name = f"{package['name']}-{package['version']}"
            manifest, notices = archive_notices(archives[checksum], checksum)
            if (manifest.get("name"), manifest.get("version")) != (package["name"], package["version"]):
                raise ValueError(f"archive manifest identity differs from its lock: {name}")
            cache.put(checksum, manifest, notices)
            found[checksum] = (manifest, notices)
    return found


def native_evidence(root: Path, cache: NoticeCache) -> list[tuple[object, dict]]:
    """Each pinned native source with the notices of its checked archive."""
    import xwayland_server

    result = []
    for source in pinned_sources(root):
        cached = cache.get(source.sha256, None)
        if cached is None:
            archive = xwayland_server.download(source, root / NATIVE_ARCHIVES)
            _, notices = archive_notices(archive, source.sha256, mesa=source.name == "mesa")
            if not notices:
                raise ValueError(f"no native source notices found: {source.name}")
            cache.put(source.sha256, {}, notices)
        else:
            notices = cached[1]
        result.append((source, notices))
    return result


def declared_license(manifest: dict) -> str:
    """The license expression a crate's published manifest declares."""
    return manifest.get("license", manifest.get("license-file", "UNDECLARED"))


def bundled_material(manifest: dict) -> list[dict]:
    """The separately licensed SQLite members, from the same checked archive:
    each one's hash, the license its text is under and any other statement of
    terms it makes (`sqlite_license`)."""
    if manifest.get("name") != SQLITE_CRATE:
        return []
    files = manifest.get("_bundled_files")
    if "_bundled_version" not in manifest or not isinstance(files, dict) or any(
            name not in SQLITE_MEMBERS or not isinstance(member, dict)
            or set(member) != {"sha256", "license", "statements"}
            or not isinstance(member["sha256"], str) or HEX.fullmatch(member["sha256"]) is None
            or member["license"] not in (SQLITE_LICENSE, SQLITE_UNRECOGNISED)
            or not isinstance(member["statements"], list)
            or not all(isinstance(statement, str) for statement in member["statements"])
            or (member["license"] == SQLITE_LICENSE) == bool(member["statements"])
            for name, member in files.items()):
        raise ValueError("SQLite archive evidence has no valid bundled member hashes and licenses")
    return [{"path": name, "sha256": member["sha256"], "license": member["license"],
             "statements": member["statements"]}
            for name, member in sorted(files.items())]


def crate_licenses(root: Path, scope: Owner, locks: list[Path],
                   cache: NoticeCache | None = None) -> list[dict]:
    """Every crate `locks` lock, with the license its archive declares."""
    cache = NoticeCache(root) if cache is None else cache
    crates = _packages(root, scope, locks)
    evidence = crate_evidence(root, crates, cache)
    for package in crates:
        manifest = evidence[package["sha256"]][0]
        package["license"] = declared_license(manifest)
        package["bundled_material"] = bundled_material(manifest)
        if package["name"] == SQLITE_CRATE:
            package["bundled_version"] = manifest["_bundled_version"]
    return crates


def compute(root: Path, scope: Owner, locks: list[Path], inputs: list[Path],
            cache: NoticeCache | None = None) -> dict:
    """One owner's complete inventory, read from its locked archives and files.

    Nothing of it is committed: crate and native evidence comes from the
    shared notice cache or the checked archives, local notices from the
    owner's own third-party material, and supplemental evidence from
    `third-party/license-evidence/crates/<crate>-<version>` of SeedDesk or the owner.
    """
    cache = NoticeCache(root) if cache is None else cache
    directory = scope.directory
    sections: dict[str, dict] = {}

    def add(origin: str, text: str) -> str:
        key = digest(text.encode())
        entry = sections.setdefault(key, {"origins": [], "text": text})
        entry["origins"].append(origin)
        return key

    crates = _packages(root, scope, locks)
    evidence = crate_evidence(root, crates, cache)
    for package in crates:
        name = f"{package['name']}-{package['version']}"
        manifest, archived = evidence[package["sha256"]]
        notices = dict(archived)
        package["license"] = declared_license(manifest)
        package["bundled_material"] = bundled_material(manifest)
        if package["name"] == SQLITE_CRATE:
            package["bundled_version"] = manifest["_bundled_version"]
        package["repository"] = manifest.get("repository")
        package["authors"] = manifest.get("authors", [])
        # Shared evidence may be reused without changing its owner; evidence
        # one owner alone needs lives beside that owner.
        for owner in dict.fromkeys((root, directory)):
            supplemental = owner / "third-party/license-evidence/crates" / name
            notices.update({"upstream/" + p.relative_to(supplemental).as_posix(): p.read_text()
                            for p in sorted(supplemental.rglob("*"))
                            if p.is_file() and p.name != TEST_JOB_MAPPING})
        package["notices"] = [add(f"{name}: {n}", t) for n, t in sorted(notices.items())]
        if not notices:
            # Preserve what upstream actually declared; never invent a copyright holder.
            declaration = json.dumps(manifest, ensure_ascii=False, indent=2) + "\n"
            package["notices"] = [add(f"{name}: published Cargo.toml (no standalone notice found)", declaration)]
            package["review"] = "Published license declaration only; see THIRD_PARTY.md."

    native = native_sources(directory) if scope.desktop else []
    if scope.desktop:
        for package, (source, notices) in zip(native, native_evidence(root, cache), strict=True):
            package["notices"] = [add(f"{source.name}-{source.version}: {n}", t)
                                  for n, t in sorted(notices.items())]

    for section in _local_notices(scope, inputs).values():
        for origin in section["origins"]:
            add(origin, section["text"])

    inventory = {"schema": SCHEMA, "scope": scope.name, "inputs": _input_hashes(scope, inputs),
                 "crates": crates, "native_sources": native,
                 "notices": {key: {"origins": sorted(set(section["origins"])), "text": section["text"]}
                             for key, section in sorted(sections.items())}}
    return validate_inventory(inventory)


def local_notices(root: Path, scope: str) -> dict:
    return _local_notices(owner_of(root, scope), local_inputs(root, scope))


def _local_notices(scope: Owner, inputs: list[Path],
                   located: Callable[[str], str] = lambda path: path) -> dict:
    """The notices a scope's own files hold, by text, with their origins.

    A file's origin is its path relative to the scope's directory, as
    `located` names it; the distribution `aggregate` names it from the checkout.
    An evidence record's path in `third-party/license-evidence/sources.json` is
    relative to the scope's directory too.
    """
    directory = scope.directory
    sections: dict[str, dict] = {}

    def add(origin: str, text: str) -> None:
        key = digest(text.encode())
        section = sections.setdefault(key, {"origins": [], "text": text})
        section["origins"].append(origin)

    for path in inputs:
        relative = path.relative_to(directory).as_posix()
        if (notice_file(path.name) or path.suffix == ".md" or path.name.startswith("CC")
                or SPDX_LICENSE_TEXT.fullmatch(path.name)):
            if "/license-evidence/crates/" in f"/{relative}":
                continue
            add(located(relative), path.read_text())
        elif "third-party" in path.relative_to(directory).parts and path.suffix in (".rs", ".c", ".h", ".xml", ".S"):
            contents = path.read_bytes()
            try:
                text = contents.decode("utf-8")
            except UnicodeDecodeError:
                text = contents.decode("latin-1")
            for i, block in enumerate(source_notice_blocks(text)):
                add(f"{located(relative)} (notice {i + 1})", block)
    evidence_path = directory / "third-party/license-evidence/sources.json"
    evidence = json.loads(evidence_path.read_text()) if evidence_path.is_file() else []
    for record in evidence:
        path = directory / record["path"]
        if not path.resolve().is_relative_to(directory.resolve()):
            raise ValueError(f"evidence must belong to {scope.name}: {record['path']}")
        if digest(path.read_bytes()) != record["sha256"]:
            raise ValueError(f"upstream evidence changed: {record['path']}")
        add(record["url"], path.read_text())
    if evidence:
        add(f"Upstream retrieval identities ({scope.name})", json.dumps(evidence, indent=2) + "\n")

    return sections


def render_notices(inventory: dict) -> str:
    heading = """SeedDesk third-party notices
===========================

SeedDesk-owned material is MIT; these components retain their own terms.
This is a conservative notice inventory, including locked build, test and
non-Linux alternatives, not a claim that every listed component is in every
binary. License alternatives remain alternatives. Prefer MIT where offered;
retain additional AND terms, Apache notices, font and data licenses.

Read THIRD_PARTY.md for scope, attribution, modifications, unresolved evidence,
and the native-link and source-distribution checks needed before a release.
This notice inventory does not replace any required corresponding-source payload.

"""
    text = heading + f"Inventory scope: {inventory['scope']}\n"
    for package in inventory["crates"]:
        for member in package.get("bundled_material", []):
            text += (f"\nBundled source: {package['name']}-{package['version']}: {member['path']}\n"
                     f"License: {member['license']}\nSHA-256: {member['sha256']}\n")
    for key, section in sorted(inventory["notices"].items()):
        text += f"\n{'=' * 72}\nNotice {key}\n"
        text += "\n".join(section["origins"]) + "\n\n" + section["text"] + "\n"
    return text


def write_json(path: Path, document: dict) -> None:
    write_text(path, json.dumps(document, ensure_ascii=False, indent=2) + "\n")


def write_text(path: Path, text: str) -> None:
    # Include inputs must keep their mtime when the retained evidence has not
    # changed; every app build prepares its own expanded inventory.
    data = text.encode("utf-8")
    if not path.is_file() or path.read_bytes() != data:
        path.parent.mkdir(parents=True, exist_ok=True)
        atomic_file.write_bytes(path, data)


def validate_inventory(inventory: dict) -> dict:
    """Refuse an inventory whose texts or references do not hold together.

    Every notice text matches the identity it is filed under, and every
    crate and native source names at least one notice the inventory holds.
    """
    if inventory.get("schema") != SCHEMA:
        raise ValueError("invalid notice inventory schema")
    for key, section in inventory["notices"].items():
        text = section.get("text")
        if not isinstance(text, str) or digest(text.encode("utf-8")) != key or not section["origins"]:
            raise ValueError(f"notice text differs from its recorded identity: {key}")
    for package in [*inventory["crates"], *inventory["native_sources"]]:
        if not package["notices"] or any(key not in inventory["notices"] for key in package["notices"]):
            raise ValueError(f"missing notice for {package['name']}")
    return inventory


def write_inventory(output: Path, inventory: dict, *, rendered: bool) -> None:
    """Write complete recipient evidence."""
    output.mkdir(parents=True, exist_ok=True)
    inventory = validate_inventory(inventory)
    write_json(output / "inventory.json", inventory)
    if rendered:
        write_text(output / "NOTICES.txt", render_notices(inventory))
        table = ("# Locked Rust inventory\n\n"
                 f"Scope: `{inventory['scope']}`. Generated by `scripts/third_party_notices.py`.\n"
                 "Includes locked build/test and target alternatives. Full evidence and notice texts\n"
                 "are in [inventory.json](inventory.json). Each app's evidence is read from its own\n"
                 "lockfile and files; `make third-party-notices` assembles the distribution.\n\n"
                 "| Package | Version | Upstream declaration |\n| --- | --- | --- |\n")
        table += "".join(f"| {p['name']} | {p['version']} | {p['license']} |\n"
                         for p in inventory["crates"])
        write_text(output / "INVENTORY.md", table)


def read_inventory(root: Path, scope: str, cache: NoticeCache | None = None) -> dict:
    """One scope's complete inventory, read from its locked archives and files."""
    owned = owner_of(root, scope)
    return compute(root, owned, lockfiles(root, scope), local_inputs(root, scope), cache)


def read_app_inventory(root: Path, directory: Path, cache: NoticeCache | None = None) -> dict:
    """One app's complete inventory wherever its directory lies, read against
    the SeedDesk checkout at `root`."""
    owned = app_owner(directory)
    locks = _owned_lockfiles(owned)
    return compute(root, owned, locks, _owned_inputs(owned, locks), cache)


def check_scope(root: Path, scope: str, cache: NoticeCache | None = None) -> dict:
    """Read one scope's complete evidence; refuses what cannot be read whole."""
    return read_inventory(root, scope, cache)


def check(root: Path, scope: str | None = None) -> None:
    cache = NoticeCache(root)
    for owner in scopes(root) if scope is None else (scope,):
        check_scope(root, owner, cache)


def check_app(root: Path, scope: str) -> None:
    if application_named_by(scope) is None:
        raise ValueError(f"not an application notice scope: {scope}")
    cache = NoticeCache(root)
    check_scope(root, scope, cache)
    _check_shared(root, cache)


def check_app_directory(root: Path, directory: Path) -> None:
    """Check one app's evidence wherever its directory lies, and that of the
    shared app crates of the SeedDesk checkout at `root` it builds against."""
    cache = NoticeCache(root)
    read_app_inventory(root, directory, cache)
    _check_shared(root, cache)


def _check_shared(root: Path, cache: NoticeCache) -> None:
    # Shared asset evidence is owned under crates/apps/. Changes there already
    # select every app gate, including crates without independent lockfiles.
    for manifest in sorted(root.glob("crates/apps/*/Cargo.toml")):
        check_scope(root, manifest.parent.relative_to(root).as_posix(), cache)


def aggregate(root: Path, output: Path) -> None:
    owners = scopes(root, repositories=False)
    if any(output.resolve() == (root / scope / "third-party").resolve() for scope in owners):
        raise ValueError("distribution output must not overwrite an owner's own third-party files")
    result = {"schema": SCHEMA, "scope": "distribution", "inputs": {},
              "crates": [], "native_sources": [], "notices": {}}
    crates: dict[tuple[str, str, str], dict] = {}
    cache = NoticeCache(root)
    for scope in owners:
        inventory = check_scope(root, scope, cache)
        # Each scope records its paths relative to its own directory; the
        # distribution names them from the checkout again.
        owned = owner_of(root, scope)
        inputs = local_inputs(root, scope)
        relative = _local_notices(owned, inputs)
        repository = _local_notices(owned, inputs, located=lambda path: _located(scope, path))
        renamed = {before: after for key, section in relative.items()
                   for before, after in zip(section["origins"], repository[key]["origins"])}
        result["inputs"].update({_located(scope, path): value for path, value in inventory["inputs"].items()})
        result["native_sources"].extend(inventory["native_sources"])
        for package in inventory["crates"]:
            package = {**package, "lockfiles": [_located(scope, path) for path in package["lockfiles"]]}
            key = (package["name"], package["version"], package["sha256"])
            if key not in crates:
                crates[key] = dict(package)
            else:
                previous = crates[key]
                for field in ("license", "repository", "authors", "url"):
                    if previous[field] != package[field]:
                        raise ValueError(f"conflicting archive {field} for {key[0]} {key[1]}")
                for field in ("lockfiles", "notices"):
                    previous[field] = sorted(set(previous[field]) | set(package[field]))
        for key, section in inventory["notices"].items():
            section = {**section, "origins": sorted(renamed.get(origin, origin) for origin in section["origins"])}
            if key not in result["notices"]:
                result["notices"][key] = dict(section)
            else:
                previous = result["notices"][key]
                previous["origins"] = sorted(set(previous["origins"]) | set(section["origins"]))
    result["inputs"] = dict(sorted(result["inputs"].items()))
    result["crates"] = [crates[key] for key in sorted(crates)]
    result["notices"] = dict(sorted(result["notices"].items()))
    write_inventory(output, result, rendered=True)


def main() -> None:
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("command", choices=("check", "aggregate", "export"))
    parser.add_argument("--root", type=Path, default=ROOT)
    parser.add_argument("--scope", help="'.', apps/<id>, or crates/apps/<id>; default: all scopes")
    parser.add_argument("--app-directory", type=Path,
                        help="one app's own evidence, wherever its directory lies, read against "
                             "the SeedDesk checkout at --root")
    parser.add_argument("--output", type=Path, help="recipient output directory; required for export")
    parser.add_argument("--dependencies", type=Path,
                        help="export: also write every file the evidence was read from, one per "
                             "line, for a build to watch: relative to the owner's directory where "
                             "the file lies inside it, otherwise absolute")
    args = parser.parse_args()
    if args.app_directory is not None and (args.command not in ("check", "export") or args.scope is not None):
        parser.error("--app-directory belongs to check or export, without --scope")
    if args.dependencies is not None and args.command != "export":
        parser.error("--dependencies belongs to export")
    try:
        if args.command == "export":
            if args.output is None:
                parser.error("export requires --output")
            owner = app_owner(args.app_directory) if args.app_directory else owner_of(args.root, args.scope or ".")
            if args.output.resolve() == (owner.directory / "third-party").resolve():
                raise ValueError("recipient output must not overwrite an owner's own third-party files")
            if args.app_directory:
                inventory = read_app_inventory(args.root, args.app_directory)
            else:
                inventory = read_inventory(args.root, args.scope or ".")
            write_inventory(args.output, inventory, rendered=True)
            if args.dependencies is not None:
                # Relative to the owner's directory, where the build watching
                # them runs: a build that compiles the checkout under another
                # name (a relocated checked-test build) must watch them under
                # that name, never under the checkout's own.
                directory = owner.directory.resolve()
                script = Path(__file__).resolve()
                read = sorted({*inventory["inputs"],
                               str(script.relative_to(directory)) if script.is_relative_to(directory) else str(script)})
                write_text(args.dependencies, "".join(f"{path}\n" for path in read))
        elif args.command == "aggregate":
            if args.scope is not None:
                parser.error("aggregate assembles all scopes; do not pass --scope")
            aggregate(args.root, args.output or args.root / ".artifacts/third-party")
        elif args.app_directory is not None:
            check_app_directory(args.root, args.app_directory)
        elif args.scope and application_named_by(args.scope) is not None:
            check_app(args.root, args.scope)
        else:
            check(args.root, args.scope)
    except (OSError, ValueError, KeyError, TypeError) as error:
        parser.exit(1, f"Third-party notices: {error}\n")


if __name__ == "__main__":
    main()
