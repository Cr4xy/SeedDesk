#!/usr/bin/env python3
"""The host-wide store of runtime component outputs, by component job key.

    component_store.py status
    component_store.py collect

A runtime component job (`scripts/runtime_components.py`) produces the same
executables for the same job key wherever it builds, apart from the build
identity stamped into them. Every gate that builds a component and sees it
pass, and every `make vm-build`, which runs the same component jobs, keeps
that component's outputs here under the job's key, and every
checkout whose component job has that key at its HEAD takes them from here
with its own identity stamped in, instead of compiling them again. The store
is shared by every chat, the merge manager and the canonical checkout, like
the proof store beside it (`<common>/seeddesk/component-outputs/`).

An entry is an output, never a proof: it attests no commit, and a job that
takes its outputs from here still runs, and passes or fails, exactly as its
gate decides. Its location comes only from `SEEDDESK_COMPONENT_STORE`, which
has no default: the job runner hands it to build jobs alone, and the Rust and
Python test runners remove it from every test's environment, so no test can
plant an entry another checkout would take. A missing store is an empty
store, so deleting it is always safe.

    entries/<key>/          one complete entry
        entry.json          the job, the key and each output's SHA-256
        <name>              a production output, under its runtime name
        <name>-fault        a fault output
    incoming/<random>/      an entry being assembled by one publisher
    retired/<random>/       an entry the collector is removing
    collect.lock            the collector's own lock

Publication assembles an entry in `incoming/` and renames the whole directory
to its key, so an entry is complete or absent: a reader never sees half of
one. Whatever cannot be read, does not validate or does not match its digest
is a miss, and the job builds. Automatic collection uses `BUDGET_BYTES` as
a retention target, keeping the newest complete entry even when it alone
exceeds that target. Explicit budgets remain strict. Stream publication
admits physical bytes/inodes, collecting under pressure before a resource
refusal; artifact validity has no fixed size or count ceiling.
Every reuse holds a shared lock on its entry's directory while it reads, and
the collector retires only an entry it can lock exclusively without waiting,
so an entry being reused is never removed under its reader.
"""

from __future__ import annotations

import argparse
from collections.abc import Iterable, Iterator, Mapping
from contextlib import contextmanager
from dataclasses import dataclass
import errno
import hashlib
import json
import os
from pathlib import Path
import re
import secrets
import shutil
import stat
import sys
import time

SCRIPTS = Path(__file__).resolve().parent
if os.fspath(SCRIPTS) not in sys.path:
    sys.path.insert(0, os.fspath(SCRIPTS))
from lock_context import LockMode, LockPurpose, acquire_flock, held_flock, release_flock  # noqa: E402

#: Names the store to a gate and to the build jobs it runs; without it there
#: is none. `src/gate_history.rs` names the same variable for the launchers.
STORE_ENVIRONMENT = "SEEDDESK_COMPONENT_STORE"
#: The same store shown read-only, to a run that may take exact outputs but keep
#: none: an ad-hoc command or a dirty build (SDScheduler,
#: `shouldExposeComponentStoreReadOnly`). Only checked test builds read it.
READ_ONLY_STORE_ENVIRONMENT = "SEEDDESK_COMPONENT_STORE_READ_ONLY"
#: The store's directory below the shared SeedDesk state, beside `proofs`.
STORE_DIRECTORY_NAME = "component-outputs"
ENTRIES = "entries"
INCOMING = "incoming"
RETIRED = "retired"
COLLECT_LOCK = "collect.lock"
RECORD = "entry.json"
FAULT_SUFFIX = "-fault"
SCHEMA = 1
INPUT_SCHEMA = 2
INPUT_RECORD = "build-inputs.json"

#: What the entries may hold together before the least recently used go. A
#: complete runtime's components are about half a gigabyte, so this keeps
#: many recent versions of every component.
BUDGET_BYTES = 8 * 1024 ** 3
READ_BLOCK_BYTES = 1024 * 1024
#: How long a publication may stand unlocked in `incoming/` before the
#: collector takes it for abandoned: a publisher locks its directory a moment
#: after making it, and that moment must never cost it the directory.
ABANDONED_PUBLICATION_SECONDS = 3600

