#!/usr/bin/env python3
"""Diagnostic archival and expiry. Dry run by default.

Archival is lossless: a raw file goes only once its compressed copy is durable
and decompresses to the same bytes. The one deletion of diagnostic content is
the rule SeedDesk's maintainer set (`EXPIRY_DAYS`, `expire_trace`): the raw trace
of a VM run older than 30 days that nothing cites; its summary, provenance,
margins and a receipt stay.
"""
import argparse
from collections import Counter
from contextlib import ExitStack, contextmanager
import hashlib
import json
import os
from pathlib import Path
import re
import secrets
import signal
import subprocess
import time

from diagnostic_lifetime import (
    COMPLETION, RAW, RUN, Keep, directory_fd,
    owned, owned_stat, pin_trace, read_bytes, read_json, signature,
    schema_one, successful_source, supporting_evidence, trace_lock, unpin_trace, write_new,
    PRODUCER, PRODUCER_LEASE, OUTCOME, TERMINAL_OUTCOMES, quiescent_trace,
)
from lock_context import LockMode, LockPurpose, describe_lock, held_flock, publish_exclusive_context
import atomic_file

MIN_AGE_DAYS = 3
#: Raw trace expires once every run file reaches 30 days and is uncited (summary, provenance,
#: margins, receipts stay). Per-mode/scenario history counts only younger runs so retired modes do
#: not keep old traces forever.
EXPIRY_DAYS = 30
EXPIRY_RULE = "raw trace of a run older than 30 days that no retained chat, gate log or document cites"
EXPIRED = ".expired.json"
#: What a run directory may hold for its raw trace to expire: anything else,
#: a pin, a reader, an archive under way or an unknown file, keeps it.
EXPIRY_MEMBERS = {RAW, COMPLETION, PRODUCER, PRODUCER_LEASE, OUTCOME, "observation-summary.json",
                  "observation-provenance.json", "journal-observations.json"}
#: Remembers the component logs whose compression saved no space, by name
#: and exact raw signature, so no pass compresses one of them again.
UNCOMPRESSIBLE = "component-uncompressible.json"
#: Assumed compress-and-verify rate to check if a log fits in remaining pass time. Set to 1/4 of
#: measured idle-disk speed (~255 MiB/s encode, 1,550 MiB/s decode) to leave headroom on a busy
#: disk.
ARCHIVE_BYTES_PER_SECOND = 64 * 1024 * 1024
#: How long before its alarm a pass stops starting a compression it could
#: not finish.
FINISH_MARGIN_SECONDS = 10
KEEP_PER_MODE = 100
KEEP_PER_SCENARIO = 5
MAX_REMOVALS = 100
MAX_REFERENCE = 64 * 1024 * 1024
MAX_JOURNAL = 1024 * 1024 * 1024
#: Past this, a common journal whose every intent is settled is set aside as
#: `events.jsonl.1` and a new one begins; each pass's report keeps its own.
JOURNAL_BYTES = 64 * 1024 * 1024
PASS_SECONDS = 120
#: Removals start only this long into a pass. The rest of `PASS_SECONDS` is
#: for the removal under way to finish in, so a pass its time runs out on
#: ends between two removals, and the schedule continues what it left.
REMOVAL_SECONDS = 90
#: Reference-bearing files are read this much at a time, so none is too
#: large to survey.
SCAN_CHUNK = 16 * 1024 * 1024
REFERENCE_SUFFIXES = (".json", ".jsonl", ".log")
_REFERENCE_CACHE = {}
UUID = re.compile(rb"[0-9a-f]{8}(?:-[0-9a-f]{4}){3}-[0-9a-f]{12}|(?<![0-9a-f])[0-9a-f]{32}(?![0-9a-f])")


def git(root, *arguments):
    environment = {key: value for key, value in os.environ.items() if not key.startswith("GIT_")}
    return subprocess.check_output(["git", "-C", str(root), *arguments], env=environment, stderr=subprocess.PIPE, timeout=10)


def git_path(root, option):
    return Path(os.fsdecode(git(root, "rev-parse", "--path-format=absolute", option)).removesuffix("\n")).resolve(strict=True)


def discover_root(start):
    root = git_path(start, "--show-toplevel")
    common = git_path(root, "--git-common-dir")
    if git_path(root, "--git-dir") != common:
        raise Keep("linked worktrees are protected; select the main checkout explicitly")
    owned(root, directory=True)
    owned(common, directory=True)
    return root


def ensure_directory(path):
    with directory_fd(path.parent) as parent:
        try:
            os.mkdir(path.name, mode=0o700, dir_fd=parent)
        except FileExistsError:
            pass
    owned(path, directory=True)


def settled_run(observations, name):
    """Skip reading evidence when raw trace or producer completion is absent (evidence refuses
    both), scaling survey with removable traces only. No listing cap stops a pass: a 20,000-run cap
    would halt passes permanently (one 4-day period left 10,345 runs).
    """
    for leaf, reason in ((RAW, "raw trace already removed"), (COMPLETION, "producer completion is absent")):
        try:
            os.stat(f"{name}/{leaf}", dir_fd=observations, follow_symlinks=False)
        except FileNotFoundError:
            return reason
        except OSError:
            return None
    return None


