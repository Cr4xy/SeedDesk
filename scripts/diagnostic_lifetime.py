"""Completion, reader lifetimes, and durable pins for raw traces: producers seal once after writers,
consumers, and cleanup finish; readers hold shared raw inode flock or create a durable pin under
exclusive flock. Neither age nor PID liveness ever releases a pin or seals a producer.
"""
from contextlib import contextmanager
import hashlib
from itertools import islice
import json
import os
from pathlib import Path
import re
import secrets
import stat
import time

from lock_context import (
    LockMode, LockPurpose, LockProvenance, acquisition_context, held_flock,
    describe_context,
)

RAW = "vm-observations.jsonl"
COMPLETION = "observation-completed.json"
RUN = re.compile(r"(vkms|full|desktop|mutator)-[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}\Z")
KNOWN = {RAW, "observation-summary.json", "observation-provenance.json",
         "journal-observations.json", COMPLETION}
MAX_JSON = 32 * 1024 * 1024


class Keep(Exception):
    """Uncertain or busy evidence must be kept."""


def signature(s):
    return [s.st_dev, s.st_ino, s.st_mode, s.st_uid, s.st_nlink,
            s.st_size, s.st_mtime_ns, s.st_ctime_ns]


def owned_stat(s, directory=False, single_link=True):
    if s.st_uid != os.geteuid() or not (stat.S_ISDIR(s.st_mode) if directory else stat.S_ISREG(s.st_mode)):
        raise Keep("not an owned real " + ("directory" if directory else "file"))
    if not directory and single_link and s.st_nlink != 1:
        raise Keep("file has other hard links")
    return s


@contextmanager
def directory_fd(path, require_owner=True):
    """Open every ancestor without following links, including renamed parents."""
    path = Path(os.path.abspath(path))
    fd = os.open("/", os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC)
    try:
        for part in path.parts[1:]:
            next_fd = os.open(part, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC, dir_fd=fd)
            os.close(fd)
            fd = next_fd
        if require_owner:
            owned_stat(os.fstat(fd), directory=True)
        yield fd
    finally:
        os.close(fd)


def owned(path, directory=False, single_link=True):
    with directory_fd(Path(path).parent, require_owner=False) as parent:
        return owned_stat(os.stat(Path(path).name, dir_fd=parent, follow_symlinks=False), directory, single_link)


def read_bytes(path, maximum=MAX_JSON, single_link=True):
    with directory_fd(Path(path).parent) as parent:
        fd = os.open(Path(path).name, os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW | os.O_CLOEXEC, dir_fd=parent)
        try:
            before = owned_stat(os.fstat(fd), single_link=single_link)
            if before.st_size > maximum:
                raise Keep("evidence exceeds its byte bound")
            with os.fdopen(os.dup(fd), "rb") as stream:
                data = stream.read(maximum + 1)
            if len(data) > maximum or signature(before) != signature(os.fstat(fd)) or signature(before) != signature(owned(path, single_link=single_link)):
                raise Keep("evidence changed while being read")
            return data
        finally:
            os.close(fd)


def read_json(path):
    value = json.loads(read_bytes(path))
    if not isinstance(value, dict):
        raise Keep("metadata has an unknown shape")
    return value


def schema_one(value):
    return type(value.get("schema")) is int and value["schema"] == 1


def write_new(path, value, *, durable=False):
    """Atomically publish a new document without overwriting evidence or pins; durable=True is for
    pins and producer/archive recovery, while legacy receipts and short reader records stay unsynced
    (do not add sync there). A partial document conservatively retains raw evidence.
    """
    with directory_fd(Path(path).parent) as parent:
        fd = os.open(Path(path).name, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW | os.O_CLOEXEC, 0o600, dir_fd=parent)
        with os.fdopen(fd, "w", encoding="utf-8") as stream:
            json.dump(value, stream, sort_keys=True)
            stream.write("\n")
            if durable:
                stream.flush()
                os.fsync(stream.fileno())
        if durable:
            os.fsync(parent)


