#!/usr/bin/env python3
"""Build one disposable, configuration-free view of Cargo's shared cache.

The acceptance sandbox exposes the invoking account's ordinary Cargo cache
read-only. Cargo can consume existing index records, crate archives, and source
trees from that cache, but it still needs somewhere writable to fetch a missing
record or archive and to unpack an archive no earlier build happened to use.
This helper gives each already-isolated private Cargo home real registry
directories. Existing files and extracted packages remain cheap read-only
symlinks, while missing entries can be written beside them in the disposable
directory.

Only Cargo's cache namespaces cross into the view. Configuration, credentials,
aliases, and installed commands remain absent.

What one invocation had to fetch is kept for the next. The shared cache is the
invoking account's and is only read here, so a crate it lacks was fetched from
crates.io into a view that was then deleted — once per invocation, which made
every Cargo command of a gate, and every repetition of a check the gate
qualifies, depend on crates.io being reachable long after the attempt's
dependency precheck had passed. After a successful run the wrapper keeps the
archives it fetched, each only once its bytes match the checksum its lockfile
records, together with the index records Cargo refreshed; every later view
links those beside the shared entries, so Cargo finds what it needs and does
not reach the network again.

Every archive kept is also published to the account's shared crate archive
store (`crate_archive_store.py`), and a view copies from that store, checked
against the lockfile's checksum, what neither the account's cache nor the
checkout's kept cache holds yet. A crate is then downloaded once per account
rather than once per checkout. The store is an optimisation: when it is
missing, as before SeedDesk binds it into a sandbox, nothing changes.

The account's cache is not SeedDesk's: the account's own Cargo, which no
sandbox's Cargo shares a lock with, may unpack into it or remove from it at
any moment, and its automatic garbage collection removes unpacked sources and
archives its own commands have not used for a while, which is exactly what
the builds reading them through a view never record. A link whose entry is
gone is worse than no link: Cargo finds no finished unpacking behind it, tries
to unpack the archive where the link stands and fails with "File exists".
`run_command` therefore drops such links before Cargo starts, and when Cargo
fails after removing a package its lockfile names, drops them again and runs
the command once more, so Cargo unpacks or fetches that package into the view
itself.
"""

from __future__ import annotations

import filecmp
import hashlib
import os
from pathlib import Path
import shutil
import signal
import subprocess
import sys
import tempfile
import tomllib

# An isolated interpreter does not put this directory on the import path.
SCRIPTS = Path(__file__).resolve().parent
if str(SCRIPTS) not in sys.path:
    sys.path.insert(0, str(SCRIPTS))
import crate_archive_store  # noqa: E402
import shared_build_cache  # noqa: E402

#: A crate archive or an index record larger than this is not kept.
MAX_KEPT_FILE_BYTES = 128 * 1024 * 1024

#: How many more times one command runs after the account's Cargo cache
#: removed packages it reads while it ran. Each further run drops what was
#: removed, so it needs the cache to remove another of them during that run.
MAX_VANISHED_RERUNS = 2


class CacheViewError(RuntimeError):
    """The requested private Cargo home is not a safe empty destination."""


def _real_directory(path: Path) -> bool:
    return path.is_dir() and not path.is_symlink()


def _real_file(path: Path) -> bool:
    return path.is_file() and not path.is_symlink()


def _link(source: Path, destination: Path, *, directory: bool) -> None:
    if destination.exists() or destination.is_symlink():
        raise CacheViewError(
            f"the private Cargo cache entry already exists: {destination}"
        )
    os.symlink(source, destination, target_is_directory=directory)


def _mirror_files(source: Path, destination: Path) -> None:
    """Make real directories and link only regular files from one cache tree."""

    destination.mkdir(mode=0o700)
    for entry in sorted(source.iterdir()):
        target = destination / entry.name
        if _real_directory(entry):
            _mirror_files(entry, target)
        elif _real_file(entry):
            _link(entry, target, directory=False)