def reference_listing(directory, strict=True):
    """Walk each directory once via dir_fd (~0.11s vs ~0.8s per-file root walks for 5,700 files);
    unless strict, unexaminable files are omitted. No entry-count cap: chat dirs hold mostly
    locks/sockets/markers (31,321 entries, 4,245 transcripts/records) which broke passes.
    """
    with directory_fd(directory) as fd:
        identity = os.fstat(fd)
        files = {}
        with os.scandir(fd) as listing:
            for entry in listing:
                if os.path.splitext(entry.name)[1] in REFERENCE_SUFFIXES:
                    try:
                        files[entry.name] = signature(owned_stat(entry.stat(follow_symlinks=False), single_link=False))
                    except (Keep, OSError):
                        if strict:
                            raise
        return (identity.st_dev, identity.st_ino), files


def named_signatures(paths):
    """`signature(owned(path, single_link=False))` of every one of `paths`,
    walking to each directory holding them once rather than once a file."""
    directories = {}
    for path in paths:
        directories.setdefault(os.path.dirname(path), []).append(os.path.basename(path))
    found = {}
    for directory, names in directories.items():
        with directory_fd(directory, require_owner=False) as fd:
            for name in names:
                found[os.path.join(directory, name)] = signature(owned_stat(
                    os.stat(name, dir_fd=fd, follow_symlinks=False), single_link=False))
    return found


def reference_inventory(directories, documents):
    files, memberships = {}, {}
    for directory in directories:
        identity, listed = reference_listing(directory)
        memberships[str(directory)] = (identity, sorted(listed))
        files.update((os.path.join(directory, name), value) for name, value in listed.items())
    files.update(named_signatures(documents))
    return files, memberships


def scan(path, absolute):
    """Return (signature, names_store, run_ids) for path. Reads in overlapping chunks so names
    spanning a chunk boundary are still found without bounding file size.
    """
    with directory_fd(path.parent) as parent:
        fd = os.open(path.name, os.O_RDONLY | os.O_NONBLOCK | os.O_NOFOLLOW | os.O_CLOEXEC, dir_fd=parent)
        try:
            before = signature(owned_stat(os.fstat(fd), single_link=False))
            overlap = max(len(absolute), 36) - 1
            names, store, tail = set(), False, b""
            while chunk := os.read(fd, SCAN_CHUNK):
                data = tail + chunk
                store = store or absolute in data
                names.update(token.decode() for token in UUID.findall(data))
                tail = data[-overlap:]
            if before != signature(os.fstat(fd)) or before != signature(owned(path, single_link=False)):
                raise Keep("evidence changed while being read")
            return before, store, names
        finally:
            os.close(fd)


def surveyed(path, before, absolute):
    cached = _REFERENCE_CACHE.get(path)
    if cached is None or cached[0] != before:
        cached = _REFERENCE_CACHE[path] = scan(Path(path), absolute)
    return cached


def observation_store(root):
    return os.fsencode(root / ".artifacts" / "vm-observations")


def reference_directories(root):
    common = git_path(root, "--git-common-dir")
    return [common / "seeddesk" / leaf for leaf in ("mutator-chats", "mutator-gate-logs")]


def warm_reference_cache(root):
    """Pre-scan reference files without the publication lock, which blocks transcript and gate-log
    writes, so the locked survey only re-reads changed files. Anything unreadable here is decided
    under the lock.
    """
    absolute = observation_store(root)
    for directory in reference_directories(root):
        try:
            _, files = reference_listing(directory, strict=False)
        except (Keep, OSError):
            continue
        for name, before in files.items():
            try:
                surveyed(os.path.join(directory, name), before, absolute)
            except (Keep, OSError):
                pass


def referenced_runs(root):
    """Durable reference survey supplementing (never replacing) completion receipts, reader locks,
    and pins. Snapshots directory memberships and file signatures so any change or error aborts the
    pass; bounded by pass deadline, not read size.
    """
    directories = reference_directories(root)
    tracked = git(root, "ls-files", "-z")
    if len(tracked) > MAX_REFERENCE:
        raise Keep("tracked reference inventory exceeds its bound")
    documents = [os.path.join(root, os.fsdecode(p)) for p in tracked.split(b"\0") if p.endswith(b".md")]
    files, memberships = reference_inventory(directories, documents)
    snapshots = dict(memberships, tracked=hashlib.sha256(tracked).hexdigest())
    found = set()
    absolute = observation_store(root)
    for path, before in files.items():
        before, store, names = surveyed(path, before, absolute)
        snapshots[path] = before
        if store:
            raise Keep("a retained chat or document references this observation store")
        found.update(names)
    # Recheck earlier files as well as the one just read: no mixed snapshot.
    # Each directory is walked to afresh and must be the one listed first.
    again, memberships_again = reference_inventory(directories, documents)
    if memberships_again != memberships:
        raise Keep("reference directory changed")
    if any(snapshots[path] != value for path, value in again.items()):
        raise Keep("reference survey changed")
    if tracked != git(root, "ls-files", "-z"):
        raise Keep("tracked reference inventory changed")
    return found, snapshots


@contextmanager
def reference_lock(root):
    path = git_path(root, "--git-common-dir") / "seeddesk/diagnostic-references.lock"
    with directory_fd(path.parent) as parent:
        fd = os.open(path.name, os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW | os.O_CLOEXEC, 0o600, dir_fd=parent)
        try:
            owned_stat(os.fstat(fd))
            purpose = LockPurpose.DIAGNOSTIC_REFERENCE_PUBLICATION
            with held_flock(fd, LockMode.EXCLUSIVE, blocking=False, purpose=purpose) as held:
                if not held:
                    raise Busy("reference publication is busy")
                publish_exclusive_context(fd, purpose)
                yield
        finally:
            os.close(fd)


