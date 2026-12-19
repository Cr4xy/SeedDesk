#!/usr/bin/env python3
"""Bounded collection of owned generated caches. Never infer use from file age."""
from contextlib import contextmanager
from collections import Counter
import argparse
import hashlib
import math
import json
import os
from pathlib import Path
import re
import secrets
import signal
import stat
import subprocess
import time

from diagnostic_lifetime import Keep, directory_fd, owned, owned_stat, read_bytes, signature
from diagnostic_cleanup import git_path
from lock_context import (LockMode, LockPurpose, acquire_flock, publish_exclusive_context, describe_lock,
                          release_flock)

#: Units one runtime or targets pass removes. The objects collector lifts it
#: (`Report.removal_cap`): a compiler object is recreated by compiling, and
#: a hundred a pass left 45,528 objects of ~182 GiB waiting.
MAX_REMOVALS = 100
#: A pass's result names this many units; the audit names every one. The
#: scheduler reads `unfinished` back out of the last 256 KiB of a pass's
#: output, which a line naming every removal would outgrow.
MAX_OUTCOMES = 100
GRACE = 30 * 86400
#: Rotation threshold for audit logs (rotates to <name>.1). Nothing reads audits back, so size must
#: rotate rather than abort a pass and leave the compiler store uncollected.
AUDIT_BYTES = 64 * 1024 * 1024
HEX = re.compile(r"[0-9a-f]{64}\Z")
IDENTITY = re.compile(r"[0-9a-f]{32}\Z")


def entries(path):
    """Return every entry of owned directory `path` sorted and uncapped; a pass's time budget bounds
    work rather than a fixed entry cap that would halt large surveys.
    """
    owned(path, directory=True)
    return sorted(path.iterdir())


def document(path, maximum=4 * 1024 * 1024):
    return json.loads(read_bytes(path, maximum))


#: What `recorded` returns for a record that is not there, for a reader that
#: must tell it apart from one that decodes to JSON `null`: that one said
#: something unexpected, and a `None` default would read it as missing.
MISSING = object()


def recorded(path, default, maximum=4 * 1024 * 1024):
    """Read record written by atomic(), or default if absent (unfsynced, so power-cut
    truncation/empty acts as missing). Unexpected decoded JSON is refused; pass MISSING so JSON null
    is refused rather than treated as absent.
    """
    try:
        return document(path, maximum)
    except FileNotFoundError:
        return default
    except (json.JSONDecodeError, UnicodeDecodeError):
        return default


def atomic(path, value):
    """Atomically replace bookkeeping via rename without fsync; readers treat power-cut loss as
    missing (recorded). Omitting fsync avoids committing the root filesystem journal with all
    pending writers several times per build.
    """
    temporary = path.with_name('.pending-' + secrets.token_hex(16))
    try:
        with temporary.open('x') as stream:
            json.dump(value, stream, sort_keys=True)
        temporary.replace(path)
    finally:
        temporary.unlink(missing_ok=True)


class _WaitExpired(Exception):
    """The bounded wait for an exclusive lock ran out."""


_waiting = False


def _wait_expired(_signal, _frame):
    if _waiting:
        raise _WaitExpired


def acquire_exclusive_within(fd, purpose, seconds):
    """Wait in-kernel for exclusive flock up to seconds via one-shot SIGALRM (no polling); False
    guarantees lock is released even if timer fires right after kernel grant. Single-threaded
    SIGALRM owners (collector passes) only.
    """
    global _waiting
    if acquire_flock(fd, LockMode.EXCLUSIVE, blocking=False, purpose=purpose):
        return True
    if seconds <= 0:
        return False
    previous = signal.signal(signal.SIGALRM, _wait_expired)
    try:
        try:
            _waiting = True
            signal.setitimer(signal.ITIMER_REAL, seconds)
            acquire_flock(fd, LockMode.EXCLUSIVE, blocking=True, purpose=purpose)
            _waiting = False
            held = True
        except _WaitExpired:
            _waiting = False
            release_flock(fd)
            held = False
        signal.setitimer(signal.ITIMER_REAL, 0)
    finally:
        _waiting = False
        signal.setitimer(signal.ITIMER_REAL, 0)
        signal.signal(signal.SIGALRM, previous)
    return held


