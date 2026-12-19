#!/usr/bin/env python3
"""Checked-test builds kept for every checkout, beside the runtime components.

    checked_test_store.py status [--events COUNT]
    checked_test_store.py collect

`scripts/test_job_rust.py build` compiles one selection's release test
executables. When another checkout — a chat, the merge manager, the canonical
checkout, the flake hunt — already compiled exactly the same inputs, the
build takes the outputs from here instead of compiling them again.
`scripts/checked_test_reuse.py` decides what "the same inputs" means and makes
an entry's outputs fit the checkout that takes them; this module is only the
store: its entries, their leases, publication, the lease a compilation holds
for whoever waits on it, collection and the bounded record of what happened.

The entries live in the runtime component store's directory
(`SEEDDESK_COMPONENT_STORE`, `scripts/component_store.py`), in a namespace of
their own:

    checked-tests/
        entries/<recipe>-<inputs>/  one complete entry
            entry.json              what it was built from and what it holds
            <n>                     output n, in its checkout-neutral form
        objects/<sha256>            a link to every distinct output kept
        incoming/<random>/          an entry one publisher is assembling
        retired/<random>/           an entry the collector is removing
        producers/<key>.lock        one compilation others may wait for
        collect.lock                the collector's own lock
        events.jsonl                optional bounded diagnostic events

This event ring is never authoritative scheduler history or pass evidence. It
may rotate or omit a large diagnostic; artifact records and verification remain
complete and independent of it.

It therefore reaches exactly the sandboxes the component store reaches, with
the same rights: a gate's, the merge manager's and a `make vm-build`'s
writable, an agent's read-only. The job runner hands the store to build jobs
alone and the test runners remove it from every test, so no test can plant an
entry. An entry is an output, never a proof: it attests no commit, and the job
that takes it still runs and passes or fails exactly as its gate decides. A
missing store is an empty store, so deleting it is always safe.

Publication assembles an entry in `incoming/` and renames the whole directory
into `entries/`, so an entry is complete or absent: a reader never sees half of
one. Whatever cannot be read, does not validate or does not match its digest
is a miss, and the job compiles. Every reader holds a shared lock on the
entry's directory while it reads, and the collector retires only an entry it
can lock exclusively without waiting, least recently used first. Automatic
retention uses `BUDGET_BYTES` as a target and keeps the newest complete entry
even above it; explicit collection budgets remain strict. An entry being
restored is never removed under its reader.

Entries share the bytes of identical outputs: one build's test executables
are often another's -- the harness of a crate neither changed, every harness
of a build whose only change was elsewhere -- and the root package's
all-features build alone keeps about one and a half gigabytes. A publication
links an output whose content `objects/` already names instead of writing it
again, and the budget counts every file once however many entries hold it.
Retiring an entry removes only its own links, so an output another entry
holds stays; the collector then drops the `objects/` link of every output no
entry holds any more. A reader checks every output against its entry's
digest as before, so an output that changed under its links is a miss for
every entry holding it, never another build's bytes.

A producer holds `producers/<key>.lock` exclusively for as long as it compiles
and publishes, with its acquisition context in the file. A checkout that needs
outputs of the same key waits for that lease rather than compiling the same
thing beside it, and then looks again. The kernel ends the lease when its
holder dies, so an interrupted producer leaves nothing anyone waits on, and its
abandoned publication is collected later. The entries are a namespace of the
runtime component store and use that store's lock purposes.
"""

from __future__ import annotations

import argparse
from collections.abc import Iterable, Iterator, Mapping
from contextlib import contextmanager, suppress
from dataclasses import dataclass
import errno
import hashlib
import json
import os
from pathlib import Path, PurePosixPath
import re
import secrets
import stat
import sys
import time

SCRIPTS = Path(__file__).resolve().parent
if os.fspath(SCRIPTS) not in sys.path:
    sys.path.insert(0, os.fspath(SCRIPTS))
import component_store  # noqa: E402
from component_store import (  # noqa: E402
    StoreError, _allocated, _open_directory, _owned_directory, _remove_tree, _same,
)
from lock_context import (  # noqa: E402
    LockMode, LockPurpose, acquire_flock, describe_context, held_flock, publish_exclusive_context, read_context,
    release_flock,
)