class StopPass(Exception):
    """An uncertain reference survey aborts every remaining deletion."""


class PassExpired(StopPass):
    """The pass's own time bound ran out in the middle of its work. It stops
    there like an interruption; what it left is continued all the same."""


class Busy(Keep):
    """Another holder had a lock this pass takes without waiting."""


def stable_survey(root, expected):
    try:
        references, current = referenced_runs(root)
        # New complete references protect their candidate; unrelated new logs
        # and sidecars no longer invalidate every earlier candidate.
        return references
    except (Keep, OSError, ValueError, subprocess.SubprocessError) as error:
        raise StopPass(str(error)) from error


def evidence(root, directory, references, cutoff):
    match = RUN.fullmatch(directory.name)
    if match is None:
        raise Keep("unknown run name")
    owned(directory, directory=True)
    if directory.name.split("-", 1)[1] in references:
        raise Keep("referenced by retained chat or document")
    artifacts = root / "tests" / "vm" / "artifacts"
    owned(artifacts, directory=True)
    margin = root / ".artifacts" / "vm-margins" / directory.name / "margins.json"
    seal = read_json(directory / COMPLETION)
    if seal.get('contract') == 'terminal_raw_trace_v2':
        names = {p.name for p in directory.iterdir()}
        allowed = {RAW, COMPLETION, PRODUCER, PRODUCER_LEASE, OUTCOME, 'observation-summary.json',
                   'observation-provenance.json', 'journal-observations.json'} | {RAW + suffix for suffix in
                   ('.gz', '.gz.pending', '.archive.json', '.archive-intent.json')}
        if names - allowed:
            raise Keep('pin, reader or unknown evidence remains')
        if seal.get('run') != directory.name or seal.get('outcome') not in TERMINAL_OUTCOMES:
            raise Keep('unknown terminal trace outcome')
        supporting = seal.get('evidence', {})
        if RAW not in supporting:
            raise Keep('terminal receipt lacks raw evidence identity')
        for name, value in supporting.items():
            if name not in {RAW, 'observation-summary.json', 'observation-provenance.json'}:
                raise Keep('unknown terminal evidence')
            path = directory / name
            if signature(owned(path)) != value['identity'] or (name != RAW and
                    hashlib.sha256(read_bytes(path)).hexdigest() != value['sha256']):
                raise Keep('terminal evidence changed')
        raw = owned(directory / RAW)
        return dict(path=str(directory / RAW), run=directory.name, mode=match[1],
                    bytes=raw.st_size, allocated_bytes=raw.st_blocks * 512,
                    file_identity=signature(raw), evidence_signatures=supporting,
                    newest_unix_ns=seal['completed_unix_ns'], old_enough=True,
                    selected_case=None, planned_cases=[], source_fingerprint=None,
                    outcome=seal['outcome'], reason='terminal diagnostic trace; preserve all bytes in archive')
    for name in (directory.name, "." + directory.name + ".active", "." + directory.name + ".lease"):
        if os.path.lexists(artifacts / name):
            raise Keep("associated VM evidence or lease remains")
    source, result = successful_source(directory, margin)
    supporting = supporting_evidence(directory, margin)
    seal = read_json(directory / COMPLETION)
    completed = seal.get("completed_unix_ns")
    if (not schema_one(seal) or seal.get("contract") != "sealed_raw_trace_v1"
            or seal.get("run") != directory.name or seal.get("mode") != match[1]
            or seal.get("source_fingerprint") != source or seal.get("evidence") != supporting
            or type(completed) is not int or completed <= 0 or completed > time.time_ns()):
        raise Keep("producer completion is absent, changed or unrecognized")
    supporting[COMPLETION] = dict(identity=signature(owned(directory / COMPLETION)),
                                 sha256=hashlib.sha256(read_bytes(directory / COMPLETION)).hexdigest())
    newest = max(completed, *(v["identity"][6] for v in supporting.values()))
    raw = directory / RAW
    s = owned(raw)
    return dict(path=str(raw), run=directory.name, mode=match[1], bytes=s.st_size,
                allocated_bytes=s.st_blocks * 512, modified_unix_ns=s.st_mtime_ns,
                file_identity=signature(s), evidence_signatures=supporting,
                newest_unix_ns=newest, old_enough=newest < cutoff,
                selected_case=result.get("selected_case"), planned_cases=result["planned_cases"],
                source_fingerprint=source, outcome="passed",
                reason="old sealed successful raw diagnostic trace; summaries and provenance retained")