@contextmanager
def exclusive(path, purpose, create=False, wait=0.0):
    """Acquire an exclusive flock on path (waiting in-kernel up to wait seconds) or raise Keep as a
    busy lock.
    """
    with directory_fd(path.parent) as parent:
        fd = os.open(path.name, os.O_RDWR | os.O_NOFOLLOW | os.O_CLOEXEC |
                     (os.O_CREAT if create else 0), 0o600, dir_fd=parent)
        try:
            owned_stat(os.fstat(fd))
            if wait > 0:
                held = acquire_exclusive_within(fd, purpose, wait)
            else:
                held = acquire_flock(fd, LockMode.EXCLUSIVE, blocking=False, purpose=purpose)
            try:
                if not held:
                    raise Keep(f"busy lock: {purpose.value}; {describe_lock(path)}")
                publish_exclusive_context(fd, purpose)
                named = os.stat(path.name, dir_fd=parent, follow_symlinks=False)
                if (named.st_dev, named.st_ino) != (os.fstat(fd).st_dev, os.fstat(fd).st_ino):
                    raise Keep('lock pathname changed')
                yield fd
            finally:
                if held:
                    release_flock(fd)
        finally:
            os.close(fd)


def open_audit(path, length):
    """Open audit path for appending length bytes, rotating past AUDIT_BYTES. Only renames the log
    this process found full; if another pass rotated first, appends to the new log.
    """
    flags = os.O_WRONLY | os.O_APPEND | os.O_CREAT | os.O_NOFOLLOW | os.O_CLOEXEC
    fd = os.open(path, flags, 0o600)
    try:
        info = owned_stat(os.fstat(fd))
        if info.st_size == 0 or info.st_size + length <= AUDIT_BYTES:
            return fd
    except BaseException:
        os.close(fd)
        raise
    os.close(fd)
    with directory_fd(path.parent) as parent:
        named = os.stat(path.name, dir_fd=parent, follow_symlinks=False)
        if (named.st_dev, named.st_ino) == (info.st_dev, info.st_ino):
            os.replace(path.name, path.name + '.1', src_dir_fd=parent, dst_dir_fd=parent)
    fd = os.open(path, flags, 0o600)
    try:
        owned_stat(os.fstat(fd))
    except BaseException:
        os.close(fd)
        raise
    return fd


class Report:
    def __init__(self, apply=False, seconds=90):
        self.apply = apply
        self.deadline = time.monotonic() + seconds
        self.reasons = Counter()
        self.bytes = Counter()
        self.seen = set()
        self.removed = 0
        self.removal_cap = MAX_REMOVALS
        self.outcomes = []
        self.omitted_outcomes = 0
        self.audit = None
        self.budgets = []
        # Bookkeeping records retired without an audit line each: references
        # whose consumer no longer links their object and idle compilation
        # records. They never count against the removal cap.
        self.retired = Counter()
        # Why the pass stopped before its work was done, for the scheduler:
        # 'budget' when the time or removal budget ran out, 'busy' when an
        # exclusive lock stayed held, 'retry' for uncertain bundle evidence.
        self.unfinished = None
        # How many times `check` found the budget spent, for a caller that
        # must know whether a part of the pass ran to its end.
        self.exhausted = 0

    def record(self, event, **fields):
        if self.audit is None:
            return
        data = (json.dumps(dict(event=event, at=time.time(), **fields), sort_keys=True) + '\n').encode()
        fd = open_audit(self.audit, len(data))
        try:
            # Unfsynced: a power cut losing trailing audit lines only leaves units kept or already
            # gone, never removed without cause, and per-line fsync committed the filesystem journal
            # once per event.
            while data:
                data = data[os.write(fd, data):]
        finally:
            os.close(fd)

    def intent(self, store, unit, info=None):
        identity = secrets.token_hex(16)
        self.record('will_remove', removal=identity, store=store, unit=unit,
                    inode=signature(info) if info is not None else None)
        return identity

    def finish(self, identity, allocated_bytes):
        self.record('removed', removal=identity, allocated_bytes=allocated_bytes)

    def outcome(self, **fields):
        if len(self.outcomes) < MAX_OUTCOMES:
            self.outcomes.append(fields)
        else:
            self.omitted_outcomes += 1

    def check(self):
        if (time.monotonic() >= self.deadline
                or self.removal_cap is not None and self.removed >= self.removal_cap):
            self.unfinished = self.unfinished or 'budget'
            self.exhausted += 1
            raise Keep("pass budget reached")

    def retain(self, reason, info=None):
        self.reasons[reason] += 1
        if info is not None and (info.st_dev, info.st_ino) not in self.seen:
            self.seen.add((info.st_dev, info.st_ino))
            self.bytes[reason] += info.st_blocks * 512

    def retain_tree(self, reason, path):
        self.reasons[reason] += 1
        count = 0
        for directory, children, files in os.walk(path, followlinks=False):
            self.check()
            for name in [*children, *files]:
                count += 1
                if count > 200000:
                    raise Keep('retained byte inventory limit; amount is partial')
                info = (Path(directory) / name).lstat()
                key = (info.st_dev, info.st_ino)
                if key not in self.seen:
                    self.seen.add(key)
                    self.bytes[reason] += info.st_blocks * 512

    def result(self):
        return dict(applied=self.apply, removed_units=self.removed, retired_records=dict(self.retired),
                    byte_coverage='observed entries only; busy or unknown stores remain unmeasured',
                    allocated_bytes=dict(self.bytes), reasons=dict(self.reasons), outcomes=self.outcomes,
                    omitted_outcomes=self.omitted_outcomes, budgets=self.budgets, unfinished=self.unfinished)