NAMESPACE = "checked-tests"
ENTRIES = "entries"
OBJECTS = "objects"
INCOMING = "incoming"
RETIRED = "retired"
PRODUCERS = "producers"
#: For each build's output key that an entry was kept or taken for on this machine, that entry's name;
#: a collection removes the notes whose entry is gone (`_collect_kept_keys`).
KEPT_KEYS = "kept-keys"
COLLECT_LOCK = "collect.lock"
RECORD = "entry.json"
EVENTS = "events.jsonl"
OLDER_EVENTS = "events.1.jsonl"
SCHEMA = 1

#: Total entry budget before LRU eviction: a full root/desktop/Mutator/shared-crate/app test set is
#: ~1.5 GiB, so 16 GiB keeps several recent versions.
BUDGET_BYTES = 16 * 1024 ** 3
#: How long a publication may stand unlocked in `incoming/` before the
#: collector takes it for abandoned.
ABANDONED_PUBLICATION_SECONDS = 3600
#: How long an unheld producer lock file stays before the collector removes it.
STALE_PRODUCER_SECONDS = 24 * 3600
#: The events file is rotated once it is larger than this; one older file is kept.
MAX_EVENTS_BYTES = 2 * 1024 ** 2
MAX_EVENT_BYTES = 2048
READ_BLOCK_BYTES = 1024 * 1024

HEX = re.compile(r"[0-9a-f]{64}\Z")
ENTRY_NAME = re.compile(r"([0-9a-f]{64})-([0-9a-f]{64})\Z")
LABEL = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]{0,127}\Z")
OUTCOMES = frozenset({"restored", "compiled", "waited", "restore-missed", "ineligible", "unkept"})


def _names(directory: Path) -> list[str]:
    """Enumerate the namespace with resource admission, never a count cutoff."""
    return component_store._names(directory)


class Miss(RuntimeError):
    """Why the store holds no usable entry."""


def from_environment(environment: Mapping[str, str] | None = None, *, read_only: bool = False) -> Path | None:
    """The namespace inside the store `SEEDDESK_COMPONENT_STORE` names, or None;
    with `read_only`, inside the one `SEEDDESK_COMPONENT_STORE_READ_ONLY` names,
    from which a build may restore but never keep."""

    variable = component_store.READ_ONLY_STORE_ENVIRONMENT if read_only else component_store.STORE_ENVIRONMENT
    try:
        store = component_store.from_environment(environment, variable=variable)
    except component_store.StoreError as error:
        raise StoreError(str(error)) from error
    return None if store is None else store / NAMESPACE


def entry_name(recipe: str, inputs: str) -> str:
    if not HEX.fullmatch(recipe) or not HEX.fullmatch(inputs):
        raise StoreError(f"{recipe!r}-{inputs!r} names no entry")
    return f"{recipe}-{inputs}"


def relative_path(value: object) -> str:
    """A path an entry may name: relative, normalized and inside its checkout."""

    if not isinstance(value, str) or not value or "\0" in value or "\\" in value:
        raise Miss(f"its record names an unusable path {value!r}")
    path = PurePosixPath(value)
    if path.is_absolute() or any(part in ("", ".", "..") for part in value.split("/")) \
            or path.as_posix() != value:
        raise Miss(f"its record names a path outside its checkout: {value!r}")
    return value


def located(root: Path, value: object, repositories: Mapping[str, Path] | None = None) -> Path | None:
    """Resolve checkout-relative path value; with repositories, read app-repositories/<name>/
    directly from that clone, never via root's link (shared checkouts let concurrent jobs take or
    move links). Returns None if the repository is absent from repositories.
    """

    relative = relative_path(value)
    if repositories is None:
        return root / relative
    from app_location import REPOSITORIES_DIRECTORY
    top, _, rest = relative.partition("/")
    if top != REPOSITORIES_DIRECTORY:
        return root / relative
    name, _, below = rest.partition("/")
    clone = repositories.get(name)
    if clone is None:
        return None
    return Path(clone) / below if below else Path(clone)