def trace_acquisition_detail(directory, name=RAW):
    published = []
    for marker in (name + '.writer.json', 'observation-producer.json'):
        try:
            published.append(describe_context(read_json(Path(directory) / marker)['acquisition']))
        except (Keep, OSError, ValueError, KeyError, TypeError):
            pass
    try:
        for path in islice(Path(directory).iterdir(), 64):
            if path.name == COMPLETION or path.name.startswith((".reader-", ".pin-")):
                try:
                    published.append(describe_context(read_json(path)["acquisition"]))
                except (Keep, OSError, ValueError, KeyError, TypeError):
                    continue
    except OSError:
        pass
    return "; ".join(published[:4]) or "published acquisition context is unavailable"


@contextmanager
def trace_lock(path, purpose, shared=False):
    """Same flock as append_records; never wait behind a producer/consumer."""
    with directory_fd(Path(path).parent) as parent:
        fd = os.open(Path(path).name, os.O_RDONLY | os.O_NONBLOCK | os.O_CLOEXEC | os.O_NOFOLLOW, dir_fd=parent)
        try:
            before = owned_stat(os.fstat(fd))
            mode = LockMode.SHARED if shared else LockMode.EXCLUSIVE
            with held_flock(fd, mode, blocking=False, purpose=purpose) as held:
                if not held:
                    raise Keep(f"raw trace is busy; requested purpose={purpose.value}; published acquisitions (not current ownership): {trace_acquisition_detail(Path(path).parent, Path(path).name)}")
                if signature(before) != signature(owned(path)):
                    raise Keep("raw trace pathname changed")
                # Returned context goes in the completion/pin/audit, never into raw data.
                context = acquisition_context(purpose, mode, LockProvenance.HOLDER_SET_MEMBER if shared else LockProvenance.EXCLUSIVE_ACQUISITION)
                yield fd, parent, context
        finally:
            os.close(fd)


@contextmanager
def consume_trace(directory):
    """Hold the raw/archive reader lock; a crash leaves investigation evidence."""
    from evidence_archive import read_evidence
    directory = Path(directory)
    with read_evidence(directory / RAW) as source:
        context = acquisition_context(LockPurpose.DIAGNOSTIC_TRACE_READ,
                                     LockMode.SHARED, LockProvenance.HOLDER_SET_MEMBER)
        member = directory / ('.reader-' + context['nonce'])
        write_new(member, dict(schema=1, acquisition=context,
                  file_identity=signature(os.fstat(source.fileno()))))
        try:
            yield source
        finally:
            member.unlink()


def pin_trace(directory):
    directory = Path(directory)
    if not (directory / RAW).exists():
        from evidence_archive import hold_evidence
        return hold_evidence(directory / RAW)
    with trace_lock(directory / RAW, LockPurpose.DIAGNOSTIC_TRACE_PIN) as (fd, _, context):
        token = secrets.token_hex(16)
        write_new(directory / (".pin-" + token), dict(schema=1, run=directory.name,
                  file_identity=signature(os.fstat(fd)), created_unix_ns=time.time_ns(), acquisition=context),
                  durable=True)
        return token


def unpin_trace(directory, token):
    if not re.fullmatch(r"[0-9a-f]{32}", token):
        raise Keep("invalid pin identity")
    directory = Path(directory)
    if not (directory / ('.pin-' + token)).exists():
        from evidence_archive import hold_evidence
        return hold_evidence(directory / RAW, token)
    with trace_lock(directory / RAW, LockPurpose.DIAGNOSTIC_TRACE_PIN) as (fd, parent, _):
        pin = directory / (".pin-" + token)
        value = read_json(pin)
        if not schema_one(value) or value.get("run") != directory.name or value.get("file_identity") != signature(os.fstat(fd)):
            raise Keep("pin and raw trace identities disagree; keep the pin for investigation")
        # A release a power cut undoes leaves the pin, and the trace kept.
        os.unlink(pin.name, dir_fd=parent)