KEY = re.compile(r"[0-9a-f]{64}\Z")
DIGEST = re.compile(r"[0-9a-f]{64}\Z")
JOB_ID = re.compile(r"[a-z0-9]+(?:-[a-z0-9]+)*\Z")
OUTPUT_NAME = re.compile(r"[A-Za-z0-9][A-Za-z0-9._-]{0,127}\Z")
VARIANTS = ("production", "fault")


class StoreError(RuntimeError):
    """The store cannot be used for what was asked."""


class Miss(RuntimeError):
    """Why the store holds no usable entry for a key."""


def stored_name(variant: str, name: str) -> str:

    return name if variant == "production" else f"{name}{FAULT_SUFFIX}"


def from_environment(environment: Mapping[str, str] | None = None, *,
                     variable: str = STORE_ENVIRONMENT) -> Path | None:

    values = os.environ if environment is None else environment
    value = values.get(variable, "")
    if not value:
        return None
    path = Path(value)
    if not path.is_absolute():
        raise StoreError(f"{variable} must name an absolute directory, not {value!r}")
    return path


def _owned_directory(path: Path, label: str, *, create: bool) -> None:
    if create:
        try:
            path.mkdir(mode=0o700)
        except FileExistsError:
            pass
    metadata = path.lstat()
    if not stat.S_ISDIR(metadata.st_mode) or metadata.st_uid != os.geteuid():
        raise StoreError(f"the {label} {path} is not a real directory owned by this user")


def _open_directory(path: Path) -> int:
    return os.open(path, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC)


def _same(descriptor: int, path: Path) -> bool:

    try:
        named = os.stat(path, follow_symlinks=False)
    except FileNotFoundError:
        return False
    held = os.fstat(descriptor)
    return (named.st_dev, named.st_ino) == (held.st_dev, held.st_ino)


def memory_available() -> int:
    """
    Measured process headroom including enclosing cgroup memory ceilings; callers reserve only a
    fraction for hydrated metadata to leave room for workers/desktop.
    Missing capacity evidence refuses hydration, whereas streamed outputs need only the next I/O
    block.
    """
    available = None
    with open("/proc/meminfo", encoding="ascii") as stream:
        for line in stream:
            if line.startswith("MemAvailable:"):
                available = int(line.split()[1]) * 1024
                break
    if available is None:
        raise StoreError("available memory could not be measured")
    with open("/proc/self/cgroup", encoding="utf-8") as stream:
        group = next((line.strip().split(":", 2)[2] for line in stream if line.startswith("0::")), None)
    if group is not None:
        base = Path("/sys/fs/cgroup")
        current = base / group.lstrip("/")
        while current.is_relative_to(base):
            try:
                ceiling = (current / "memory.max").read_text(encoding="ascii").strip()
                used = int((current / "memory.current").read_text(encoding="ascii"))
                if ceiling != "max":
                    available = min(available, max(0, int(ceiling) - used))
            except FileNotFoundError:
                # A namespace may expose only its own root cgroup.
                pass
            if current == base:
                break
            current = current.parent
    return available


def admit_memory(size: int, *, expansion: int = 3) -> None:
    """
    Refuse/retry hydration based on current memory headroom (never record validity or a format
    ceiling).
    expansion (default 3) accounts for copy assembly or Python JSON object overhead.
    """
    if size * expansion > memory_available() // 8:
        raise StoreError("insufficient available memory to hydrate this data; use streaming or retry")


BYTE_FIELDS = ("st_dev", "st_ino", "st_size", "st_mtime_ns")


def same_bytes(before: os.stat_result, after: os.stat_result) -> bool:
    """
    Guard (not proof; writers replace by rename and callers re-verify by name/digest) checking
    st_dev/st_ino/st_size/st_mtime_ns.
    Never include st_nlink or st_ctime: normal hard-linking/unlinking (checked_test_store,
    staging_placement.py, runtime_snapshots.publish) changes both without altering bytes.
    """
    return all(getattr(before, field) == getattr(after, field) for field in BYTE_FIELDS)