def prepare_private_cargo_home(
    shared: Path,
    private: Path,
    kept: Path | None = None,
    lockfiles: list[Path] | None = None,
    store_root: Path | None = None,
    offline_marker: Path | None = None,
) -> None:
    """Expose cache bytes in ``shared`` through the writable ``private`` home.

    ``kept`` is what earlier invocations fetched and kept; see
    :func:`keep_fetched`. Archives ``lockfiles`` name that neither holds are
    first copied into ``kept`` from the shared crate archive store below
    ``store_root``, or the account's own. When ``offline_marker`` is supplied
    and every locked crate archive plus sparse index record is already present
    locally in ``private``, the marker file is written atomically so the caller
    can pass ``--offline`` and avoid crates.io index roundtrips.
    """

    if not _real_directory(private):
        raise CacheViewError(
            f"the private Cargo home is not a real directory: {private}"
        )
    if any(private.iterdir()):
        raise CacheViewError(f"the private Cargo home is not empty: {private}")

    shared_registry = shared / "registry"
    if _real_directory(shared_registry):
        private_registry = private / "registry"
        private_registry.mkdir(mode=0o700)

        # Existing index and archive files are immutable inputs, but their
        # directory structure stays private so Cargo can fetch a cache miss.
        # Lockfile checksums authenticate any archive Cargo adds here.
        for name in ("cache", "index"):
            source = shared_registry / name
            if _real_directory(source):
                _mirror_files(source, private_registry / name)

        shared_sources = shared_registry / "src"
        if _real_directory(shared_sources):
            private_sources = private_registry / "src"
            private_sources.mkdir(mode=0o700)
            for shared_index in sorted(shared_sources.iterdir()):
                if not _real_directory(shared_index):
                    continue
                private_index = private_sources / shared_index.name
                private_index.mkdir(mode=0o700)
                for package in sorted(shared_index.iterdir()):
                    if _real_directory(package):
                        _link(package, private_index / package.name, directory=True)

    shared_git = shared / "git"
    if _real_directory(shared_git):
        _link(shared_git, private / "git", directory=True)

    for name in (".package-cache", ".package-cache-mutate"):
        source = shared / name
        if _real_file(source):
            _link(source, private / name, directory=False)

    if kept is not None:
        if lockfiles:
            seed_kept_from_store(shared, kept, lockfiles, store_root)
        _overlay_kept(kept, private)

    if lockfiles:
        _unlink_stale_index_links(private, lockfiles)

    if offline_marker is not None and lockfiles and _is_offline_ready(private, lockfiles):
        _write_marker(offline_marker)


def _registry_index_names(*caches: Path) -> list[str]:
    """The registry cache directories Cargo already uses, kept ones first."""

    names: list[str] = []
    for cache in caches:
        if _real_directory(cache):
            for entry in sorted(cache.iterdir()):
                if _real_directory(entry) and entry.name.startswith("index.crates.io-"):
                    names.append(entry.name)
    return list(dict.fromkeys(names))


def _open_store(store_root: Path | None):
    try:
        return crate_archive_store.open_cache(store_root)
    except shared_build_cache.Unavailable:
        return None  # Expected wherever SeedDesk has not bound the store.
    except (OSError, RuntimeError) as error:
        print(f"The shared crate archive store is unavailable: {error}", file=sys.stderr)
        return None


def seed_kept_from_store(
    shared: Path, kept: Path, lockfiles: list[Path], store_root: Path | None = None
) -> list[str]:
    """Copy into ``kept`` each locked crates.io archive only the store holds.

    Each copy is hashed against the checksum its lockfile records; a missing
    or damaged entry is simply left for Cargo to fetch. Answers the kept
    paths written.
    """

    archives = _locked_archives(lockfiles, crates_io_only=True)
    if not archives:
        return []
    indexes = _registry_index_names(kept / "registry/cache", shared / "registry/cache")
    if not indexes:
        return []  # Nothing says where this Cargo looks for archives.
    present = {
        entry.name
        for cache in (kept / "registry/cache", shared / "registry/cache")
        if _real_directory(cache)
        for index in cache.iterdir()
        if _real_directory(index)
        for entry in index.iterdir()
    }
    missing = {name: checksum for name, checksum in archives.items() if name not in present}
    if not missing:
        return []
    store = _open_store(store_root)
    if store is None:
        return []
    written: list[str] = []
    index = kept / "registry/cache" / indexes[0]
    for name, checksum in sorted(missing.items()):
        target = index / name
        target.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
        if store.restore(checksum, target):
            written.append(os.fspath(target.relative_to(kept)))
    return written


