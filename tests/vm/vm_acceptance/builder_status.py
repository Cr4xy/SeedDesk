"""
Publishes content-free builder progress for waiters blocked on the cache lock; the kernel lock
remains the sole exclusion (records may lag or outlive a builder).
Must never include user content, URLs, commands, or raw guest output — only counts, fixed
vocabulary, timestamps, and lock-matching process identity.
"""

from __future__ import annotations

from enum import Enum
from pathlib import Path
from typing import Callable, Iterable
import json
import os
import re
import stat
import time

from lock_context import LockMode
from lock_context import LockProvenance
from lock_context import LockPurpose
from lock_context import acquisition_context
from lock_context import validate_context

from .configuration import CACHE
import atomic_file

SCHEMA = 1
DIRECTORY_NAME = "builder-status"
MAXIMUM_RECORD_BYTES = 4096
# Enough to hold the current builder, whichever builder it replaced, and the
# recent identities around them. Older records answer nothing a waiter asks.
MAXIMUM_RETAINED_RECORDS = 16
RECORD_RETENTION_SECONDS = 7 * 24 * 3600
# How often a running builder rewrites its record. Its own polling is slower
# than this, so in practice every observation publishes; the interval only
# stops a future faster caller from rewriting the file continuously.
PUBLISH_INTERVAL_SECONDS = 5.0
# One bounded incremental read of the store's event log per observation. The
# log only ever grows, so a retained offset makes each observation cost the
# lines written since the last one rather than the whole build.
STORE_LOG_READ_BYTES = 1024 * 1024
RECORD_NAME = re.compile(r"([0-9a-f]{64})\.json")
CACHE_KEY = re.compile(r"[0-9a-f]{64}")


class Phase(str, Enum):
    """Fixed-vocabulary build phases matched by waiters and inspect_gate; must stay in sync with the
    Rust reader's allowlist (verified by tests/vm/test_builder_status.py).
    """

    PREPARING = "preparing"
    BOOTING_GUEST = "booting_guest"
    INSTALLING_PACKAGES = "installing_packages"
    SEALING = "sealing"
    PUBLISHED = "published"
    FAILED = "failed"


class Failure(str, Enum):

    NONE = "none"
    GUEST_EXITED_EARLY = "guest_exited_early"
    GUEST_REPORTED_FAILURE = "guest_reported_failure"
    PROVISIONING_TIMEOUT = "provisioning_timeout"
    BUILDER_ERROR = "builder_error"


TERMINAL_PHASES = frozenset({Phase.PUBLISHED, Phase.FAILED})
# Totals stay explicitly absent rather than guessed from the declared package list because the store
# serves both archives and index files and guest apt decides the closure.
UNAVAILABLE_FIELDS = ("resources_total", "bytes_total")


def status_directory(cache: Path | None = None) -> Path:

    return (CACHE if cache is None else cache) / DIRECTORY_NAME


def _now_unix_ms() -> int:
    return time.time_ns() // 1_000_000


class StoreCounters:
    """Aggregates completed resources, bytes, and failed origin attempts from the store event log
    while excluding all requested paths and origin URLs.
    """

    def __init__(self, log: Path | None) -> None:
        self.log = log
        self.observed = False
        self.resources = 0
        self.bytes = 0
        self.origin_failures = 0
        self.origin_attempts = 0
        self._offset = 0
        self._remainder = b""

    def refresh(self) -> bool:

        if self.log is None:
            return False
        try:
            with open(self.log, "rb") as source:
                source.seek(self._offset)
                chunk = source.read(STORE_LOG_READ_BYTES)
        except OSError:
            return False
        if not chunk:
            return False
        self._offset += len(chunk)
        self.observed = True
        lines = (self._remainder + chunk).split(b"\n")
        self._remainder = lines.pop()
        advanced = False
        for line in lines:
            try:
                record = json.loads(line)
            except ValueError:
                continue
            if not isinstance(record, dict):
                continue
            event = record.get("event")
            count = record.get("bytes")
            attempts = record.get("attempts")
            if event in ("hit", "stored", "unverified"):
                self.resources += 1
                if isinstance(count, int) and 0 <= count <= 1 << 60:
                    self.bytes += count
                advanced = True
            elif event in ("incomplete", "failed", "missing", "rejected"):
                self.origin_failures += 1
                if isinstance(attempts, list):
                    attempts = sum(
                        1 for attempt in attempts
                        if isinstance(attempt, dict)
                        and attempt.get("outcome") not in ("skipped", "budget")
                    )
                if isinstance(attempts, int) and 0 <= attempts <= 1 << 20:
                    self.origin_attempts += attempts
                advanced = True
        return advanced