def chunks(source) -> Iterator[memoryview | bytes]:
    """
    Yield bounded views of a buffer, file path, or iterable; iterables must be exhausted (including
    final source verification) before publishing.
    mmap/buffer callers must keep ownership of their buffer and descriptor for the iteration's
    lifetime.
    """
    if isinstance(source, Path):
        with source.open("rb") as stream:
            before = os.fstat(stream.fileno())
            if not stat.S_ISREG(before.st_mode):
                raise StoreError("an output source is not a regular file")
            while block := stream.read(READ_BLOCK_BYTES):
                yield block
            if not same_bytes(before, os.fstat(stream.fileno())):
                raise StoreError("an output source changed while reading")
        return
    if isinstance(source, str):
        raise StoreError("an output stream must contain byte buffers")
    try:
        view = memoryview(source)
    except TypeError:
        iterator = iter(source)
        try:
            for block in iterator:
                yield from chunks(block)
        finally:
            close = getattr(iterator, "close", None)
            if close is not None:
                close()
    else:
        try:
            view = view.cast("B")
            for offset in range(0, len(view), READ_BLOCK_BYTES):
                yield view[offset:offset + READ_BLOCK_BYTES]
        finally:
            view.release()


def json_chunks(document, *, canonical: bool = False) -> Iterator[bytes]:
    def admit_scalars(value):
        if isinstance(value, str):
            if len(value) > READ_BLOCK_BYTES:
                admit_memory(len(value), expansion=8)
        elif isinstance(value, dict):
            for key, child in value.items():
                admit_scalars(key)
                admit_scalars(child)
        elif isinstance(value, (list, tuple)):
            for child in value:
                admit_scalars(child)
    admit_scalars(document)
    encoder = json.JSONEncoder(sort_keys=True, **({"separators": (",", ":")} if canonical else {"indent": 1}))
    for text in encoder.iterencode(document):
        # A scalar can be large too; encoding it must fit measured memory.
        if len(text) > READ_BLOCK_BYTES:
            admit_memory(len(text), expansion=4)
        yield from chunks(text.encode("utf-8"))
    if not canonical:
        yield b"\n"


def _read_at(directory: int, name: str, *, expansion: int = 3) -> bytes:
    descriptor = os.open(name, os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW | os.O_CLOEXEC, dir_fd=directory)
    try:
        metadata = os.fstat(descriptor)
        if not stat.S_ISREG(metadata.st_mode):
            raise Miss(f"{name} is not a regular file")
        admit_memory(metadata.st_size, expansion=expansion)
        result = bytearray()
        while block := os.read(descriptor, READ_BLOCK_BYTES):
            admit_memory(len(result) + len(block), expansion=expansion)
            result.extend(block)
        return bytes(result)
    except StoreError as error:
        raise Miss(f"{name} cannot be hydrated: {error}") from error
    finally:
        os.close(descriptor)


def write_chunks(directory: int, name: str, source, mode: int, *, admit=lambda size, files=0: None) -> tuple[str, int]:
    """Write/hash one staged output with backpressure; fsync before publishing."""
    descriptor = os.open(name, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW | os.O_CLOEXEC,
                         0o600, dir_fd=directory)
    digest = hashlib.sha256()
    total = 0
    try:
        admit(0, files=1)
        for block in chunks(source):
            admit(len(block), files=0)
            digest.update(block)
            total += len(block)
            if block == bytes(len(block)):
                os.lseek(descriptor, len(block), os.SEEK_CUR)
                continue
            view = memoryview(block)
            try:
                offset = 0
                while offset < len(view):
                    offset += os.write(descriptor, view[offset:])
            finally:
                view.release()
        os.ftruncate(descriptor, total)
        os.fchmod(descriptor, mode)
        os.fsync(descriptor)
    finally:
        os.close(descriptor)
    return digest.hexdigest(), total