def validate_record(document: object, name: str) -> dict:
    """Validate an entry record for name; only store-level fields are checked here, leaving inputs
    and record template semantics to checked_test_reuse.
    """

    match = ENTRY_NAME.fullmatch(name)
    if match is None:
        raise Miss(f"{name!r} is not an entry name")
    required = {"schema", "recipe", "inputs_digest", "label", "inputs", "outputs", "directories", "record",
                "produced"}
    if not isinstance(document, dict) or not required <= set(document):
        raise Miss("its record is not an entry record")
    if document["schema"] != SCHEMA:
        raise Miss("its record has an unsupported schema")
    if (document["recipe"], document["inputs_digest"]) != match.groups():
        raise Miss("its record names another entry")
    if not isinstance(document["label"], str) or not LABEL.fullmatch(document["label"]):
        raise Miss("its record names no valid build")
    if not isinstance(document["inputs"], list) or not isinstance(document["record"], dict) \
            or not isinstance(document["produced"], dict):
        raise Miss("its record is malformed")
    outputs = document["outputs"]
    if not isinstance(outputs, list) or not outputs:
        raise Miss("its record holds no outputs")
    seen: set[str] = set()
    for output in outputs:
        if not isinstance(output, dict) or set(output) != {"path", "sha256", "size", "mode"}:
            raise Miss("its record has a malformed output")
        path = relative_path(output["path"])
        if path in seen:
            raise Miss(f"its record names {path} twice")
        seen.add(path)
        if not isinstance(output["sha256"], str) or not HEX.fullmatch(output["sha256"]):
            raise Miss(f"its record has an invalid digest for {path}")
        size, mode = output["size"], output["mode"]
        if isinstance(size, bool) or not isinstance(size, int) or size < 0:
            raise Miss(f"its record has an invalid size for {path}")
        if isinstance(mode, bool) or mode not in (0o644, 0o755):
            raise Miss(f"its record has an invalid mode for {path}")
    directories = document["directories"]
    if not isinstance(directories, list):
        raise Miss("its record has malformed directories")
    for directory in directories:
        relative_path(directory)
    return document


def _read_record(directory: int) -> bytes:
    try:
        return component_store._read_at(directory, RECORD, expansion=32)
    except component_store.Miss as error:
        raise Miss(str(error)) from error




@dataclass
class Entry:
    """One entry, leased against collection for as long as it is open."""

    name: str
    record: dict
    directory: int

    def iter_output(self, index: int) -> Iterator[bytes]:
        """Stream and hash an advertised output; exhaust it before publishing bytes. Callers must
        hold the entry lease across the full iteration and stage all outputs before replacing
        destinations.
        """
        output = self.record["outputs"][index]
        try:
            descriptor = os.open(str(index), os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW | os.O_CLOEXEC,
                                 dir_fd=self.directory)
        except OSError as error:
            raise Miss(f"its {output['path']} cannot be opened: {error}") from error
        try:
            before = os.fstat(descriptor)
            if not stat.S_ISREG(before.st_mode) or before.st_size != output["size"]:
                raise Miss(f"its {output['path']} is not the file it recorded")
            digest = hashlib.sha256()
            total = 0
            while block := os.read(descriptor, READ_BLOCK_BYTES):
                total += len(block)
                digest.update(block)
                yield block
            after = os.fstat(descriptor)
            # Another entry linking or retiring this inode moves its ctime, never
            # its bytes; the digest below judges the bytes themselves.
            if (before.st_size, before.st_mtime_ns) != (after.st_size, after.st_mtime_ns) or total != output["size"]:
                raise Miss(f"its {output['path']} changed while reading")
        except OSError as error:
            raise Miss(f"its {output['path']} cannot be read: {error}") from error
        finally:
            os.close(descriptor)
        if digest.hexdigest() != output["sha256"]:
            raise Miss(f"its {output['path']} does not match its recorded digest")

    def read(self, index: int) -> bytes:
        """Compatibility hydration, admitted by current memory headroom."""
        result = bytearray()
        try:
            component_store.admit_memory(self.record["outputs"][index]["size"])
            for block in self.iter_output(index):
                component_store.admit_memory(len(result) + len(block))
                result.extend(block)
        except StoreError as error:
            raise Miss(str(error)) from error
        return bytes(result)


def candidates(store: Path, recipe: str) -> list[str]:
    """Every entry kept for `recipe`, most recently used first."""

    if not HEX.fullmatch(recipe):
        return []
    found = []
    prefix = f"{recipe}-"
    try:
        with os.scandir(store / ENTRIES) as listing:
            for item in listing:
                if not item.name.startswith(prefix) or not ENTRY_NAME.fullmatch(item.name):
                    continue
                try:
                    found.append((item.stat(follow_symlinks=False).st_mtime, item.name))
                    if len(found) % 256 == 0:
                        component_store.admit_memory(len(found) * 512)
                except FileNotFoundError:
                    continue
    except (FileNotFoundError, NotADirectoryError):
        return []
    return [name for _used, name in sorted(found, reverse=True)]