def supporting_evidence(directory, margin):
    archive_names = {RAW + suffix for suffix in ('.gz', '.gz.pending', '.archive.json', '.archive-intent.json')}
    names = {entry.name for entry in Path(directory).iterdir() if entry.name not in archive_names}
    required = {RAW, "observation-summary.json", "observation-provenance.json"}
    if not required <= names or names - KNOWN:
        raise Keep("missing evidence, pin, or unknown file")
    paths = [Path(directory) / name for name in sorted(names - {COMPLETION})] + [Path(margin)]
    return {path.name: dict(identity=signature(owned(path)),
                           sha256=None if path.name == RAW else hashlib.sha256(read_bytes(path)).hexdigest())
            for path in paths}


def successful_source(directory, margin):
    directory = Path(directory)
    match = RUN.fullmatch(directory.name)
    if match is None:
        raise Keep("unknown run name")
    provenance = read_json(directory / "observation-provenance.json")
    result = read_json(margin)
    source = provenance.get("source_fingerprint")
    cases = provenance.get("planned_cases")
    if (not schema_one(provenance) or provenance.get("standing") != "diagnostic_only"
            or provenance.get("workload") != match[1] or not schema_one(result)
            or result.get("kind") != "vm-margins" or result.get("mode") != match[1]
            or result.get("outcome") != "passed" or result.get("standing") != "focused"
            or not isinstance(source, str) or not source
            or source != provenance.get("finished_source_fingerprint")
            or not isinstance(cases, list) or not cases or not all(isinstance(c, str) and c for c in cases)
            or cases != result.get("planned_cases")
            or result.get("selected_case") is not None and not isinstance(result["selected_case"], str)
            or not schema_one(read_json(directory / "observation-summary.json"))):
        raise Keep("no matching successful focused outcome and unchanged source")
    return source, result


def complete_trace(directory, margin):
    """Seal a trace (called only by the producer after final cleanup, never by GC), promising no
    further writes. Runs from before this contract remain protected even after their margins pass.
    """
    directory, margin = Path(directory), Path(margin)
    with trace_lock(directory / RAW, LockPurpose.DIAGNOSTIC_TRACE_COMPLETE) as (fd, _, context):
        source, result = successful_source(directory, margin)
        evidence = supporting_evidence(directory, margin)
        # Nothing is fsynced first: collection deletes on the strength of this
        # receipt only after checking every file's identity and digest again,
        # so evidence a power cut damaged is kept rather than deleted.
        if evidence != supporting_evidence(directory, margin):
            raise Keep("producer evidence changed before completion")
        write_new(directory / COMPLETION, dict(schema=1, contract="sealed_raw_trace_v1",
                  run=directory.name, mode=result["mode"], source_fingerprint=source,
                  completed_unix_ns=time.time_ns(), evidence=evidence, acquisition=context))


PRODUCER = 'observation-producer.json'
PRODUCER_LEASE = '.producer-lease'
OUTCOME = 'observation-outcome.json'
TERMINAL_OUTCOMES = {'passed', 'failed', 'cancelled', 'host-unavailable', 'interrupted'}


class TraceProducer:
    """Run owner acquired before any raw writer starts; only this process writes the raw trace from
    guest observations. No guest may reopen the raw pathname independently.
    """
    def __init__(self, directory):
        from contextlib import ExitStack
        self.directory = Path(directory)
        self.directory.mkdir(parents=True, exist_ok=True)
        self.stack = ExitStack()
        try:
            with directory_fd(self.directory) as parent:
                raw = os.open(RAW, os.O_RDWR | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW | os.O_CLOEXEC, 0o600, dir_fd=parent)
                try:
                    identity = signature(os.fstat(raw))[:2]
                finally:
                    os.close(raw)
                self.fd = os.open(PRODUCER_LEASE, os.O_RDWR | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW | os.O_CLOEXEC, 0o600, dir_fd=parent)
            self.stack.callback(os.close, self.fd)
            held = self.stack.enter_context(held_flock(self.fd, LockMode.EXCLUSIVE,
                blocking=False, purpose=LockPurpose.DIAGNOSTIC_EVIDENCE_WRITER))
            if not held:
                raise Keep('producer lease busy')
            context = acquisition_context(LockPurpose.DIAGNOSTIC_EVIDENCE_WRITER,
                                         LockMode.EXCLUSIVE, LockProvenance.EXCLUSIVE_ACQUISITION)
            write_new(self.directory / PRODUCER, dict(schema=1, contract='trace_producer_v1',
                run=self.directory.name, raw_inode=identity,
                lease_inode=signature(os.fstat(self.fd))[:2], acquisition=context), durable=True)
        except BaseException:
            self.stack.close()
            raise

    def close(self):
        self.stack.close()