def storage_marker(storage, common):
    owned(storage, directory=True)
    marker = document(storage / '.seeddesk-storage-v1', 512)
    info = owned(common, directory=True)
    if type(marker.get('schema')) is not int or marker != dict(schema=1, git_device=info.st_dev, git_inode=info.st_ino):
        raise Keep('unknown evidence: repository storage identity')


def private_root(root, common):
    if not root.is_absolute() or '..' in root.parts or root.name != '.seeddesk-private':
        raise Keep('unknown evidence: private storage path')
    owned(root, directory=True)
    storage_marker(root.parent, common)
    return root


def runtime_pools(common):
    """Only recorded placements and filesystem routing; no directory sweep."""
    roots = set()
    routing = common / 'seeddesk/runtime-pools'
    if routing.exists():
        for path in entries(routing):
            if not re.fullmatch(r'[0-9]+\.json', path.name):
                continue
            root = private_root(Path(document(path, 8192)), common)
            if root.stat().st_dev != int(path.stem):
                raise Keep('unknown evidence: runtime pool filesystem changed')
            roots.add(root)
    placements = common / 'seeddesk/mutator-storage'
    if placements.exists():
        for path in entries(placements):
            if not IDENTITY.fullmatch(path.stem) or path.suffix != '.json':
                continue
            value = document(path, 8192)
            if (set(value) != {'schema', 'worktree', 'placed'} or value['schema'] != 1
                    or type(value['placed']) is not bool):
                raise Keep('unknown evidence: chat placement')
            worktree = Path(value['worktree'])
            if not re.fullmatch(r'chat-[0-9]+-' + path.stem, worktree.name):
                raise Keep('unknown evidence: chat placement identity')
            storage_marker(worktree.parent, common)
            root = worktree.parent / '.seeddesk-private'
            if root.exists():
                roots.add(private_root(root, common))
    integration = common / 'seeddesk/merge-manager/integration-storage.json'
    if integration.exists():
        value = document(integration, 8192)
        if (set(value) != {'schema', 'destination', 'copied', 'placed', 'legacy_inode'}
                or value['schema'] != 1 or type(value['copied']) is not bool
                or type(value['placed']) is not bool or value['placed'] and not value['copied']):
            raise Keep('unknown evidence: integration placement')
        destination = Path(value['destination'])
        if destination.name != 'integration-worktree':
            raise Keep('unknown evidence: integration destination')
        roots.add(private_root(destination.parent, common))
    return sorted(root / 'runtime-pool' for root in roots if (root / 'runtime-pool').exists())


def collect_runtime(common, report):
    for pool in runtime_pools(common):
        report.check()
        try:
            pool_info = owned(pool, directory=True)
            for path in entries(pool):
                report.check()
                info = path.lstat()
                if (not HEX.fullmatch(path.name) or not stat.S_ISREG(info.st_mode)
                        or info.st_uid != os.geteuid() or stat.S_IMODE(info.st_mode) != 0o500):
                    report.retain('unknown evidence', info)
                    continue
                if info.st_nlink != 1:
                    report.retain('live hard link', info)
                    continue
                # Hash without delaying publication. The open inode is pinned;
                # after taking the publisher's lock, both names and the entire
                # signature (including links/ctime) must still match.
                with directory_fd(pool) as parent:
                    fd = os.open(path.name, os.O_RDONLY | os.O_NOFOLLOW | os.O_CLOEXEC, dir_fd=parent)
                    try:
                        if signature(os.fstat(fd)) != signature(info):
                            raise Keep('runtime entry changed while opening')
                        checksum = hashlib.sha256()
                        while chunk := os.read(fd, 128 * 1024):
                            report.check()
                            checksum.update(chunk)
                        if checksum.hexdigest() != path.name:
                            report.retain('unknown evidence: runtime digest mismatch', info)
                            continue
                        with exclusive(pool / '.lock', LockPurpose.RUNTIME_POOL_MUTATION) as lock:
                            parent_info = os.fstat(parent)
                            named_lock = os.stat('.lock', dir_fd=parent, follow_symlinks=False)
                            if ((parent_info.st_dev, parent_info.st_ino) != (pool_info.st_dev, pool_info.st_ino)
                                    or (named_lock.st_dev, named_lock.st_ino) != (os.fstat(lock).st_dev, os.fstat(lock).st_ino)):
                                raise Keep('runtime pool or lock identity changed')
                            if signature(os.fstat(fd)) != signature(info):
                                raise Keep('runtime entry changed')
                            if signature(os.stat(path.name, dir_fd=parent, follow_symlinks=False)) != signature(info):
                                raise Keep('runtime entry changed before unlink')
                            if report.apply:
                                intent = report.intent('runtime', path.name, info)
                                if signature(os.stat(path.name, dir_fd=parent, follow_symlinks=False)) != signature(info):
                                    raise Keep('runtime entry changed after deletion intent')
                                os.unlink(path.name, dir_fd=parent)
                                report.finish(intent, info.st_blocks * 512)
                                report.removed += 1
                            report.bytes['reclaimed' if report.apply else 'eligible'] += info.st_blocks * 512
                            report.outcome(store='runtime', unit=path.name,
                                           outcome='removed' if report.apply else 'eligible',
                                           allocated_bytes=info.st_blocks * 512)
                    finally:
                        os.close(fd)
        except (Keep, OSError, ValueError) as error:
            report.retain(str(error))