@contextmanager
def leased(store: Path, name: str, *, touch: bool = True) -> Iterator[Entry]:
    """The entry `name`, held against collection; `Miss` when there is no
    usable one. With `touch`, its use orders it for collection."""

    if ENTRY_NAME.fullmatch(name) is None:
        raise Miss(f"{name!r} is not an entry name")
    path = store / ENTRIES / name
    try:
        descriptor = _open_directory(path)
    except (FileNotFoundError, NotADirectoryError):
        raise Miss("the store holds no such entry") from None
    except OSError as error:
        raise Miss(f"its entry cannot be opened: {error}") from error
    try:
        with held_flock(descriptor, LockMode.SHARED, purpose=LockPurpose.RUNTIME_COMPONENT_STORE_READ):
            if not _same(descriptor, path):
                raise Miss("its entry was retired while this reuse waited for it")
            if os.fstat(descriptor).st_uid != os.geteuid():
                raise Miss("its entry is not owned by this user")
            try:
                document = json.loads(_read_record(descriptor).decode("utf-8"))
            except (OSError, UnicodeDecodeError, ValueError, RecursionError) as error:
                raise Miss(f"its record cannot be read: {error}") from error
            yield Entry(name, validate_record(document, name), descriptor)
            if touch:
                try:
                    os.utime(descriptor)
                except OSError:
                    pass
    finally:
        os.close(descriptor)


class Pin:
    """Shared entry lease held by the gate during restoration so the collector skips it until
    close(). Non-blocking (collector skips un-lockable entries immediately), so like reader leases
    it publishes no acquisition record.
    """

    def __init__(self, store: Path, name: str):
        if ENTRY_NAME.fullmatch(name) is None:
            raise Miss(f"{name!r} is not an entry name")
        path = store / ENTRIES / name
        try:
            self.descriptor: int | None = _open_directory(path)
        except OSError as error:
            raise Miss(f"its entry cannot be opened: {error}") from error
        try:
            acquire_flock(self.descriptor, LockMode.SHARED, blocking=True,
                          purpose=LockPurpose.RUNTIME_COMPONENT_STORE_READ)
            if not _same(self.descriptor, path):
                raise Miss("its entry was retired")
        except BaseException:
            os.close(self.descriptor)
            self.descriptor = None
            raise
        self.name = name

    def close(self) -> None:
        if self.descriptor is not None:
            release_flock(self.descriptor)
            os.close(self.descriptor)
            self.descriptor = None




def _write_new(directory: int, name: str, data: bytes, mode: int) -> None:
    descriptor = os.open(name, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW | os.O_CLOEXEC,
                         0o600, dir_fd=directory)
    try:
        view = memoryview(data)
        while view:
            written = os.write(descriptor, view)
            view = view[written:]
        os.fchmod(descriptor, mode)
    finally:
        os.close(descriptor)


def _prepare(store: Path) -> None:
    _owned_directory(store.parent, "runtime component store", create=True)
    _owned_directory(store, "checked-test store", create=True)
    for name in (ENTRIES, OBJECTS, INCOMING):
        _owned_directory(store / name, f"checked-test {name}", create=True)


def _share_kept(store: Path, digest: str, size: int, directory: int, name: str) -> bool:
    """Link the output `objects/` keeps with `digest` into the publication
    `directory` as `name`; whether one was there to link. Best effort: an
    output that cannot be shared is written instead."""

    path = store / OBJECTS / digest
    try:
        metadata = os.lstat(path)
        if not stat.S_ISREG(metadata.st_mode) or metadata.st_size != size \
                or metadata.st_uid != os.geteuid() or metadata.st_mode & 0o222:
            return False
        os.link(path, name, dst_dir_fd=directory, follow_symlinks=False)
    except OSError:
        # Gone since: the collector dropped it while no entry held it.
        return False
    return True


def _keep_object(store: Path, digest: str, directory: int, name: str) -> None:
    """Name the output just written as `name` in `directory` in `objects/`,
    so a later publication of the same content shares it. Best effort."""

    try:
        os.link(name, store / OBJECTS / digest, src_dir_fd=directory, follow_symlinks=False)
    except OSError:
        pass