class BuilderStatus:
    """Best-effort builder status publisher: swallows OSError on read-only cache mounts, full disks,
    or pruned directories so telemetry never fails a build.
    """

    def __init__(
        self,
        cache_key: str,
        *,
        store_log: Path | None = None,
        cache: Path | None = None,
        now_unix_ms: Callable[[], int] = _now_unix_ms,
    ) -> None:
        if CACHE_KEY.fullmatch(cache_key) is None:
            raise ValueError("a builder status record needs an exact cache identity")
        self.cache_key = cache_key
        self.directory = status_directory(cache)
        self.now_unix_ms = now_unix_ms
        self.counters = StoreCounters(store_log)
        self.phase = Phase.PREPARING
        self.failure = Failure.NONE
        started = now_unix_ms()
        self.started_unix_ms = started
        self.phase_since_unix_ms = started
        self.progress_unix_ms: int | None = None
        self.deadline_unix_ms: int | None = None
        self._published_unix_ms: int | None = None
        try:
            self.builder = acquisition_context(
                LockPurpose.VM_CACHE_PROVISION,
                LockMode.EXCLUSIVE,
                LockProvenance.EXCLUSIVE_ACQUISITION,
            )
        except (OSError, ValueError):
            self.builder = None
        self.publish(force=True)
        # Prunes after publishing so the directory bound includes this record; compares real wall
        # clock against file mtimes rather than an injected clock to avoid cross-epoch skew.
        prune(self.directory)

    @property
    def path(self) -> Path:
        return self.directory / f"{self.cache_key}.json"

    def enter(self, phase: Phase, *, deadline_seconds: float | None = None) -> None:

        self.phase = phase
        self.phase_since_unix_ms = self.now_unix_ms()
        if deadline_seconds is not None:
            self.deadline_unix_ms = self.phase_since_unix_ms + round(
                deadline_seconds * 1000
            )
        self.publish(force=True)

    def observe(self) -> None:

        advanced = self.counters.refresh()
        if advanced:
            self.progress_unix_ms = self.now_unix_ms()
        self.publish(force=advanced)

    def fail(self, failure: Failure) -> None:

        if self.phase is Phase.FAILED:
            return
        self.counters.refresh()
        self.failure = failure
        self.enter(Phase.FAILED)

    def finish(self) -> None:
        self.counters.refresh()
        self.enter(Phase.PUBLISHED)

    def record(self) -> dict[str, object]:
        now = self.now_unix_ms()
        return {
            "schema": SCHEMA,
            "cache_key": self.cache_key,
            "phase": self.phase.value,
            "failure": self.failure.value,
            "started_unix_ms": self.started_unix_ms,
            "phase_since_unix_ms": self.phase_since_unix_ms,
            "updated_unix_ms": now,
            "progress_unix_ms": self.progress_unix_ms,
            "deadline_unix_ms": self.deadline_unix_ms,
            "store_observed": self.counters.observed,
            "resources_completed": self.counters.resources,
            "resources_total": None,
            "bytes_completed": self.counters.bytes,
            "bytes_total": None,
            "origin_failures": self.counters.origin_failures,
            "origin_attempts": self.counters.origin_attempts,
            "unavailable": list(UNAVAILABLE_FIELDS),
            "builder": self.builder,
        }

    def publish(self, *, force: bool = False) -> None:
        now = self.now_unix_ms()
        due = (
            force
            or self._published_unix_ms is None
            or now < self._published_unix_ms
            or now - self._published_unix_ms >= PUBLISH_INTERVAL_SECONDS * 1000
        )
        if not due:
            return
        encoded = encode(self.record())
        try:
            self.directory.mkdir(parents=True, exist_ok=True)
            # A reader takes no lock, so the record must never be observed
            # half-written. Rename in the same directory is the whole
            # publication.
            partial = self.directory / f".{self.cache_key}.{os.getpid()}.partial"
            atomic_file.write_bytes(partial, encoded)
            partial.replace(self.path)
        except OSError:
            return
        self._published_unix_ms = now


def encode(record: dict[str, object]) -> bytes:
    validate(record)
    encoded = json.dumps(record, separators=(",", ":"), sort_keys=True).encode("utf-8")
    if len(encoded) > MAXIMUM_RECORD_BYTES:
        raise ValueError("a builder status record exceeds its byte limit")
    return encoded


def validate(record: dict[str, object]) -> None:

    expected = {
        "schema",
        "cache_key",
        "phase",
        "failure",
        "started_unix_ms",
        "phase_since_unix_ms",
        "updated_unix_ms",
        "progress_unix_ms",
        "deadline_unix_ms",
        "store_observed",
        "resources_completed",
        "resources_total",
        "bytes_completed",
        "bytes_total",
        "origin_failures",
        "origin_attempts",
        "unavailable",
        "builder",
    }
    if set(record) != expected:
        raise ValueError("a builder status record has unexpected fields")
    Phase(str(record["phase"]))
    Failure(str(record["failure"]))
    if (
        record["schema"] != SCHEMA
        or not isinstance(record["cache_key"], str)
        or CACHE_KEY.fullmatch(str(record["cache_key"])) is None
        or type(record["store_observed"]) is not bool
        or record["resources_total"] is not None
        or record["bytes_total"] is not None
        or list(record["unavailable"]) != list(UNAVAILABLE_FIELDS)
    ):
        raise ValueError("a builder status record is invalid")
    for field in (
        "started_unix_ms",
        "phase_since_unix_ms",
        "updated_unix_ms",
        "resources_completed",
        "bytes_completed",
        "origin_failures",
        "origin_attempts",
    ):
        value = record[field]
        if type(value) is not int or not 0 <= value <= 0xFFFF_FFFF_FFFF_FFFF:
            raise ValueError("a builder status record is invalid")
    for field in ("progress_unix_ms", "deadline_unix_ms"):
        value = record[field]
        if value is not None and (
            type(value) is not int or not 0 <= value <= 0xFFFF_FFFF_FFFF_FFFF
        ):
            raise ValueError("a builder status record is invalid")
    builder = record["builder"]
    if builder is not None:
        if not isinstance(builder, dict):
            raise ValueError("a builder status record is invalid")
        validate_context(builder)