def validate_record(document: object, key: str) -> dict:

    fields = {"schema", "job", "key", "outputs"}
    if isinstance(document, dict) and document.get("schema") == INPUT_SCHEMA:
        fields.add("input_digest")
    if not isinstance(document, dict) or set(document) != fields:
        raise Miss("its record is not an entry record")
    if document["schema"] not in (SCHEMA, INPUT_SCHEMA):
        raise Miss("its record has an unsupported schema")
    if document["schema"] == INPUT_SCHEMA and (not isinstance(document["input_digest"], str)
                                               or not DIGEST.fullmatch(document["input_digest"])):
        raise Miss("its record has no valid compiler input digest")
    if document["key"] != key:
        raise Miss("its record names another key")
    if not isinstance(document["job"], str) or not JOB_ID.fullmatch(document["job"]):
        raise Miss("its record names no valid job")
    outputs = document["outputs"]
    if not isinstance(outputs, dict) or set(outputs) != set(VARIANTS):
        raise Miss("its record holds no outputs by variant")
    for variant in VARIANTS:
        if not isinstance(outputs[variant], dict):
            raise Miss(f"its record has malformed {variant} outputs")
        for name, digest in outputs[variant].items():
            if not isinstance(name, str) or not OUTPUT_NAME.fullmatch(name) or name in (RECORD, INPUT_RECORD) \
                    or (variant == "production" and name.endswith(FAULT_SUFFIX)):
                raise Miss(f"its record names an invalid output {name!r}")
            if not isinstance(digest, str) or not DIGEST.fullmatch(digest):
                raise Miss(f"its record has an invalid digest for {name}")
    if not outputs["production"]:
        raise Miss("its record holds no production output")
    return document




@dataclass
class Entry:
    """One entry, leased against collection for as long as it is open."""

    key: str
    job: str
    outputs: dict[str, dict[str, str]]
    directory: int
    input_digest: str | None = None

    def input_snapshot(self) -> dict:
        if self.input_digest is None:
            raise Miss("its entry has no compiler input witness")
        try:
            raw = _read_at(self.directory, INPUT_RECORD, expansion=32)
            if hashlib.sha256(raw).hexdigest() != self.input_digest:
                raise Miss("its compiler input witness does not match its digest")
            result = json.loads(raw)
            if not isinstance(result, dict):
                raise Miss("its compiler input witness is not an object")
            return result
        except (OSError, ValueError) as error:
            raise Miss(f"its compiler input witness cannot be read: {error}") from error

    def iter_output(self, variant: str, name: str) -> Iterator[bytes]:
        """Stream an advertised output and verify its digest on exhaustion before publication;
        consumers must stage all bytes and exhaust this iterator under the entry lease before using
        them.
        """
        expected = self.outputs.get(variant, {}).get(name)
        if expected is None:
            raise Miss(f"the entry holds no {variant} {name}")
        try:
            descriptor = os.open(stored_name(variant, name),
                                 os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW | os.O_CLOEXEC, dir_fd=self.directory)
            try:
                before = os.fstat(descriptor)
                if not stat.S_ISREG(before.st_mode):
                    raise Miss(f"its {name} ({variant}) is not a regular file")
                digest = hashlib.sha256()
                total = 0
                while block := os.read(descriptor, READ_BLOCK_BYTES):
                    total += len(block)
                    digest.update(block)
                    yield block
                if not same_bytes(before, os.fstat(descriptor)) or total != before.st_size:
                    raise Miss(f"its {name} ({variant}) changed while reading")
            finally:
                os.close(descriptor)
        except OSError as error:
            raise Miss(f"its {name} ({variant}) cannot be read: {error}") from error
        if digest.hexdigest() != expected:
            raise Miss(f"its {name} ({variant}) does not match its recorded digest")

    def verify(self) -> None:
        for variant in VARIANTS:
            for name in self.outputs[variant]:
                for _block in self.iter_output(variant, name):
                    pass

    def read(self, variant: str, name: str) -> bytes:
        """Compatibility hydration; streaming callers should use iter_output."""
        result = bytearray()
        try:
            for block in self.iter_output(variant, name):
                admit_memory(len(result) + len(block))
                result.extend(block)
        except StoreError as error:
            raise Miss(str(error)) from error
        return bytes(result)