def _footprint(path: Path) -> tuple[list[tuple[tuple[int, int], int]], int]:
    """The files one entry holds, each by its inode and the bytes allocated
    to it, and the bytes of the entry's directory itself."""

    files = []
    for child in os.scandir(path):
        metadata = child.stat(follow_symlinks=False)
        files.append(((metadata.st_dev, metadata.st_ino), metadata.st_blocks * 512))
    return files, os.lstat(path).st_blocks * 512


def _collect_objects(store: Path) -> None:
    """Drop the `objects/` link of every output no entry or publication
    holds any more. A publication linking one at that moment either holds it
    already, or finds it gone and writes its output itself."""

    for name in _names(store / OBJECTS):
        path = store / OBJECTS / name
        try:
            metadata = os.lstat(path)
            if not HEX.fullmatch(name) or not stat.S_ISREG(metadata.st_mode) or metadata.st_nlink <= 1:
                path.unlink()
        except OSError:
            continue


def exists(store: Path, name: str) -> bool:

    try:
        with leased(store, name, touch=False):
            return True
    except Miss:
        return False


def publish(store: Path, name: str, record: dict, outputs: Iterable[tuple[str, object, int]]) -> str:
    _prepare(store)
    with component_store.publication_capacity(store, (ENTRIES, OBJECTS, INCOMING, RETIRED), BUDGET_BYTES, collect) as admit:
        return _publish(store, name, record, outputs, admit)


def _publish(store: Path, name: str, record: dict, outputs: Iterable[tuple[str, object, int]], admit) -> str:
    """Publish outputs (matching record['outputs'] order; record omits outputs) under name. Entries
    are immutable so an existing usable entry stays unchanged; an unreadable one is retired first
    unless held by a reader.
    """

    _prepare(store)
    try:
        with leased(store, name, touch=False):
            return "another checkout had already kept them"
    except Miss as missed:
        if (store / ENTRIES / name).exists() and not _retire(store, name):
            return f"the kept entry is unusable ({missed}) and in use"

    staging = store / INCOMING / secrets.token_hex(16)
    staging.mkdir(mode=0o700)
    descriptor = _open_directory(staging)
    try:
        # The collector removes an abandoned publication, never one whose
        # publisher still holds it.
        acquire_flock(descriptor, LockMode.EXCLUSIVE, blocking=True,
                      purpose=LockPurpose.RUNTIME_COMPONENT_STORE_PUBLISH)
        try:
            listed = []
            metadata_bytes = 0
            for index, (path, data, mode) in enumerate(outputs):
                digest, size = component_store.write_chunks(descriptor, str(index), data, 0o444, admit=admit)
                # Hash streamed data once before replacing it with an existing
                # object link. The publication remains private throughout.
                temporary = f"{index}.shared"
                if _share_kept(store, digest, size, descriptor, temporary):
                    os.replace(temporary, str(index), src_dir_fd=descriptor, dst_dir_fd=descriptor)
                else:
                    _keep_object(store, digest, descriptor, str(index))
                listed.append({"path": path, "sha256": digest, "size": size, "mode": mode})
                metadata_bytes += len(path) * 4 + 512
                if index % 256 == 0:
                    component_store.admit_memory(metadata_bytes)
            document = {**record, "schema": SCHEMA, "outputs": listed}
            try:
                validate_record(document, name)
            except Miss as error:
                raise StoreError(f"cannot keep these outputs: {error}") from error
            component_store.write_chunks(descriptor, RECORD, component_store.json_chunks(document), 0o444, admit=admit)
            os.fsync(descriptor)
            try:
                os.rename(staging, store / ENTRIES / name)
            except OSError as error:
                if error.errno in (errno.EEXIST, errno.ENOTEMPTY):
                    _remove_tree(staging)
                    return "another checkout kept them first"
                raise
        finally:
            release_flock(descriptor)
    except BaseException:
        if staging.exists():
            _remove_tree(staging)
        raise
    finally:
        os.close(descriptor)
    return f"they are kept for other checkouts as {name[65:77]}"




def producer_path(store: Path, key: str) -> Path:
    if not HEX.fullmatch(key):
        raise StoreError(f"{key!r} is not a producer key")
    return store / PRODUCERS / f"{key}.lock"