def expiry_evidence(root, directory, references, expiry_cutoff):
    """Collect expiry proof for directory (all files + margins older than expiry_cutoff, uncited, no
    pins/readers/archives/unknown files or active VM job artifacts). Runs with a producer contract
    must be sealed (quiescent_trace); pre-contract runs are decided by age.
    """
    match = RUN.fullmatch(directory.name)
    if match is None:
        raise Keep("unknown run name")
    owned(directory, directory=True)
    if directory.name.split("-", 1)[1] in references:
        raise Keep("referenced by retained chat or document")
    artifacts = root / "tests" / "vm" / "artifacts"
    for name in (directory.name, "." + directory.name + ".active", "." + directory.name + ".lease"):
        if os.path.lexists(artifacts / name):
            raise Keep("associated VM evidence or lease remains")
    with directory_fd(directory) as fd, os.scandir(fd) as listing:
        names = sorted(entry.name for entry in listing)
    if RAW not in names:
        raise Keep("raw trace already removed")
    if set(names) - EXPIRY_MEMBERS:
        raise Keep("pin, reader, archive or unknown evidence remains")
    if PRODUCER in names and COMPLETION not in names:
        raise Keep("producer completion is absent")
    # Only the raw trace is removed, and never one with another link.
    entries = {name: signature(owned(directory / name, single_link=name == RAW)) for name in names}
    margin = root / ".artifacts" / "vm-margins" / directory.name / "margins.json"
    if os.path.lexists(margin):
        entries["margins.json"] = signature(owned(margin))
    # Modification and status change alike: a file written, renamed or
    # linked within the window is recent.
    newest = max(max(value[6], value[7]) for value in entries.values())
    if newest >= expiry_cutoff:
        raise Keep("run younger than 30 days")
    raw = entries[RAW]
    return dict(path=str(directory / RAW), run=directory.name, mode=match[1], bytes=raw[5],
                allocated_bytes=owned(directory / RAW).st_blocks * 512, file_identity=raw,
                evidence_signatures=entries, newest_unix_ns=newest, sealed=COMPLETION in names,
                producer=PRODUCER in names, reason=EXPIRY_RULE)


def plan(root):
    cutoff = time.time_ns() - MIN_AGE_DAYS * 86400 * 10**9
    expiry_cutoff = time.time_ns() - EXPIRY_DAYS * 86400 * 10**9
    observations = root / ".artifacts" / "vm-observations"
    if not os.path.lexists(observations):
        return [], [], [], (cutoff, expiry_cutoff), None
    common = git_path(root, "--git-common-dir")
    for path in (root, common, common / "seeddesk", root / ".artifacts", observations,
                 root / "tests", root / "tests" / "vm",
                 root / "tests" / "vm" / "artifacts"):
        owned(path, directory=True)
    warm_reference_cache(root)
    with reference_lock(root):
        references, survey = referenced_runs(root)
    rows, kept, expiries = [], [], []
    with directory_fd(observations) as listing:
        with os.scandir(listing) as found:
            names = sorted(entry.name for entry in found)
        for name in names:
            settled = settled_run(listing, name)
            if settled == "raw trace already removed":
                kept.append(dict(run=name, reason=settled))
                continue
            try:
                expiries.append(expiry_evidence(root, observations / name, references, expiry_cutoff))
                continue
            except (Keep, OSError, ValueError, TypeError, KeyError):
                # Not by age: what compression's own rules say decides.
                pass
            if settled is not None:
                kept.append(dict(run=name, reason=settled))
                continue
            try:
                rows.append(evidence(root, observations / name, references, cutoff))
            except StopPass:
                raise
            except (Keep, OSError, ValueError, TypeError, KeyError) as error:
                kept.append(dict(run=name, reason=str(error)))
    modes, scenarios = Counter(), Counter()
    candidates = []
    for row in sorted(rows, key=lambda r: (r["newest_unix_ns"], r["run"]), reverse=True):
        # The history kept per mode and scenario counts only runs within
        # the expiry window, so a mode no longer run keeps no old traces.
        recent = row["newest_unix_ns"] >= expiry_cutoff
        scenario = (row["mode"], row["selected_case"], tuple(row["planned_cases"]))
        if recent:
            modes[row["mode"]] += 1
            scenarios[scenario] += 1
        reason = (None if row["outcome"] != "passed" or row["source_fingerprint"] is None else
                  "recent run" if not row["old_enough"] else
                  "retained recent mode history" if recent and modes[row["mode"]] <= KEEP_PER_MODE else
                  "retained scenario history" if recent and scenarios[scenario] <= KEEP_PER_SCENARIO else
                  "small trace" if row["bytes"] < 1024 * 1024 else None)
        if reason:
            kept.append(dict(run=row["run"], reason=reason))
        else:
            candidates.append(row)
    return candidates, expiries, kept, (cutoff, expiry_cutoff), survey


def component_segments(directory):
    """Return raw component logs and signatures sorted largest allocation first so pass budgets
    reclaim large logs instead of starving behind small front-of-alphabet logs.
    """
    found = []
    for path in directory.iterdir():
        if not re.fullmatch(r'[A-Za-z0-9-]+-[0-9a-f]{32}\.log', path.name):
            continue
        try:
            info = path.lstat()
        except FileNotFoundError:
            continue
        found.append((info.st_blocks, path.name, path, signature(info)))
    found.sort(key=lambda row: (-row[0], row[1]))
    return [(path, identity) for _, _, path, identity in found]


def uncompressible_record(store):
    """The component logs whose compression saved no space, by name, with
    the exact raw signature it was tried on; an unreadable record is empty."""
    if store is None:
        return {}
    try:
        value = read_json(store / UNCOMPRESSIBLE)
    except (FileNotFoundError, Keep, OSError, ValueError):
        return {}
    logs = value.get('logs') if schema_one(value) else None
    return dict(logs) if isinstance(logs, dict) else {}


def boot_time_ns():
    with open('/proc/stat', 'rb') as stream:
        for line in stream:
            if line.startswith(b'btime '):
                return int(line.split()[1]) * 10**9
    raise Keep('boot time unavailable')