@contextmanager
def leased(store: Path, key: str) -> Iterator[Entry]:
    """
    Lease key's entry under a shared flock on its directory, raising Miss if unusable; collector
    moves entries out of entries/ only under an exclusive lock.
    The lease is short and the collector never blocks on it, so no acquisition record is published.
    """

    if not KEY.fullmatch(key):
        raise Miss(f"{key!r} is not a job key")
    path = store / ENTRIES / key
    try:
        descriptor = _open_directory(path)
    except (FileNotFoundError, NotADirectoryError):
        raise Miss("the store holds no entry for its key") from None
    except OSError as error:
        raise Miss(f"its entry cannot be opened: {error}") from error
    try:
        with held_flock(descriptor, LockMode.SHARED, purpose=LockPurpose.RUNTIME_COMPONENT_STORE_READ):
            if not _same(descriptor, path):
                raise Miss("its entry was retired while this reuse waited for it")
            metadata = os.fstat(descriptor)
            if metadata.st_uid != os.geteuid():
                raise Miss("its entry is not owned by this user")
            try:
                data = _read_at(descriptor, RECORD, expansion=32)
                document = json.loads(data.decode("utf-8"))
            except (OSError, UnicodeDecodeError, ValueError) as error:
                raise Miss(f"its record cannot be read: {error}") from error
            record = validate_record(document, key)
            yield Entry(key, record["job"], record["outputs"], descriptor, record.get("input_digest"))
            # Its last use orders it for collection; a store this process may
            # only read keeps the order it had.
            try:
                os.utime(descriptor)
            except OSError:
                pass
    finally:
        os.close(descriptor)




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


def _remove_tree(path: Path) -> None:
    """Remove a directory this store made. Its files are read-only, but the
    directory holding them stays writable to its owner. Whatever another
    process removed first is already gone, which is what was asked."""

    def already_gone(_function, _name, error: BaseException) -> None:
        if not isinstance(error, FileNotFoundError):
            raise error

    shutil.rmtree(path, onexc=already_gone)