class ProducerLease:
    """Exclusive compilation lease others may wait on, held from try_acquire() until close(). Its
    file records the holder's acquisition context, an advisory note that may lag or outlive the
    lock.
    """

    def __init__(self, path: Path, descriptor: int):
        self.path = path
        self.descriptor: int | None = descriptor

    @classmethod
    def try_acquire(cls, store: Path, key: str) -> ProducerLease | None:

        path = producer_path(store, key)
        _owned_directory(store.parent, "runtime component store", create=True)
        _owned_directory(store, "checked-test store", create=True)
        _owned_directory(path.parent, "checked-test producers", create=True)
        while True:
            descriptor: int | None = os.open(path, os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW | os.O_CLOEXEC, 0o600)
            try:
                if not acquire_flock(descriptor, LockMode.EXCLUSIVE, blocking=False,
                                     purpose=LockPurpose.RUNTIME_COMPONENT_STORE_PUBLISH):
                    return None
                if _same(descriptor, path):
                    try:
                        publish_exclusive_context(descriptor, LockPurpose.RUNTIME_COMPONENT_STORE_PUBLISH)
                    except (OSError, ValueError):
                        pass
                    lease = cls(path, descriptor)
                    descriptor = None
                    return lease
                # The collector removed the file between our open and our
                # lock: that lock is on a name nobody else can find.
                release_flock(descriptor)
            finally:
                if descriptor is not None:
                    os.close(descriptor)

    def close(self) -> None:
        if self.descriptor is not None:
            try:
                os.ftruncate(self.descriptor, 0)
            except OSError:
                pass
            release_flock(self.descriptor)
            os.close(self.descriptor)
            self.descriptor = None

    def __enter__(self) -> ProducerLease:
        return self

    def __exit__(self, *_: object) -> None:
        self.close()


def producing(store: Path, key: str) -> str | None:
    """Words naming the compilation another process holds the lease of for
    `key`, or None when nobody holds it. Never waits, never takes it."""

    try:
        path = producer_path(store, key)
        descriptor = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_CLOEXEC)
    except (OSError, StoreError):
        return None
    try:
        with held_flock(descriptor, LockMode.SHARED, blocking=False,
                        purpose=LockPurpose.RUNTIME_COMPONENT_STORE_READ) as free:
            if free:
                return None
        try:
            context = read_context(path)
        except (OSError, ValueError):
            context = None
        return ("a published acquisition record says " + describe_context(context)) if context else \
            "it published no acquisition record"
    finally:
        os.close(descriptor)




def _retire(store: Path, name: str) -> bool:
    """Move one entry out of `entries/` and remove it, unless it is in use."""

    path = store / ENTRIES / name
    try:
        descriptor = _open_directory(path)
    except FileNotFoundError:
        return True
    try:
        with held_flock(descriptor, LockMode.EXCLUSIVE, blocking=False,
                        purpose=LockPurpose.RUNTIME_COMPONENT_STORE_COLLECT) as held:
            if not held:
                return False
            if not _same(descriptor, path):
                return True
            _owned_directory(store / RETIRED, "retired checked-test entries", create=True)
            destination = store / RETIRED / secrets.token_hex(16)
            os.rename(path, destination)
    finally:
        os.close(descriptor)
    _remove_tree(destination)
    return True


@dataclass
class Collection:
    kept: int = 0
    kept_bytes: int = 0
    retired: int = 0
    retired_bytes: int = 0
    in_use: int = 0
    busy: bool = False


def _collect_publication(path: Path, now: float) -> None:
    try:
        descriptor = _open_directory(path)
    except FileNotFoundError:
        return
    try:
        if now - os.fstat(descriptor).st_mtime < ABANDONED_PUBLICATION_SECONDS:
            return
        with held_flock(descriptor, LockMode.EXCLUSIVE, blocking=False,
                        purpose=LockPurpose.RUNTIME_COMPONENT_STORE_COLLECT) as held:
            if held:
                _remove_tree(path)
    finally:
        os.close(descriptor)


def _collect_kept_keys(store: Path) -> None:
    """Remove the kept-key notes whose entry is no longer in `entries/`: they name nothing, and the Worker reads every
    note whenever the store moves. A note being written (its `.partial`) and a note
    of a kept entry stay. A note written meanwhile for an entry this collection retired goes at the next one."""
    for name in _names(store / KEPT_KEYS):
        if HEX.fullmatch(name) is None:
            continue
        path = store / KEPT_KEYS / name
        try:
            entry = path.read_text(encoding="ascii").strip()
        except (OSError, UnicodeDecodeError):
            continue  # Gone meanwhile, or unreadable: left to the next collection.
        if ENTRY_NAME.fullmatch(entry) is None or not os.path.isdir(store / ENTRIES / entry):
            with suppress(FileNotFoundError):
                path.unlink()