def publish_to_store(
    kept: Path, lockfiles: list[Path], store_root: Path | None = None
) -> int:
    """Publish every kept archive a lockfile authenticates to the store."""

    archives = _locked_archives(lockfiles, crates_io_only=True)
    cache = kept / "registry/cache"
    if not archives or not _real_directory(cache):
        return 0
    store = _open_store(store_root)
    if store is None:
        return 0
    published = 0
    for index in sorted(cache.iterdir()):
        if not _real_directory(index):
            continue
        for archive in sorted(index.iterdir()):
            checksum = archives.get(archive.name)
            if checksum is not None and _bounded_regular(archive):
                # The store hashes the bytes it copies and keeps nothing else.
                store.publish(checksum, archive)
                published += 1
    return published


def _overlay_kept(kept: Path, private: Path) -> None:
    """Link what earlier invocations fetched, ahead of the shared entries.

    A kept index record replaces the shared one it stands beside: Cargo only
    wrote it because the shared record was missing or too old for the
    lockfile, and linking the old one again would send the next invocation
    back to the network for the same answer.
    """

    kept_registry = kept / "registry"
    if not _real_directory(kept_registry):
        return
    private_registry = private / "registry"
    if not private_registry.exists():
        private_registry.mkdir(mode=0o700)
    # An archive is never written again once it is whole, so it is linked like
    # a shared one. An index record is one Cargo may rewrite where it stands,
    # so each view gets a copy of its own and no two views ever write through
    # the same kept file.
    for name, copy in (("cache", False), ("index", True)):
        source = kept_registry / name
        if _real_directory(source):
            _overlay_files(source, private_registry / name, copy=copy)


def _overlay_files(source: Path, destination: Path, *, copy: bool) -> None:
    if not destination.exists():
        destination.mkdir(mode=0o700)
    elif not _real_directory(destination):
        return
    for entry in sorted(source.iterdir()):
        target = destination / entry.name
        if _real_directory(entry):
            _overlay_files(entry, target, copy=copy)
        elif _real_file(entry) and not entry.name.startswith("."):
            if target.is_symlink():
                target.unlink()
            elif target.exists():
                continue
            if copy:
                shutil.copyfile(entry, target)
            else:
                os.symlink(entry, target)


#: The registries crates.io is named by in a lockfile.
CRATES_IO = (
    "registry+https://github.com/rust-lang/crates.io-index",
    "sparse+https://index.crates.io/",
)


def _locked_archives(lockfiles: list[Path], *, crates_io_only: bool = False) -> dict[str, str]:
    """Every registry archive the lockfiles name, with the checksum they record.

    The shared store keeps only crates.io's: another registry may reuse a name.
    """

    archives: dict[str, str] = {}
    for lockfile in lockfiles:
        try:
            document = tomllib.loads(lockfile.read_text(encoding="utf-8"))
        except (OSError, UnicodeDecodeError, tomllib.TOMLDecodeError):
            continue
        for package in document.get("package", []):
            if not isinstance(package, dict):
                continue
            name = package.get("name")
            version = package.get("version")
            checksum = package.get("checksum")
            source = package.get("source")
            if (
                isinstance(name, str)
                and isinstance(version, str)
                and isinstance(checksum, str)
                and isinstance(source, str)
                and source.startswith(("registry+", "sparse+"))
                and (not crates_io_only or source in CRATES_IO)
            ):
                archives[f"{name}-{version}.crate"] = checksum
    return archives


def _bounded_regular(path: Path) -> bool:
    try:
        information = path.lstat()
    except OSError:
        return False
    return (
        path.is_file()
        and not path.is_symlink()
        and information.st_size <= MAX_KEPT_FILE_BYTES
    )


def _sha256(path: Path) -> str:
    with path.open("rb") as stream:
        return hashlib.file_digest(stream, "sha256").hexdigest()


