"""Account-wide public dependency records, never dependency-validation receipts.

All SeedDesk sandboxes bind the same account-owned directory at this fixed
path, below the account's home, where it outlives logins, restarts and
reboots. No environment variable or checkout can select a different store.
Callers still parse each answer and apply their own exact-lockfile policy.
"""

from __future__ import annotations

from contextlib import ExitStack, contextmanager
import hashlib
import json
import math
import os
from pathlib import Path
import pwd
import secrets
import stat
import sys
import tempfile
import threading
import time

from lock_context import (
    LockMode, LockPurpose, describe_lock, held_flock, publish_exclusive_context,
)


MIN_LIFETIME = 60 * 60
MAX_LIFETIME = 120 * 60
NETWORK_SLOTS = 8
LOCK_STRIPES = 256
MAX_ENTRIES = 8192
MAX_CACHE_BYTES = 256 * 1024 * 1024
MAX_RECORD_BYTES = 16 * 1024 * 1024
MAX_HEADER_BYTES = 1024


#: Below the account's NSS home. Keep in step with
#: `seeddesk_core::sandbox::DEPENDENCY_RECORDS_RELATIVE`.
RELATIVE = ".cache/seeddesk/dependency-records"


def directory_below(home: Path) -> Path:
    """The store's versioned directory below the account home `home`."""
    return home / RELATIVE / "v1"


def account_directory() -> Path:
    # Matches sandbox::dependency_record_cache_directory, which every sandbox
    # binds at this path. NSS rather than HOME or XDG_CACHE_HOME: sandboxes
    # and remote runners redirect those. Not /tmp: inside a SeedDesk login
    # /tmp is the login's own, and each server job's is its own tmpfs, so a
    # store there started empty after every new login and in every server
    # job, and each new login's first check downloaded crates.io's 2 GB dump.
    return directory_below(Path(pwd.getpwuid(os.geteuid()).pw_dir))


def default_directory() -> Path:
    return account_directory()


def owned_ancestors(store: Path) -> None:
    """Create the store's missing ancestors below the home, `.cache` and
    `.cache/seeddesk`, each a real directory this account owns."""
    for ancestor in reversed(store.parents[:len(Path(RELATIVE).parts) - 1]):
        try:
            ancestor.mkdir(mode=0o700)
        except FileExistsError:
            pass
        metadata = ancestor.lstat()
        if not stat.S_ISDIR(metadata.st_mode) or metadata.st_uid != os.geteuid():
            raise RuntimeError("the public dependency cache must lie in real directories this account owns")


def owned_directory(path: Path) -> None:
    path.mkdir(mode=0o700, exist_ok=True)
    metadata = path.lstat()
    if (not stat.S_ISDIR(metadata.st_mode) or metadata.st_uid != os.geteuid()
            or metadata.st_mode & 0o077):
        raise RuntimeError("the public dependency cache must be a private owned directory")