def _collect_producer(path: Path, now: float) -> None:
    """Remove a producer lock file nobody has held for a day. It is unlinked
    while held, and a producer checks after locking that its name still names
    the file it locked."""

    try:
        descriptor = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_CLOEXEC)
    except OSError:
        return
    try:
        if now - os.fstat(descriptor).st_mtime < STALE_PRODUCER_SECONDS:
            return
        with held_flock(descriptor, LockMode.EXCLUSIVE, blocking=False,
                        purpose=LockPurpose.RUNTIME_COMPONENT_STORE_COLLECT) as held:
            if held and _same(descriptor, path):
                path.unlink()
    finally:
        os.close(descriptor)


def collect(store: Path, budget: int | None = None) -> Collection:
    """Evict LRU entries to budget (strict when explicit; automatic retention keeps the newest
    complete entry even above budget). Non-blocking—skips busy stores or held entries—and also
    cleans interrupted staging/retirements and stale producer locks.
    """

    keep_newest = budget is None
    if budget is None:
        budget = BUDGET_BYTES
    result = Collection()
    try:
        _owned_directory(store, "checked-test store", create=False)
    except FileNotFoundError:
        return result
    lock = os.open(store / COLLECT_LOCK, os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW | os.O_CLOEXEC, 0o600)
    try:
        with held_flock(lock, LockMode.EXCLUSIVE, blocking=False,
                        purpose=LockPurpose.RUNTIME_COMPONENT_STORE_COLLECT) as held:
            if not held:
                result.busy = True
                return result
            for name in _names(store / RETIRED):
                _remove_tree(store / RETIRED / name)
            now = time.time()
            for name in _names(store / INCOMING):
                _collect_publication(store / INCOMING / name, now)
            for name in _names(store / PRODUCERS):
                _collect_producer(store / PRODUCERS / name, now)
            # Every file counts once, however many entries hold it, and
            # retiring an entry frees only what no other entry holds.
            entries: list[tuple[float, str, int, list[tuple[int, int]]]] = []
            holders: dict[tuple[int, int], list[int]] = {}
            for name in _names(store / ENTRIES):
                path = store / ENTRIES / name
                if ENTRY_NAME.fullmatch(name) is None:
                    _retire(store, name)
                    continue
                try:
                    used = os.lstat(path).st_mtime
                    files, own = _footprint(path)
                except FileNotFoundError:
                    continue
                for inode, size in files:
                    holders.setdefault(inode, [size, 0])[1] += 1
                entries.append((used, name, own, [inode for inode, _size in files]))
            total = sum(own for _used, _name, own, _files in entries) + sum(size for size, _ in holders.values())
            newest = max(entries)[1] if entries else None
            for _used, name, own, files in sorted(entries):
                if total <= budget:
                    break
                if keep_newest and name == newest:
                    continue
                if _retire(store, name):
                    freed = own
                    for inode in files:
                        holders[inode][1] -= 1
                        if holders[inode][1] == 0:
                            freed += holders[inode][0]
                    total -= freed
                    result.retired += 1
                    result.retired_bytes += freed
                else:
                    result.in_use += 1
            _collect_objects(store)
            _collect_kept_keys(store)
            result.kept = len(entries) - result.retired
            result.kept_bytes = total
    finally:
        os.close(lock)
    return result