@contextmanager
def publication_capacity(store: Path, names, budget: int, collector):
    """
    Serialize publishers and admit chunks against physical filesystem capacity (LRU budget is
    retention policy, not artifact validity).
    Collects unleased entries under physical pressure before refusing/retrying; kernel ENOSPC
    remains possible.
    """
    _owned_directory(store, "output store", create=True)
    descriptor = os.open(store / "allocation.lock", os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW | os.O_CLOEXEC, 0o600)
    try:
        with held_flock(descriptor, LockMode.EXCLUSIVE, blocking=True,
                        purpose=LockPurpose.RUNTIME_COMPONENT_STORE_PUBLISH) as held:
            if not held:
                raise StoreError("another output publication owns the store capacity")
            def admit(size, files=1):
                measured = os.statvfs(store)
                block = measured.f_frsize or measured.f_bsize
                wanted = ((size + block - 1) // block + files) * block
                if wanted > measured.f_bavail * block or (files and measured.f_files and files > measured.f_favail):
                    collector(store, budget=0)
                    measured = os.statvfs(store)
                if wanted > measured.f_bavail * block or (files and measured.f_files and files > measured.f_favail):
                    raise StoreError("the output filesystem has insufficient free bytes or inodes; retry after space is available")
            yield admit
    finally:
        os.close(descriptor)


def input_digest(inputs: dict) -> str:

    digest = hashlib.sha256()
    for block in json_chunks(inputs, canonical=True):
        digest.update(block)
    return digest.hexdigest()


def publish(store: Path, *, job: str, key: str,
            outputs: Iterable[tuple[str, str, object]], built: bool = True, inputs: dict | None = None) -> str:
    with publication_capacity(store, (ENTRIES, INCOMING, RETIRED), BUDGET_BYTES, collect) as admit:
        return _publish(store, job=job, key=key, outputs=outputs, built=built, inputs=inputs, admit=admit)


def _publish(store: Path, *, job: str, key: str,
             outputs: Iterable[tuple[str, str, object]], built: bool = True, inputs: dict | None = None, admit) -> str:
    """
    Keep (variant, name, bytes) outputs for job under key and return a gate pass-line summary;
    existing valid entries never change.
    Unreadable/unverified entries are retired first unless leased by a reader (a reusing run already
    checked digests).
    """

    if not KEY.fullmatch(key) or not JOB_ID.fullmatch(job):
        raise StoreError(f"cannot keep {job!r} under {key!r}")
    record: dict = {"schema": SCHEMA, "job": job, "key": key,
                    "outputs": {variant: {} for variant in VARIANTS}}
    if inputs is not None:
        record.update(schema=INPUT_SCHEMA, input_digest=input_digest(inputs))

    _owned_directory(store, "runtime component store", create=True)
    entries = store / ENTRIES
    incoming = store / INCOMING
    _owned_directory(entries, "runtime component entries", create=True)
    _owned_directory(incoming, "runtime component publications", create=True)
    try:
        with leased(store, key) as entry:
            if entry.input_digest != record.get("input_digest"):
                raise Miss("a rebuilt component has different compiler inputs")
            if inputs is not None:
                entry.input_snapshot()
            if built:
                entry.verify()
            return "; its outputs were already kept for other checkouts"
    except Miss as missed:
        if (entries / key).exists() and not _retire(store, key):
            return f"; its outputs could not be kept: the kept entry is unusable ({missed}) and in use"

    staging = incoming / secrets.token_hex(16)
    staging.mkdir(mode=0o700)
    descriptor = _open_directory(staging)
    try:
        # The collector removes an abandoned publication, never one whose
        # publisher still holds it.
        acquire_flock(descriptor, LockMode.EXCLUSIVE, blocking=True,
                      purpose=LockPurpose.RUNTIME_COMPONENT_STORE_PUBLISH)
        try:
            metadata_bytes = 0
            for variant, name, source in outputs:
                if variant not in VARIANTS or not isinstance(name, str) or not OUTPUT_NAME.fullmatch(name) \
                        or name in (RECORD, INPUT_RECORD) or (variant == "production" and name.endswith(FAULT_SUFFIX)) \
                        or name in record["outputs"][variant]:
                    raise StoreError(f"cannot keep the output {name!r} ({variant})")
                digest, _size = write_chunks(descriptor, stored_name(variant, name), source, 0o555, admit=admit)
                record["outputs"][variant][name] = digest
                metadata_bytes += len(name) * 4 + 512
                admit_memory(metadata_bytes)
            try:
                validate_record(record, key)
            except Miss as error:
                raise StoreError(f"cannot keep these outputs: {error}") from error
            if inputs is not None:
                digest, _size = write_chunks(descriptor, INPUT_RECORD, json_chunks(inputs, canonical=True), 0o444, admit=admit)
                if digest != record["input_digest"]:
                    raise StoreError("compiler input witness changed during publication")
            write_chunks(descriptor, RECORD, json_chunks(record), 0o444, admit=admit)
            os.fsync(descriptor)
            try:
                os.rename(staging, entries / key)
            except OSError as error:
                if error.errno in (errno.EEXIST, errno.ENOTEMPTY):
                    _remove_tree(staging)
                    return "; another gate kept its outputs first"
                raise
        finally:
            release_flock(descriptor)
    except BaseException:
        if staging.exists():
            _remove_tree(staging)
        raise
    finally:
        os.close(descriptor)
    return "; its outputs are kept for other checkouts"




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
            retired = store / RETIRED
            _owned_directory(retired, "retired runtime components", create=True)
            destination = retired / secrets.token_hex(16)
            os.rename(path, destination)
    finally:
        os.close(descriptor)
    _remove_tree(destination)
    return True


def _allocated(path: Path) -> int:
    total = 0
    for child in os.scandir(path):
        metadata = child.stat(follow_symlinks=False)
        total += metadata.st_blocks * 512
    return total + os.lstat(path).st_blocks * 512


@dataclass
class Collection:
    kept: int = 0
    kept_bytes: int = 0
    retired: int = 0
    retired_bytes: int = 0
    in_use: int = 0
    busy: bool = False


def collect(store: Path, budget: int | None = None) -> Collection:
    """
    Collect LRU entries strictly to budget (or BUDGET_BYTES while keeping the newest complete entry
    even above target).
    Never blocks: skips if another process is collecting or an entry is leased, and removes
    interrupted publication/retirement debris.
    """

    keep_newest = budget is None
    if budget is None:
        budget = BUDGET_BYTES
    result = Collection()
    try:
        _owned_directory(store, "runtime component store", create=False)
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
            entries: list[tuple[float, int, str]] = []
            for name in _names(store / ENTRIES):
                path = store / ENTRIES / name
                if not KEY.fullmatch(name):
                    _retire(store, name)
                    continue
                try:
                    entries.append((os.lstat(path).st_mtime, _allocated(path), name))
                except FileNotFoundError:
                    continue
            total = sum(size for _used, size, _name in entries)
            newest = max(entries)[2] if entries else None
            for _used, size, name in sorted(entries):
                if total <= budget:
                    break
                if keep_newest and name == newest:
                    continue  # Retention targets never impose a largest usable artifact.
                if _retire(store, name):
                    total -= size
                    result.retired += 1
                    result.retired_bytes += size
                else:
                    result.in_use += 1
            result.kept = len(entries) - result.retired
            result.kept_bytes = total
    finally:
        os.close(lock)
    return result


def _names(directory: Path) -> list[str]:
    try:
        with os.scandir(directory) as listing:
            names = []
            for item in listing:
                names.append(item.name)
                if len(names) % 256 == 0:
                    admit_memory(len(names) * (sys.getsizeof(item.name) + 8))
            return names
    except FileNotFoundError:
        return []


def _collect_publication(path: Path, now: float) -> None:
    """Remove a publication its publisher abandoned: unlocked, and old."""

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




def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(description=__doc__, formatter_class=argparse.RawDescriptionHelpFormatter)
    parser.add_argument("command", choices=("status", "collect"))
    arguments = parser.parse_args(argv)
    try:
        store = from_environment()
    except StoreError as error:
        print(error, file=sys.stderr)
        return 2
    if store is None:
        print(f"No runtime component store was given: {STORE_ENVIRONMENT} is not set.")
        return 0
    if arguments.command == "collect":
        result = collect(store)
        if result.busy:
            print("Another process is collecting the runtime component store.")
            return 0
        print(f"Retired {result.retired} entries ({result.retired_bytes / 1024 ** 2:.0f} MiB); "
              f"{result.kept} remain ({result.kept_bytes / 1024 ** 2:.0f} MiB of "
              f"{BUDGET_BYTES / 1024 ** 2:.0f} MiB), {result.in_use} of them passed over while in use.")
        return 0
    now = time.time()
    rows = []
    for name in _names(store / ENTRIES):
        try:
            with leased(store, name) as entry:
                path = store / ENTRIES / name
                rows.append((os.lstat(path).st_mtime, entry.job, name, _allocated(path)))
        except Miss as error:
            rows.append((0.0, f"unusable ({error})", name, 0))
    for used, job, name, size in sorted(rows, reverse=True):
        age = f"{(now - used) / 3600:.1f} h ago" if used else "never"
        print(f"{name[:12]}  {size / 1024 ** 2:7.1f} MiB  last used {age:>12}  {job}")
    total = sum(row[3] for row in rows)
    print(f"{len(rows)} entries, {total / 1024 ** 2:.0f} MiB of {BUDGET_BYTES / 1024 ** 2:.0f} MiB.")
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