#: What a gate runner server's own compiler store records of its last objects
#: pass, beside the store's contents: when the next one is due, which the
#: SDScheduler reads before it starts one (`collectCompilerStore` in sdscheduler/src/host.cpp).
SERVER_SCHEDULE = 'collection.json'


def collect_server_store(store, report, listed_at=None):
    """Run one serialized objects pass over a gate runner server's compiler store, paced via
    background_maintenance.next_due. References recorded since SDScheduler's listed_at snapshot are
    kept since newer workspaces are out of view.
    """
    from background_maintenance import CADENCE, next_due
    from cache_collectors import collect_objects
    from contextlib import ExitStack
    with ExitStack() as held:
        try:
            held.enter_context(exclusive(store / 'collection.lock', LockPurpose.DIAGNOSTIC_CLEANUP_PASS, create=True))
        except Keep as error:
            # Another pass runs and records when the next is due.
            if str(error).startswith('busy lock'):
                report.unfinished = 'busy'
            raise
        try:
            collect_objects(None, None, report, cache=store, listed_at=listed_at)
        finally:
            now = time.time()
            due = next_due('objects', dict(output=json.dumps(report.result())), now, CADENCE['objects'])
            atomic(store / SERVER_SCHEDULE, dict(schema=1, finished=now, due=due, unfinished=report.unfinished))


def main(arguments=None):
    parser = argparse.ArgumentParser(description=__doc__)
    parser.add_argument('--root', type=Path)
    parser.add_argument('--collector', choices=('runtime', 'targets', 'objects', 'bundles'), required=True)
    parser.add_argument('--compiler-cache', type=Path,
                        help="a gate runner server's own compiler store, in place of --root: its objects pass")
    parser.add_argument('--workspaces-listed-at', type=float, metavar='SECONDS',
                        help="with --compiler-cache: the machine's time when the workspace targets this pass sees "
                             "were listed; references recorded since are kept")
    parser.add_argument('--apply', action='store_true')
    args = parser.parse_args(arguments)
    if args.compiler_cache is not None:
        if args.collector != 'objects' or args.root is not None or not args.compiler_cache.is_absolute():
            parser.error('--compiler-cache takes an absolute store path, the objects collector and no --root')
    elif args.root is None:
        parser.error('--root is required')
    if args.workspaces_listed_at is not None and (args.compiler_cache is None
                                                  or not math.isfinite(args.workspaces_listed_at)):
        parser.error('--workspaces-listed-at takes a finite time and --compiler-cache')
    report = Report(args.apply)
    try:
        if args.compiler_cache is not None:
            audit_store = args.compiler_cache / 'maintenance'
        else:
            common = git_path(args.root, '--git-common-dir')
            audit_store = common / 'seeddesk/cache-maintenance'
        audit_store.mkdir(parents=True, exist_ok=True)
        owned(audit_store, directory=True)
        report.audit = audit_store / (args.collector + '.jsonl')
        report.record('started', collector=args.collector, apply=args.apply)
        os.nice(10)
        if args.compiler_cache is not None:
            collect_server_store(args.compiler_cache, report, args.workspaces_listed_at)
        elif args.collector == 'runtime':
            collect_runtime(common, report)
        elif args.collector == 'bundles':
            from generation_bundle_cleanup import collect_bundles
            collect_bundles(report)
        else:
            from cache_collectors import collect_targets, collect_objects
            (collect_targets if args.collector == 'targets' else collect_objects)(args.root, common, report)
    except (Keep, OSError, ValueError, KeyError, TypeError, AttributeError, subprocess.SubprocessError) as error:
        report.retain(str(error))
    try:
        report.record('finished', result=report.result())
    except (Keep, OSError) as error:
        # The pass is over either way; its result still reaches the schedule.
        report.retain('audit unavailable: ' + str(error))
    print(json.dumps(report.result(), sort_keys=True))
    return 0


if __name__ == '__main__':
    raise SystemExit(main())