def _record_files(directory: Path) -> Iterable[tuple[str, Path, os.stat_result]]:
    """Only this user's exact, regular, cache-key-named records."""

    try:
        entries = sorted(os.scandir(directory), key=lambda entry: entry.name)
    except OSError:
        return
    for entry in entries[: MAXIMUM_RETAINED_RECORDS * 4]:
        match = RECORD_NAME.fullmatch(entry.name)
        if match is None:
            continue
        try:
            metadata = entry.stat(follow_symlinks=False)
        except OSError:
            continue
        if not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != os.geteuid():
            continue
        yield match.group(1), Path(entry.path), metadata


def read_records(cache: Path | None = None) -> list[dict[str, object]]:
    """Returns valid published records newest-first, silently skipping invalid, foreign, oversized,
    and half-written files.
    """

    records = []
    for _, path, metadata in _record_files(status_directory(cache)):
        if metadata.st_size > MAXIMUM_RECORD_BYTES:
            continue
        try:
            record = json.loads(path.read_bytes())
        except (OSError, ValueError):
            continue
        if not isinstance(record, dict):
            continue
        try:
            validate(record)
        except ValueError:
            continue
        records.append(record)
    records.sort(key=lambda record: int(record["updated_unix_ms"]), reverse=True)
    return records[:MAXIMUM_RETAINED_RECORDS]


def prune(directory: Path, *, now_unix_ms: Callable[[], int] = _now_unix_ms) -> None:
    """Keep the directory bounded. Called by a builder holding the cache lock."""

    now = now_unix_ms()
    retained: list[tuple[int, Path]] = []
    for _, path, metadata in _record_files(directory):
        updated = metadata.st_mtime_ns // 1_000_000
        if now - updated > RECORD_RETENTION_SECONDS * 1000:
            try:
                path.unlink()
            except OSError:
                pass
            continue
        retained.append((updated, path))
    retained.sort(reverse=True)
    for _, path in retained[MAXIMUM_RETAINED_RECORDS:]:
        try:
            path.unlink()
        except OSError:
            pass


def _count(value: int, noun: str) -> str:
    return f"{value} {noun}{'' if value == 1 else 's'}"


def _duration(milliseconds: int) -> str:
    seconds = max(round(milliseconds / 1000), 0)
    if seconds < 120:
        return f"{seconds} second{'' if seconds == 1 else 's'}"
    minutes = round(seconds / 60)
    return f"{minutes} minute{'' if minutes == 1 else 's'}"


def describe(record: dict[str, object], *, now: int) -> str:

    phase = Phase(str(record["phase"]))
    parts = [f"image {str(record['cache_key'])[:12]} is {phase.value}"]
    if phase is Phase.FAILED:
        parts[0] += f" ({str(record['failure'])})"
    if record["store_observed"]:
        parts.append(
            f"{_count(int(record['resources_completed']), 'resource')} and "
            f"{int(record['bytes_completed']) // (1024 * 1024)} MiB fetched"
        )
        if record["origin_failures"]:
            parts.append(
                _count(int(record["origin_failures"]), "origin failure")
                + f" over {_count(int(record['origin_attempts']), 'attempt')}"
            )
    else:
        parts.append("no package-store observation yet")
    progress = record["progress_unix_ms"]
    if isinstance(progress, int):
        parts.append(f"last advanced {_duration(now - progress)} ago")
    else:
        parts.append("nothing fetched yet")
    deadline = record["deadline_unix_ms"]
    if isinstance(deadline, int) and phase not in TERMINAL_PHASES:
        if deadline > now:
            parts.append(f"{_duration(deadline - now)} before its deadline")
        else:
            parts.append(f"{_duration(now - deadline)} past its deadline")
    parts.append(f"published {_duration(now - int(record['updated_unix_ms']))} ago")
    return ", ".join(parts)


def summarize(
    *,
    cache: Path | None = None,
    cache_key: str | None = None,
    now_unix_ms: Callable[[], int] = _now_unix_ms,
    limit: int = 3,
) -> str | None:
    """Summarizes published builder records for waiting gates; a record is non-authoritative
    evidence and must be printed beside the lock acquisition.
    """

    records = read_records(cache)
    if cache_key is not None:
        records = [record for record in records if record["cache_key"] == cache_key]
    if not records:
        return None
    now = now_unix_ms()
    described = [describe(record, now=now) for record in records[:limit]]
    return (
        "Shared VM image builders last published: "
        + "; ".join(described)
        + ". A published record can lag or outlive its builder; the kernel "
        "lock remains the only exclusion."
    )