def open_paths(directory):
    """Every path below `directory` some other process holds open now, as
    its descriptor links name it. A process this account cannot inspect has
    nothing of this account's 0600 logs open but by root's hand."""
    prefix = str(directory) + '/'
    found = set()
    own = str(os.getpid())
    for pid in os.listdir('/proc'):
        if not pid.isdigit() or pid == own:
            continue
        try:
            descriptors = os.listdir(f'/proc/{pid}/fd')
        except OSError:
            continue
        for descriptor in descriptors:
            try:
                target = os.readlink(f'/proc/{pid}/fd/{descriptor}')
            except OSError:
                continue
            if target.startswith(prefix):
                found.add(target)
    return found


def archive_components(root, apply, deadline=None, store=None, finish_by=None):
    """Archive leased component logs (and pre-record logs whose mtime/ctime predates current boot
    with no open fds) after durable verified compression via archive_locked. Logs exceeding
    finish_by wait for another pass; uncompressible logs are cached in store by exact signature to
    avoid repeating 3 surveys and syncs.
    """
    from evidence_archive import archive_locked
    directory = git_path(root, '--git-common-dir') / 'seeddesk/component-logs'
    result = dict(archived_files=0, saved_allocated_bytes=0, kept_reasons=Counter())
    if not directory.exists():
        return result
    owned(directory, directory=True)
    warm_reference_cache(root)
    completed = 0
    tried = uncompressible_record(store)
    segments = component_segments(directory)
    present = {path.name for path, _ in segments}
    remembered = {name: value for name, value in tried.items() if name in present}
    for path, identity in segments:
        if remembered.get(path.name) == identity:
            result['kept_reasons']['compression saved no space'] += 1
            continue
        if completed >= MAX_REMOVALS or deadline is not None and time.monotonic() >= deadline:
            # Continue within minutes only when this pass completed at least one
            # component log; otherwise wait for the cadence rather than looping.
            if completed:
                result['unfinished'] = 'budget'
            break
        needs = identity[5] / ARCHIVE_BYTES_PER_SECOND
        if apply and finish_by is not None and time.monotonic() + needs > finish_by:
            # Its compression and verification would outlast the pass's
            # bound and start over next time. A pass with more time left
            # takes it, unless none could.
            if needs > PASS_SECONDS - FINISH_MARGIN_SECONDS:
                result['kept_reasons']['too large to compress within one pass'] += 1
            else:
                result['kept_reasons']['too large for the rest of this pass'] += 1
                if completed:
                    result['unfinished'] = 'budget'
            continue
        try:
            marker = path.with_name(path.name + '.writer.json')
            try:
                contract = read_json(marker)
            except FileNotFoundError:
                contract = None
            if contract is not None:
                marker_identity = signature(owned(marker))
                if (not schema_one(contract) or not re.fullmatch('[0-9a-f]{32}', str(contract.get('stream', '')))
                        or type(contract.get('sequence')) is not int or contract['sequence'] < 0):
                    raise Keep('incomplete component writer contract')
                if contract.get('contract') != 'component_segment_v1' or contract.get('source') != path.name:
                    raise Keep('unknown component writer contract')
            elif max(identity[6], identity[7]) >= boot_time_ns():
                raise Keep('log without a writer record written during the current boot; its writer may live')
            with trace_lock(path, LockPurpose.DIAGNOSTIC_TRACE_RETIRE) as (fd, _, _):
                if contract is not None and contract.get('inode') != signature(os.fstat(fd))[:2]:
                    raise Keep('component writer inode changed')
                if contract is None and signature(os.fstat(fd)) != identity:
                    raise Keep('log without a writer record changed since it was listed')
                def validate():
                    if contract is not None:
                        if signature(owned(marker)) != marker_identity or read_json(marker) != contract:
                            raise Keep('component writer contract changed')
                    elif str(path) in open_paths(directory):
                        raise Keep('a process has the log without a writer record open')
                    references, _ = referenced_runs(root)
                    name = path.stem.rsplit('-', 1)[-1]
                    if name in references or any(directory.glob(path.name + '.hold-*')):
                        raise Keep('component evidence is referenced or held')
                if not apply:
                    validate()
                if apply:
                    # Compression validates before it starts and again under
                    # the publication lock before the raw retires.
                    archived = archive_locked(path, fd, validate, publication=lambda: reference_lock(root))
                    result['archived_files'] += int(archived['archived'])
                    result['saved_allocated_bytes'] += archived['saved_allocated_bytes']
                    if not archived['archived']:
                        # The raw stayed as it was: the same bytes compress
                        # to the same size, so trying again saves nothing.
                        remembered[path.name] = signature(os.fstat(fd))
                        result['kept_reasons']['compression saved no space'] += 1
                    completed += 1
        except (Keep, OSError, ValueError) as error:
            result['kept_reasons'][str(error)] += 1
    if apply and store is not None and remembered != tried:
        atomic_file.write_text(store / UNCOMPRESSIBLE, json.dumps(dict(schema=1, logs=remembered), sort_keys=True))
    return result


def recover_trace_producers(root):
    observations = root / '.artifacts/vm-observations'
    if not observations.exists():
        return
    owned(observations, directory=True)
    for directory in observations.iterdir():
        if not RUN.fullmatch(directory.name) or not (directory / PRODUCER).exists() or (directory / COMPLETION).exists():
            continue
        try:
            with quiescent_trace(directory):
                pass
        except (Keep, OSError, ValueError):
            # Busy/unknown ownership retains the raw file and all pins.
            continue