def _keep(source: Path, target: Path) -> bool:
    """Put one file in the kept cache whole or not at all.

    Answers whether anything was written: a file the cache already holds
    byte for byte is left exactly as it is.
    """

    if _real_file(target) and filecmp.cmp(source, target, shallow=False):
        return False
    target.parent.mkdir(mode=0o700, parents=True, exist_ok=True)
    descriptor, temporary = tempfile.mkstemp(
        prefix=f".{target.name}.", dir=target.parent
    )
    try:
        with os.fdopen(descriptor, "wb") as output, source.open("rb") as stream:
            while chunk := stream.read(1024 * 1024):
                output.write(chunk)
        os.replace(temporary, target)
        return True
    except BaseException:
        try:
            os.unlink(temporary)
        except OSError:
            pass
        raise


def keep_fetched(private: Path, kept: Path, lockfiles: list[Path]) -> list[str]:
    """Keep what a successful run fetched into ``private`` for later views.

    Only real files are kept: a link still points at the shared cache, which
    already has that entry. An archive is kept only when its bytes match the
    checksum a lockfile records for it, so an interrupted or unexpected
    download never becomes something a later build trusts. Index records
    carry no checksum of their own; Cargo validates them when it reads them,
    and the lockfile's checksums still govern every archive they lead to.
    """

    kept_names: list[str] = []
    registry = private / "registry"
    if not _real_directory(registry):
        return kept_names
    archives = _locked_archives(lockfiles)
    cache = registry / "cache"
    if _real_directory(cache) and archives:
        for index in sorted(cache.iterdir()):
            if not _real_directory(index):
                continue
            for archive in sorted(index.iterdir()):
                expected = archives.get(archive.name)
                if expected is None or not _bounded_regular(archive):
                    continue
                if _sha256(archive) != expected:
                    continue
                relative = archive.relative_to(private)
                if _keep(archive, kept / relative):
                    kept_names.append(os.fspath(relative))
    index_root = registry / "index"
    if _real_directory(index_root):
        for record in sorted(index_root.rglob("*")):
            # Dot-named files are Cargo's own bookkeeping and this helper's
            # unfinished copies, never an index record.
            if record.name.startswith(".") or not _bounded_regular(record):
                continue
            relative = record.relative_to(private)
            if _keep(record, kept / relative):
                kept_names.append(os.fspath(relative))
    return kept_names


def _sparse_index_relpath(name: str) -> Path:
    lower = name.lower()
    if len(lower) == 1:
        return Path("1") / lower
    if len(lower) == 2:
        return Path("2") / lower
    if len(lower) == 3:
        return Path("3") / lower[0] / lower
    return Path(lower[:2]) / lower[2:4] / lower


def _write_marker(target: Path) -> None:
    descriptor, temporary = tempfile.mkstemp(
        prefix=f".{target.name}.", dir=target.parent
    )
    try:
        with os.fdopen(descriptor, "wb") as output:
            output.write(b"1\n")
        os.replace(temporary, target)
    except BaseException:
        try:
            os.unlink(temporary)
        except OSError:
            pass
        raise


def _unlink_stale_index_links(private: Path, lockfiles: list[Path]) -> None:
    """Drop read-only symlinks to shared sparse index records that lack a
    locked crates.io checksum.

    Cargo rewrites existing sparse index cache files in place rather than
    unlinking them first; when the target is a symlink into the read-only
    shared cache, updating an upgraded crate fails with EROFS, leaves the
    stale record on disk (breaking nested ``--offline`` Cargo builds such as
    ``task-manager``'s recorder), and prevents ``keep_fetched`` from keeping
    the refreshed record. Removing only stale symlinks lets Cargo write a
    fresh private file for upgraded crates while leaving current entries linked.
    """

    by_crate: dict[str, set[bytes]] = {}
    for lockfile in lockfiles:
        if not lockfile.is_file():
            continue
        try:
            document = tomllib.loads(lockfile.read_text(encoding="utf-8"))
        except (OSError, UnicodeDecodeError, tomllib.TOMLDecodeError):
            continue
        for package in document.get("package", []):
            if not isinstance(package, dict):
                continue
            source = package.get("source")
            name = package.get("name")
            checksum = package.get("checksum")
            if (
                isinstance(source, str)
                and source in CRATES_IO
                and isinstance(name, str)
                and isinstance(checksum, str)
            ):
                by_crate.setdefault(name.lower(), set()).add(
                    f'"cksum":"{checksum}"'.encode("ascii")
                )
    if not by_crate:
        return
    index_root = private / "registry/index"
    if not _real_directory(index_root):
        return
    indexes = [
        name for name in _registry_index_names(index_root)
        if _real_directory(index_root / name / ".cache")
    ]
    for name, needles in by_crate.items():
        rel = _sparse_index_relpath(name)
        for idx in indexes:
            entry = index_root / idx / ".cache" / rel
            if not entry.is_symlink():
                continue
            try:
                raw = entry.read_bytes() if entry.is_file() else None
            except OSError:
                raw = None
            if raw is None or any(needle not in raw for needle in needles):
                try:
                    entry.unlink()
                except OSError:
                    pass