class GlobalRecordCache:
    def __init__(self, directory: Path | None = None, *, clock=None, lifetime=None):
        self.directory = default_directory() if directory is None else directory
        self._counts = {"hits": 0, "stored": 0, "refused": 0}
        self._mutex = threading.Lock()
        self.valid_until = float("inf")
        self.clock = clock or time.time
        self.lifetime = lifetime or (lambda: MIN_LIFETIME + secrets.randbelow(
            MAX_LIFETIME - MIN_LIFETIME + 1
        ))
        # The explicit directory is for isolated executable fixtures. Its
        # parent must already exist; only the fixed production parent is made.
        if directory is None:
            owned_ancestors(self.directory.parent)
            owned_directory(self.directory.parent)
        owned_directory(self.directory)
        self.records = self.directory / "records"
        self.locks = self.directory / "locks"
        owned_directory(self.records)
        owned_directory(self.locks)

    def counters(self):
        with self._mutex:
            return dict(self._counts)

    def count(self, name):
        with self._mutex:
            self._counts[name] += 1

    @staticmethod
    def key(identity: str) -> str:
        return hashlib.sha256(identity.encode()).hexdigest()

    @contextmanager
    def lock(self, name, purpose, *, blocking=True):
        path = self.locks / name
        descriptor = os.open(path, os.O_RDWR | os.O_CREAT | os.O_CLOEXEC | os.O_NOFOLLOW, 0o600)
        try:
            metadata = os.fstat(descriptor)
            if (not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != os.geteuid()
                    or metadata.st_mode & 0o077 or metadata.st_nlink != 1):
                raise RuntimeError("the public dependency cache lock is not a private regular file")

            def announce_wait():
                print(f"Waiting for public dependency records ({purpose.value}); "
                      f"published acquisition: {describe_lock(path)}", file=sys.stderr, flush=True)

            # Leaving the block unlocks explicitly: a download or compiler
            # another thread is starting would otherwise keep the lock
            # until its exec.
            with held_flock(descriptor, LockMode.EXCLUSIVE, purpose=purpose,
                            blocking=blocking, on_wait=announce_wait) as acquired:
                if acquired:
                    try:
                        publish_exclusive_context(descriptor, purpose)
                    except (OSError, ValueError, RuntimeError):
                        pass  # Diagnostic publication never decides exclusion.
                yield acquired
        finally:
            os.close(descriptor)  # Also releases on cancellation or process death.

    @contextmanager
    def network_slot(self):
        """Bound HTTP concurrency across processes, with no lease held in backoff."""
        start = secrets.randbelow(NETWORK_SLOTS)
        next_notice = time.monotonic() + 5
        while True:
            for offset in range(NETWORK_SLOTS):
                slot = (start + offset) % NETWORK_SLOTS
                with self.lock(f"network-{slot}", LockPurpose.DEPENDENCY_PUBLIC_NETWORK,
                               blocking=False) as acquired:
                    if acquired:
                        yield
                        return
            if time.monotonic() >= next_notice:
                path = self.locks / f"network-{start}"
                print("Waiting for a public dependency download slot; requested purpose="
                      f"{LockPurpose.DEPENDENCY_PUBLIC_NETWORK.value}; published acquisition: "
                      f"{describe_lock(path)}", file=sys.stderr, flush=True)
                next_notice = time.monotonic() + 30
            # sleep: exempt a slot is any of several flocks other processes hold, and the kernel can wait for one lock but not for the first of several
            time.sleep(0.05)

    def read(self, key):
        try:
            descriptor = os.open(self.records / key, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW | os.O_NONBLOCK)
            with os.fdopen(descriptor, "rb") as stream:
                metadata = os.fstat(stream.fileno())
                if (not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != os.geteuid()
                        or metadata.st_mode & 0o077 or metadata.st_nlink != 1
                        or metadata.st_size > MAX_RECORD_BYTES + MAX_HEADER_BYTES):
                    return None
                header = json.loads(stream.readline(MAX_HEADER_BYTES))
                body = stream.read(MAX_RECORD_BYTES + 1)
            fetched, expires = header["fetched"], header["expires"]
            if (header["key"] != key or header["schema"] != 1
                    or type(fetched) not in (int, float) or type(expires) not in (int, float)
                    or not math.isfinite(fetched) or not math.isfinite(expires)
                    or not MIN_LIFETIME <= expires - fetched <= MAX_LIFETIME
                    or not fetched <= self.clock() < expires
                    or len(body) > MAX_RECORD_BYTES
                    or hashlib.sha256(body).hexdigest() != header["sha256"]):
                return None
            with self._mutex:
                self.valid_until = min(self.valid_until, expires)
            return body
        except (OSError, ValueError, KeyError, TypeError, OverflowError):
            return None

    def store(self, key, body):
        if len(body) > MAX_RECORD_BYTES:
            self.count("refused")
            return
        fetched = self.clock()
        lifetime = self.lifetime()
        if not MIN_LIFETIME <= lifetime <= MAX_LIFETIME:
            raise ValueError("public record lifetime must be between one and two hours")
        expires = fetched + lifetime
        with self._mutex:
            self.valid_until = min(self.valid_until, expires)
        header = json.dumps({"schema": 1, "key": key, "fetched": fetched, "expires": expires,
                             "sha256": hashlib.sha256(body).hexdigest()}, separators=(",", ":")).encode()
        payload = header + b"\n" + body
        # Publication and expired-record cleanup share a short lock. Fetches
        # never hold it. Keep live records until their assigned expiry; if the
        # store is full, serve the fetched answer without retaining it.
        with self.lock("publication", LockPurpose.DEPENDENCY_PUBLIC_PUBLICATION):
            count = size = 0
            for path in self.records.iterdir():
                metadata = path.lstat()
                if path.name == key or metadata.st_mtime <= fetched:
                    if stat.S_ISREG(metadata.st_mode):
                        path.unlink()
                    continue
                count += 1
                size += metadata.st_size
            if count >= MAX_ENTRIES or size + len(payload) > MAX_CACHE_BYTES:
                self.count("refused")
                return
            descriptor, temporary = tempfile.mkstemp(dir=self.records, prefix=".pending-")
            try:
                with os.fdopen(descriptor, "wb") as stream:
                    stream.write(payload)
                os.utime(temporary, (expires, expires))
                os.replace(temporary, self.records / key)
                self.count("stored")
            finally:
                Path(temporary).unlink(missing_ok=True)

    def get_many(self, identities, fetch, validate):
        """Fetch only absent keys, batching misses after a process-shared recheck.

        Sorted stripes prevent deadlocks between overlapping OSV batches.
        Locks have a fixed namespace; deleting a lock inode could split its
        waiting processes into two independent sets of fetchers.
        """
        keys = {identity: self.key(identity) for identity in identities}
        stripes = sorted({int(key[:8], 16) % LOCK_STRIPES for key in keys.values()})
        with ExitStack() as stack:
            for stripe in stripes:
                stack.enter_context(self.lock(f"record-{stripe}", LockPurpose.DEPENDENCY_PUBLIC_RECORD))
            answers = {}
            for identity, key in keys.items():
                body = self.read(key)
                if body is not None:
                    try:
                        validate(identity, body)
                    except (ValueError, RuntimeError):
                        continue
                    answers[identity] = body
                    self.count("hits")
            missing = [identity for identity in keys if identity not in answers]
            if missing:
                fetched = fetch(missing)
                if set(fetched) != set(missing):
                    raise ValueError("public dependency response does not match its request")
                # Validate the whole response before publishing even one entry.
                for identity, body in fetched.items():
                    validate(identity, body)
                for identity, body in fetched.items():
                    self.store(keys[identity], body)
                answers.update(fetched)
            return [answers[identity] for identity in identities]

    def get(self, identity, fetch, validate):
        return self.get_many([identity], lambda missing: {missing[0]: fetch()},
                             lambda _identity, body: validate(body))[0]