def terminal_trace(directory, outcome, *, recovered=False):
    """Record actual terminal outcome after writers and consumers stop (caller must own producer or
    hold its lease for recovery). Recovery may record only interrupted, never passed or failed on a
    dead PID; pins and references remain independent.
    """
    directory = Path(directory)
    if outcome not in TERMINAL_OUTCOMES:
        raise Keep('unknown terminal outcome')
    producer = read_json(directory / PRODUCER)
    if not schema_one(producer) or producer.get('contract') != 'trace_producer_v1' or producer.get('run') != directory.name:
        raise Keep('unknown producer contract')
    declared = dict(schema=1, contract='trace_outcome_v1', run=directory.name,
                    raw_inode=producer['raw_inode'], outcome=outcome)
    declaration = directory / OUTCOME
    if declaration.exists():
        if read_json(declaration) != declared:
            raise Keep('producer outcome disagrees with recorded terminal outcome')
    elif recovered:
        if outcome != 'interrupted':
            raise Keep('recovery has no actual producer outcome')
    else:
        # Readers can delay sealing. Preserve the producer's actual outcome
        # durably before acquiring the raw lock, so recovery never relabels
        # a known failure as an inferred success or interruption.
        write_new(declaration, declared, durable=True)
    with trace_lock(directory / RAW, LockPurpose.DIAGNOSTIC_TRACE_COMPLETE) as (fd, _, context):
        if producer.get('raw_inode') != signature(os.fstat(fd))[:2]:
            raise Keep('producer raw inode changed')
        evidence = {}
        for name in (RAW, 'observation-summary.json', 'observation-provenance.json'):
            path = directory / name
            if path.exists():
                evidence[name] = dict(identity=signature(owned(path)),
                    sha256=None if name == RAW else hashlib.sha256(read_bytes(path)).hexdigest())
        write_new(directory / COMPLETION, dict(schema=1, contract='terminal_raw_trace_v2',
            run=directory.name, outcome=outcome, recovered=recovered,
            evidence=evidence, completed_unix_ns=time.time_ns(), acquisition=context), durable=True)


@contextmanager
def quiescent_trace(directory):
    """Prove future writers ended by kernel lease, never PID liveness. Legacy unsealed runs have
    unknown ownership and remain kept; legacy sealed successes retain v1.
    """
    directory = Path(directory)
    if not (directory / PRODUCER).exists():
        if not (directory / COMPLETION).exists():
            raise Keep('producer completion absent; legacy writer ownership is unknown')
        yield
        return
    producer = read_json(directory / PRODUCER)
    with directory_fd(directory) as parent:
        fd = os.open(PRODUCER_LEASE, os.O_RDONLY | os.O_NOFOLLOW | os.O_CLOEXEC, dir_fd=parent)
    try:
        owned_stat(os.fstat(fd))
        if not schema_one(producer) or producer.get('run') != directory.name or producer.get('contract') != 'trace_producer_v1' or producer.get('lease_inode') != signature(os.fstat(fd))[:2]:
            raise Keep('producer lease ownership unknown')
        with held_flock(fd, LockMode.EXCLUSIVE, blocking=False, purpose=LockPurpose.DIAGNOSTIC_TRACE_COMPLETE) as held:
            if not held:
                raise Keep('producer lease is busy; published acquisition (not current ownership): ' + describe_context(producer['acquisition']))
            if not (directory / COMPLETION).exists():
                outcome = read_json(directory / OUTCOME)['outcome'] if (directory / OUTCOME).exists() else 'interrupted'
                terminal_trace(directory, outcome, recovered=True)
            yield
    finally:
        os.close(fd)