def _is_offline_ready(private: Path, lockfiles: list[Path]) -> bool:
    """Return True only when every locked external crate's archive and sparse
    index record (matching its lockfile checksum) are already present locally."""
    external: list[tuple[str, str, str]] = []
    parsed_any = False
    for lockfile in lockfiles:
        if not lockfile.is_file():
            return False
        try:
            document = tomllib.loads(lockfile.read_text(encoding="utf-8"))
        except (OSError, UnicodeDecodeError, tomllib.TOMLDecodeError):
            return False
        parsed_any = True
        for package in document.get("package", []):
            if not isinstance(package, dict):
                continue
            source = package.get("source")
            if source is None:
                continue
            if not isinstance(source, str) or source not in CRATES_IO:
                return False
            name = package.get("name")
            version = package.get("version")
            checksum = package.get("checksum")
            if not (isinstance(name, str) and isinstance(version, str) and isinstance(checksum, str)):
                return False
            external.append((name, version, checksum))
    if not parsed_any:
        return False
    if not external:
        return True
    cache_root = private / "registry/cache"
    index_root = private / "registry/index"
    indexes = [
        name for name in _registry_index_names(cache_root)
        if _real_directory(index_root / name / ".cache")
    ]
    if not indexes:
        return False
    index_bytes: dict[tuple[str, str], bytes | None] = {}
    for name, version, checksum in external:
        archive_name = f"{name}-{version}.crate"
        rel = _sparse_index_relpath(name)
        needle = f'"cksum":"{checksum}"'.encode("ascii")
        found = False
        for idx in indexes:
            if not (cache_root / idx / archive_name).exists():
                continue
            key = (idx, name.lower())
            if key not in index_bytes:
                entry = index_root / idx / ".cache" / rel
                try:
                    index_bytes[key] = entry.read_bytes() if entry.is_file() else None
                except OSError:
                    index_bytes[key] = None
            raw = index_bytes[key]
            if raw is not None and needle in raw:
                found = True
                break
        if not found:
            return False
    return True


def vanished_links(private: Path) -> list[Path]:
    """The view's links to unpacked packages and archives that are gone.

    Only the per-registry directories of ``registry/src`` and
    ``registry/cache`` are read: those are where the view links one entry of
    the shared cache each, and where Cargo writes an entry of its own when
    none stands in the way.
    """

    found: list[Path] = []
    for namespace in ("src", "cache"):
        root = private / "registry" / namespace
        if not _real_directory(root):
            continue
        for index in sorted(root.iterdir()):
            if not _real_directory(index):
                continue
            for entry in sorted(index.iterdir()):
                if entry.is_symlink() and not entry.exists():
                    found.append(entry)
    return found


def _drop(links: list[Path]) -> None:
    for link in links:
        try:
            link.unlink()
        except FileNotFoundError:
            pass


def _locked_package(entry: Path, archives: dict[str, str]) -> bool:
    """Whether ``entry``, an unpacked package or an archive, is locked."""

    return entry.name in archives or f"{entry.name}.crate" in archives