def append(output, value):
    try:
        path = getattr(output, "audit_path", None)
        if path is not None and signature(owned(path)) != signature(os.fstat(output.fileno())):
            raise Keep("audit file pathname changed")
        # Flushed, not fsynced: the audit records what a pass removed, and a
        # power cut that takes its last lines leaves nothing to undo. Syncing
        # every line made the root filesystem commit its journal each time.
        output.write(json.dumps(value, sort_keys=True) + "\n")
        output.flush()
        if path is not None and signature(owned(path)) != signature(os.fstat(output.fileno())):
            raise Keep("audit file pathname changed after writing")
    except (Keep, OSError) as error:
        raise StopPass(f"audit write failed: {error}") from error


@contextmanager
def pass_lock(store):
    with directory_fd(store) as parent:
        fd = os.open("pass.lock", os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW | os.O_CLOEXEC, 0o600, dir_fd=parent)
        try:
            owned_stat(os.fstat(fd))
            with held_flock(fd, LockMode.EXCLUSIVE, blocking=False, purpose=LockPurpose.DIAGNOSTIC_CLEANUP_PASS) as held:
                if not held:
                    raise Busy(f"another cleanup pass is busy; requested purpose={LockPurpose.DIAGNOSTIC_CLEANUP_PASS.value}; {describe_lock(store / 'pass.lock')}")
                publish_exclusive_context(fd, LockPurpose.DIAGNOSTIC_CLEANUP_PASS)
                yield
        finally:
            os.close(fd)


@contextmanager
def audit_log(path):
    with directory_fd(path.parent) as parent:
        fd = os.open(path.name, os.O_WRONLY | os.O_APPEND | os.O_CREAT | os.O_NOFOLLOW | os.O_CLOEXEC, 0o600, dir_fd=parent)
        with os.fdopen(fd, "a", encoding="utf-8") as output:
            owned_stat(os.fstat(fd))
            output.audit_path = path
            yield output


def unsettled(journal):
    """The intents in `journal` that no outcome or reconciliation follows."""
    pending = {}
    for line in read_bytes(journal, MAX_JOURNAL).splitlines():
        event = json.loads(line)
        if not isinstance(event, dict):
            raise Keep("audit journal has an unknown record")
        if event.get("event") == "will_remove":
            pending[event["removal_id"]] = event
        elif event.get("event") in ("removed", "kept_after_intent", "reconciled"):
            if event.get("reconciliation_outcome") != "uninspectable":
                pending.pop(event["removal_id"], None)
    return pending


def set_aside_settled_journal(journal):
    """Rotate common journal past JOURNAL_BYTES to events.jsonl.1 only when every intent is settled
    (the next pass reconciles from it; pass reports keep their own events). Unreadable journals stay
    put for reconciliation to refuse.
    """
    try:
        if owned(journal).st_size <= JOURNAL_BYTES or unsettled(journal):
            return
        with directory_fd(journal.parent) as parent:
            os.replace(journal.name, journal.name + ".1", src_dir_fd=parent, dst_dir_fd=parent)
    except FileNotFoundError:
        return
    except (Keep, OSError, ValueError):
        return


def reconcile(journal, record):
    """Never turn a missing leaf into a claimed successful unlink after a crash."""
    if not journal.exists():
        return
    for intent in unsettled(journal).values():
        path = Path(intent["path"])
        try:
            current = signature(owned(path))
            outcome = "present_unchanged" if current == intent["file_identity"] else "present_changed"
        except FileNotFoundError:
            outcome = "absent_unconfirmed"
        except StopPass:
            raise
        except (Keep, OSError):
            outcome = "uninspectable"
        record(dict(event="reconciled", reconciled_unix_ns=time.time_ns(),
                    reconciliation_outcome=outcome, **{k: v for k, v in intent.items() if k != "event"}))
        if outcome == "uninspectable":
            raise Keep("an interrupted removal cannot be inspected")


def expire_trace(root, row, survey, expiry_cutoff, record, removed):
    """Remove expired raw trace under raw inode lock (plus producer lease if sealed) and hold
    reference-publication lock across the final survey and unlink so concurrent citations keep it.
    Leaves a receipt beside summary, provenance, and margins; returns True once gone.
    """
    path = Path(row["path"])
    directory = path.parent
    with ExitStack() as held:
        if row["producer"] or row["sealed"]:
            held.enter_context(quiescent_trace(directory))
        fd, parent, acquisition = held.enter_context(trace_lock(path, LockPurpose.DIAGNOSTIC_TRACE_RETIRE))
        if signature(os.fstat(fd)) != row["file_identity"]:
            raise Keep("raw trace changed after planning")
        intent = dict(**row, removal_id=secrets.token_hex(16), root=str(root),
                      intent_unix_ns=time.time_ns(), acquisition=acquisition)
        record(dict(event="will_remove", **intent))
        with reference_lock(root):
            references = stable_survey(root, survey)
            try:
                current = expiry_evidence(root, directory, references, expiry_cutoff)
            except Keep as error:
                record(dict(event="kept_after_intent", kept_reason=str(error), kept_unix_ns=time.time_ns(), **intent))
                raise
            if (current != row or signature(os.fstat(fd)) != row["file_identity"]
                    or signature(os.fstat(parent))[:2] != signature(owned(directory, directory=True))[:2]):
                record(dict(event="kept_after_intent", kept_reason="evidence changed before unlink",
                            kept_unix_ns=time.time_ns(), **intent))
                raise Keep("evidence changed during the final reference survey")
            write_new(directory / (RAW + EXPIRED), dict(
                schema=1, contract="expired_raw_trace_v1", run=row["run"], source=RAW,
                source_identity=row["file_identity"], bytes=row["bytes"], newest_unix_ns=row["newest_unix_ns"],
                expiry_days=EXPIRY_DAYS, rule=EXPIRY_RULE,
                expired_unix_ns=time.time_ns()), durable=True)
            os.unlink(RAW, dir_fd=parent)
            os.fsync(parent)
    completion = dict(event="removed", expired=True, removed_unix_ns=time.time_ns(), **intent)
    record(completion)
    append(removed, completion)
    return True