def record_event(store: Path | None, event: Mapping[str, object]) -> None:
    """Best-effort diagnostic ring; never authoritative scheduler history."""
    """Append one bounded, content-free event: which build, what happened and
    what it cost. Best effort: a build never fails because of it."""

    if store is None:
        return
    document = {"at_unix_ms": time.time_ns() // 1_000_000, **event}
    if document.get("outcome") not in OUTCOMES:
        return
    line = (json.dumps(document, sort_keys=True, separators=(",", ":")) + "\n").encode()
    if len(line) > MAX_EVENT_BYTES:
        return
    path = store / EVENTS
    try:
        if not store.is_dir():
            return
        try:
            if path.stat().st_size > MAX_EVENTS_BYTES:
                os.replace(path, store / OLDER_EVENTS)
        except FileNotFoundError:
            pass
        descriptor = os.open(path, os.O_WRONLY | os.O_APPEND | os.O_CREAT | os.O_NOFOLLOW | os.O_CLOEXEC, 0o600)
        try:
            os.write(descriptor, line)
        finally:
            os.close(descriptor)
    except OSError:
        pass


def read_events(store: Path) -> list[dict]:
    events = []
    for name in (OLDER_EVENTS, EVENTS):
        try:
            with (store / name).open("rb") as stream:
                stream.seek(max(0, os.fstat(stream.fileno()).st_size - 2 * MAX_EVENTS_BYTES))
                data = stream.read(2 * MAX_EVENTS_BYTES)
        except OSError:
            continue
        for line in data.splitlines():
            try:
                event = json.loads(line)
            except ValueError:
                continue
            if isinstance(event, dict) and event.get("outcome") in OUTCOMES:
                events.append(event)
    return events


def summarize(events: list[dict]) -> list[str]:

    by_label: dict[str, dict[str, list[float]]] = {}
    for event in events:
        label = str(event.get("label", "?"))
        outcome = str(event["outcome"])
        seconds = event.get("seconds")
        bucket = by_label.setdefault(label, {}).setdefault(outcome, [])
        bucket.append(float(seconds) if isinstance(seconds, (int, float)) else 0.0)
    lines = []
    for label in sorted(by_label):
        parts = []
        for outcome in ("restored", "compiled", "waited", "restore-missed", "ineligible", "unkept"):
            values = by_label[label].get(outcome)
            if values:
                values = sorted(values)
                parts.append(f"{outcome} {len(values)}x (median {values[len(values) // 2]:.1f} s)")
        lines.append(f"{label}: " + ", ".join(parts))
    return lines


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    commands = parser.add_subparsers(dest="command", required=True)
    status_parser = commands.add_parser("status", help="what is kept, and what restoring saved")
    status_parser.add_argument("--events", type=int, default=0, help="also print the newest COUNT events")
    commands.add_parser("collect", help="bring the store back within its budget")
    arguments = parser.parse_args(argv)
    try:
        store = from_environment()
    except StoreError as error:
        print(error, file=sys.stderr)
        return 2
    if store is None:
        print(f"No checked-test store was given: {component_store.STORE_ENVIRONMENT} is not set.")
        return 0
    if arguments.command == "collect":
        result = collect(store)
        if result.busy:
            print("Another process is collecting the checked-test store.")
            return 0
        print(f"Retired {result.retired} entries ({result.retired_bytes / 1024 ** 2:.0f} MiB); "
              f"{result.kept} remain ({result.kept_bytes / 1024 ** 2:.0f} MiB of "
              f"{BUDGET_BYTES / 1024 ** 2:.0f} MiB), {result.in_use} of them passed over while in use.")
        return 0
    now = time.time()
    rows = []
    for name in _names(store / ENTRIES):
        path = store / ENTRIES / name
        try:
            with leased(store, name, touch=False) as entry:
                produced = entry.record["produced"]
                rows.append((os.lstat(path).st_mtime, entry.record["label"], name, _allocated(path),
                             produced.get("seconds")))
        except (Miss, OSError) as error:
            rows.append((0.0, f"unusable ({error})", name, 0, None))
    for used, label, name, size, seconds in sorted(rows, reverse=True):
        age = f"{(now - used) / 3600:.1f} h ago" if used else "never"
        built = f"compiled in {seconds:.0f} s" if isinstance(seconds, (int, float)) else ""
        print(f"{name[65:77]}  {size / 1024 ** 2:7.1f} MiB  last used {age:>12}  {label}  {built}")
    held = sum(row[3] for row in rows)
    unique: dict[tuple[int, int], int] = {}
    total = 0
    for name in _names(store / ENTRIES):
        try:
            files, own = _footprint(store / ENTRIES / name)
        except OSError:
            continue
        unique.update(files)
        total += own
    total += sum(unique.values())
    print(f"{len(rows)} entries, {total / 1024 ** 2:.0f} MiB of {BUDGET_BYTES / 1024 ** 2:.0f} MiB; "
          f"identical outputs they share save {max(held - total, 0) / 1024 ** 2:.0f} MiB.")
    events = read_events(store)
    if events:
        print(f"What the last {len(events)} checked-test builds did:")
        for line in summarize(events):
            print(f"  {line}")
        for event in events[-arguments.events:] if arguments.events > 0 else ():
            print(json.dumps(event, sort_keys=True))
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