def _run_once(command: list[str]) -> tuple[int, bool]:
    """Run ``command`` with every descriptor inherited; answer its status and
    whether it was ended by a signal, its own or one this process passed on.

    Cargo reads its home through an inherited descriptor and the wrapper's
    leases are descriptors too, so nothing is closed for the child.
    """

    child = subprocess.Popen(command, close_fds=False)
    signalled = False

    def forward(number: int, _frame: object) -> None:
        nonlocal signalled
        signalled = True
        try:
            child.send_signal(number)
        except ProcessLookupError:
            pass

    handled = (signal.SIGHUP, signal.SIGINT, signal.SIGTERM)
    previous = {number: signal.signal(number, forward) for number in handled}
    try:
        status = child.wait()
    finally:
        for number, handler in previous.items():
            signal.signal(number, handler)
    if status < 0:
        return 128 - status, True
    return status, signalled


def run_command(private: Path, lockfiles: list[Path], command: list[str]) -> int:
    """Run Cargo's ``command`` against the view ``private``, again when the
    account's cache removed a package it reads while it ran.

    Links whose entries are already gone are dropped before the first run. A
    further run happens only after a failure that left a link to an entry the
    lockfiles name dangling: no other failure is ever run again, and neither is
    one a signal ended.
    """

    _drop(vanished_links(private))
    archives = _locked_archives(lockfiles)
    reruns = 0
    while True:
        status, signalled = _run_once(command)
        if status == 0 or signalled or reruns >= MAX_VANISHED_RERUNS:
            return status
        vanished = vanished_links(private)
        used = sorted(entry.name for entry in vanished if _locked_package(entry, archives))
        if not used:
            return status
        print(
            "The account's Cargo cache removed what this build reads while it "
            f"ran ({', '.join(used)}); running it again so Cargo unpacks or "
            "fetches that into this build's own cache.",
            file=sys.stderr,
            flush=True,
        )
        _drop(vanished)
        reruns += 1


USAGE = (
    "usage: cargo_cache_view.py [--offline-marker PATH] SHARED_CARGO_HOME PRIVATE_CARGO_HOME [KEPT_CACHE [LOCKFILE...]]\n"
    "       cargo_cache_view.py --keep PRIVATE_CARGO_HOME KEPT_CACHE LOCKFILE...\n"
    "       cargo_cache_view.py --run PRIVATE_CARGO_HOME LOCKFILE -- COMMAND..."
)


def main(arguments: list[str]) -> int:
    if arguments[:1] == ["--run"]:
        if len(arguments) < 5 or arguments[3] != "--":
            print(USAGE, file=sys.stderr)
            return 2
        return run_command(Path(arguments[1]), [Path(arguments[2])], arguments[4:])
    if arguments[:1] == ["--keep"]:
        if len(arguments) < 4:
            print(USAGE, file=sys.stderr)
            return 2
        lockfiles = [Path(lockfile) for lockfile in arguments[3:]]
        try:
            keep_fetched(Path(arguments[1]), Path(arguments[2]), lockfiles)
            publish_to_store(Path(arguments[2]), lockfiles)
        except OSError as error:
            # Keeping is an optimisation for the next invocation. A build
            # that succeeded has succeeded whether or not its downloads could
            # be kept.
            print(
                f"What this Cargo run fetched could not be kept: {error}",
                file=sys.stderr,
            )
        return 0
    offline_marker: Path | None = None
    if arguments[:1] == ["--offline-marker"]:
        if len(arguments) < 4:
            print(USAGE, file=sys.stderr)
            return 2
        offline_marker = Path(arguments[1])
        arguments = arguments[2:]
    if len(arguments) < 2:
        print(USAGE, file=sys.stderr)
        return 2
    try:
        prepare_private_cargo_home(
            Path(arguments[0]),
            Path(arguments[1]),
            Path(arguments[2]) if len(arguments) >= 3 else None,
            [Path(lockfile) for lockfile in arguments[3:]],
            offline_marker=offline_marker,
        )
    except (CacheViewError, OSError) as error:
        print(
            f"The private Cargo cache view could not be prepared: {error}",
            file=sys.stderr,
        )
        return 1
    return 0


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