def run_pass(root, report, store, apply=False, reviewed_plan=None, deadline=None):
    """One bounded pass; from `deadline`, a `time.monotonic()` moment, it
    starts no further removal."""
    _REFERENCE_CACHE.clear()
    result = dict(applied=apply, archived_files=0, saved_allocated_bytes=0, removed_files=0, removed_allocated_bytes=0, skipped_files=0)
    left, out_of_time, stopped = 0, False, None
    with pass_lock(store):
        set_aside_settled_journal(store / "events.jsonl")
        with audit_log(store / "events.jsonl") as journal, audit_log(report / "events.jsonl") as events, audit_log(report / "removed-files.jsonl") as removed:
            def record(value):
                append(journal, value)
                append(events, value)
            try:
                record(dict(event="started", root=str(root), report=str(report), started_unix_ns=time.time_ns()))
                reconcile(store / "events.jsonl", record)
                # Component logs take at most the first half of the time
                # removals may start in, so the VM traces always get the
                # rest: previously the logs took all of it, every pass.
                component_deadline = (None if deadline is None else
                                      time.monotonic() + max(0.0, deadline - time.monotonic()) / 2)
                finish_by = (None if deadline is None else
                             deadline + PASS_SECONDS - REMOVAL_SECONDS - FINISH_MARGIN_SECONDS)
                result['component_logs'] = archive_components(root, apply and reviewed_plan is None,
                                                              component_deadline, store, finish_by)
                if result['component_logs'].get('unfinished'):
                    result['unfinished'] = result['component_logs']['unfinished']
                if apply:
                    recover_trace_producers(root)
                candidates, expiries, kept, (cutoff, expiry_cutoff), survey = plan(root)
                if reviewed_plan:
                    reviewed = read_json(reviewed_plan)
                    if not schema_one(reviewed) or reviewed.get("root") != str(root):
                        raise Keep("reviewed plan belongs to another checkout or schema")
                    previous = {row["path"]: row for row in reviewed["candidates"]}
                    candidates = [row for row in candidates if row == previous.get(row["path"])]
                    previous = {row["path"]: row for row in reviewed.get("expiries", [])}
                    expiries = [row for row in expiries if row == previous.get(row["path"])]
                document = dict(schema=1, root=str(root), created_unix_ns=time.time_ns(),
                                min_age_days=MIN_AGE_DAYS, expiry_days=EXPIRY_DAYS, keep_per_mode=KEEP_PER_MODE,
                                keep_per_scenario=KEEP_PER_SCENARIO, candidates=candidates, expiries=expiries,
                                kept=kept)
                write_new(report / "plan.json", document)
                result.update(candidate_files=len(candidates), candidate_allocated_bytes=sum(r["allocated_bytes"] for r in candidates),
                              expiry_files=len(expiries), expiry_allocated_bytes=sum(r["allocated_bytes"] for r in expiries),
                              kept_reasons=dict(Counter(r["reason"] for r in kept)))
                left = len(candidates) + len(expiries) if apply else 0
                # Removal by age first: it frees the whole trace at the cost
                # of one reference survey, where compression takes several.
                work = [(expire_trace, row) for row in expiries] + [(None, row) for row in candidates]
                for expire, row in work[:MAX_REMOVALS] if apply else []:
                    if deadline is not None and time.monotonic() >= deadline:
                        out_of_time = True
                        break
                    # Survey errors escape this loop and stop the WHOLE pass.
                    path = Path(row["path"])
                    if expire is not None:
                        try:
                            if expire(root, row, survey, expiry_cutoff, record, removed):
                                result["removed_files"] += 1
                                result["removed_allocated_bytes"] += row["allocated_bytes"]
                        except (Keep, FileNotFoundError) as error:
                            result["skipped_files"] += 1
                            if isinstance(error, Busy):
                                result['unfinished'] = 'busy'
                            record(dict(event="kept", path=str(path), reason=str(error)))
                        left -= 1
                        continue
                    try:
                        with quiescent_trace(path.parent), trace_lock(path, LockPurpose.DIAGNOSTIC_TRACE_RETIRE) as (fd, parent, acquisition):
                            references = stable_survey(root, survey)
                            current = evidence(root, path.parent, references, cutoff)
                            if current != row or signature(os.fstat(fd)) != row["file_identity"]:
                                raise Keep("file or supporting evidence changed after planning")
                            intent = dict(**row, removal_id=secrets.token_hex(16), root=str(root),
                                          intent_unix_ns=time.time_ns(), acquisition=acquisition)
                            record(dict(event="will_remove", **intent))
                            # Intent is recorded before the last checks. Pins cooperate
                            # with this raw inode lock; arbitrary edits are rechecked.
                            if evidence(root, path.parent, references, cutoff) != row or signature(os.fstat(parent)) != signature(owned(path.parent, directory=True)):
                                record(dict(event="kept_after_intent", kept_reason="evidence changed before unlink", kept_unix_ns=time.time_ns(), **intent))
                                raise Keep("evidence or parent changed before unlink")
                            references = stable_survey(root, survey)
                            if evidence(root, path.parent, references, cutoff) != row or signature(os.fstat(fd)) != row["file_identity"] or signature(os.fstat(parent)) != signature(owned(path.parent, directory=True)):
                                record(dict(event="kept_after_intent", kept_reason="evidence changed before unlink", kept_unix_ns=time.time_ns(), **intent))
                                raise Keep("evidence changed during the final reference survey")
                            from evidence_archive import archive_locked
                            def validate():
                                references = stable_survey(root, survey)
                                if evidence(root, path.parent, references, cutoff) != row:
                                    raise Keep('reference or supporting evidence changed during compression')
                            archived = archive_locked(path, fd, validate, publication=lambda: reference_lock(root))
                            completion = dict(event="removed", raw_retirement_only=True, archive=archived,
                                              removed_unix_ns=time.time_ns(), **intent)
                            record(completion)
                            append(removed, completion)
                            result["archived_files"] += int(archived['archived'])
                            result["saved_allocated_bytes"] += archived['saved_allocated_bytes']
                    except (Keep, FileNotFoundError) as error:
                        # Whole-pass failures use StopPass and cannot land here.
                        result["skipped_files"] += 1
                        if isinstance(error, Busy):
                            result['unfinished'] = 'busy'
                        record(dict(event="kept", path=str(path), reason=str(error)))
                    left -= 1
            except (StopPass, Keep, OSError, ValueError, TypeError, KeyError, subprocess.SubprocessError, KeyboardInterrupt) as error:
                stopped = error
                out_of_time = isinstance(error, PassExpired)
                result["stopped_conservatively"] = str(error) or "interrupted"
                if isinstance(error, Busy):
                    result["unfinished"] = "busy"
                record(dict(event="stopped_conservatively", reason=result["stopped_conservatively"]))
            if left and (result["archived_files"] or result["removed_files"]) and (stopped is None or out_of_time):
                # Set unfinished="budget" so the scheduler resumes within minutes when eligible
                # traces remain past cap/time and progress occurred. Passes that removed nothing,
                # hit an interruption, or had an uncertain survey wait for the normal cadence.
                result.update(unfinished="budget", budget="time" if out_of_time else "removals")
            record(dict(event="finished", finished_unix_ns=time.time_ns(), **result))
    write_new(report / "summary.json", result)
    return result


def main(arguments=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument("--root", type=Path, help="owning main checkout or subdirectory; default: Git discovery")
    parser.add_argument("--report-dir", type=Path, help="new report directory outside the checkout; default: common Git cleanup store")
    parser.add_argument("--apply", action="store_true")
    parser.add_argument("--reviewed-plan", type=Path)
    parser.add_argument("--pin", metavar="RUN")
    parser.add_argument("--unpin", nargs=2, metavar=("RUN", "TOKEN"))
    args = parser.parse_args(arguments)
    try:
        root = discover_root(args.root or Path.cwd())
    except (Keep, OSError, subprocess.SubprocessError) as error:
        parser.error(str(error) if isinstance(error, Keep) else "cannot discover an owned main Git checkout")
    def interrupted(_signum, _frame):
        raise StopPass("cleanup interrupted")
    def expired(_signum, _frame):
        raise PassExpired("cleanup's bounded pass expired")
    handlers = {signal.SIGTERM: interrupted, signal.SIGINT: interrupted, signal.SIGALRM: expired}
    old_handlers = {s: signal.signal(s, handler) for s, handler in handlers.items()}
    signal.alarm(PASS_SECONDS)
    deadline = time.monotonic() + REMOVAL_SECONDS
    try:
        os.nice(10)
        if args.pin or args.unpin:
            run = args.pin or args.unpin[0]
            if not RUN.fullmatch(run) or args.apply or args.reviewed_plan or args.pin and args.unpin:
                parser.error("pin operations require one valid run and cannot apply cleanup")
            directory = root / ".artifacts" / "vm-observations" / run
            if args.pin:
                print(json.dumps(dict(run=run, pin=pin_trace(directory))))
            else:
                unpin_trace(directory, args.unpin[1])
                print(json.dumps(dict(run=run, pin_released=args.unpin[1])))
            return 0
        store = git_path(root, "--git-common-dir") / "seeddesk" / "diagnostic-cleanup"
        ensure_directory(store.parent)
        ensure_directory(store)
        report = args.report_dir.absolute() if args.report_dir else store / secrets.token_hex(16)
        if args.report_dir and (report == root or root in report.resolve().parents):
            parser.error("explicit report directory must be outside the checkout")
        with directory_fd(report.parent, require_owner=False) as parent:
            os.mkdir(report.name, mode=0o700, dir_fd=parent)
        owned(report, directory=True)
        result = run_pass(root, report, store, args.apply, args.reviewed_plan, deadline)
        print(json.dumps(dict(report=str(report), **result), indent=2, sort_keys=True))
        return 1 if "stopped_conservatively" in result else 0
    except (StopPass, Keep, OSError, ValueError, subprocess.SubprocessError) as error:
        stopped = dict(stopped_conservatively=str(error))
        if isinstance(error, Busy):
            stopped.update(unfinished="busy")
        print(json.dumps(stopped))
        return 1
    finally:
        signal.alarm(0)
        for number, handler in old_handlers.items():
            signal.signal(number, handler)


if __name__ == "__main__":
    raise SystemExit(main())
