#!/usr/bin/env python3
"""Whether each crates.io crate is established, judged by the crate rather than a release.

LLM agents sometimes invent a plausible crate name, and attackers register such
names ahead of time so that the invented dependency resolves to their code
("slopsquatting"). The release checks in `dependency_security.py` judge one
release by its public record — its age, yank state, checksum and advisories —
and a name registered long enough ago passes all of them. This module asks the
question an invented name cannot answer: does anyone besides its publisher
vouch for the crate?

A crate is established when one of these holds:

- **its own merit**: it was first released at least `MINIMUM_AGE_DAYS` ago,
  has at least `MINIMUM_DOWNLOADS` downloads, and either at least
  `MINIMUM_INDEPENDENT_DEPENDENTS` established crates that share no owner with
  it depend on it, or a recognised organisation's cargo-vet audit set covers
  it (any non-violation audit, of any version);
- **owner**: it shares an owner with a crate established on its own merit;
- **family**: an established crate that shares an owner with it depends on it.

The owner and family routes waive the age and download minimums, because an
attacker's account owns no established crate. A dependent counts through its
crate's current default version, with a normal or build dependency; an
"established crate" in the dependents rule means one that meets the age and
download minimums itself. Path and workspace packages are this repository's
own reviewed source and never reach this module.

A crate that is not established may still be admitted by a cargo-vet audit
recorded in this repository's `supply-chain/audits.toml` (or, for an app
repository's lockfile, in that repository's own one) with the criteria
`safe-to-run` or `safe-to-deploy`. Only the person may approve such an entry:
see "New crates must be established" in docs/agents/dependencies.md.

The inputs are crates.io's daily database dump and the recognised audit sets.
Each account keeps one table of every crate's verdict in its own folder,
`~/.cache/seeddesk/crate-standing/` (`published_directory()`): the table and
its state in `table/`, the rebuild lock and the dump beside it. Root setup's
check runs as the account, outside every sandbox, so it reads and rebuilds that
table itself when it is missing, older than `MAXIMUM_TABLE_AGE`, computed
under other rules, or when it lacks a locked crate and was last checked
`RECHECK_INTERVAL` or longer ago. SeedDesk's sandboxes see only its `table/`,
read-only. Concurrent rebuilds coalesce on one lock, and the table holds
public facts only, never a lockfile's verdict.

An audit set only ever adds a way to be established, so a set that cannot be
read can refuse a crate but never admit one. A rebuild therefore never fails
for want of one: it uses the set's last good copy (`audits/` beside the
table, at most `MAXIMUM_AUDIT_COPY_AGE` old), or builds the table without it
and records the set in the table as unreadable. Such a table asks only for
its missing sets again once a day and is rebuilt when one can be read. A
crate only an unreadable set could vouch for, because it meets the age and
download minimums, is refused with that reason
(`unreadable_audit_could_admit`); a person's own build may accept it with
ACCEPT_UNREADABLE_AUDITS=1 (`dependency_security.py`), and gates never do.
"""

from __future__ import annotations

import csv
import copy
from collections import defaultdict
from contextlib import ExitStack, contextmanager, nullcontext
from dataclasses import dataclass, field
from datetime import date, datetime, timedelta, timezone
import gzip
import hashlib
import http.client
import io
import json
import os
from pathlib import Path
import pwd
import re
import stat
import sys
import tarfile
import tempfile
import time
import tomllib
from typing import Any, Callable, Iterable
from urllib.error import HTTPError, URLError
from urllib.request import Request

_SCRIPTS_DIRECTORY = Path(__file__).resolve().parent
if str(_SCRIPTS_DIRECTORY) not in sys.path:
    sys.path.insert(0, str(_SCRIPTS_DIRECTORY))
from dependency_record_cache import GlobalRecordCache, owned_directory  # noqa: E402
from lock_context import LockMode, LockPurpose, held_flock  # noqa: E402


MINIMUM_AGE_DAYS = 180
MINIMUM_DOWNLOADS = 100_000
MINIMUM_INDEPENDENT_DEPENDENTS = 5
#: Audit sets whose authors SeedDesk recognises, from the registry cargo-vet
#: itself publishes (https://raw.githubusercontent.com/mozilla/cargo-vet/main/registry.toml).
#: rolling by design: each set is its author's live list, read for its current audits.
RECOGNISED_AUDITS = {
    "bytecode-alliance": "https://raw.githubusercontent.com/bytecodealliance/wasmtime/main/supply-chain/audits.toml",
    "embark-studios": "https://raw.githubusercontent.com/EmbarkStudios/rust-ecosystem/main/audits.toml",
    "google": "https://raw.githubusercontent.com/google/supply-chain/main/audits.toml",
    "isrg": "https://raw.githubusercontent.com/divviup/libprio-rs/main/supply-chain/audits.toml",
    "mozilla": "https://raw.githubusercontent.com/mozilla/supply-chain/main/audits.toml",
    "zcash": "https://raw.githubusercontent.com/zcash/rust-ecosystem/main/supply-chain/audits.toml",
}
#: Criteria under which this repository's own audits admit a crate.
ADMITTING_CRITERIA = frozenset({"safe-to-run", "safe-to-deploy"})
RULES = {
    "schema": 1,
    "minimum_age_days": MINIMUM_AGE_DAYS,
    "minimum_downloads": MINIMUM_DOWNLOADS,
    "minimum_independent_dependents": MINIMUM_INDEPENDENT_DEPENDENTS,
    "recognised_audits": RECOGNISED_AUDITS,
    "dependency_kinds": ["normal", "build"],
}
RULES_DIGEST = hashlib.sha256(json.dumps(RULES, sort_keys=True).encode()).hexdigest()

# rolling by design: crates.io's daily database dump, read for current download and dependent counts.
DUMP_URL = "https://static.crates.io/db-dump.tar.gz"
MAXIMUM_TABLE_AGE = timedelta(days=7)
RECHECK_INTERVAL = timedelta(days=1)
MAXIMUM_DUMP_BYTES = 16 * 1024 * 1024 * 1024
MAXIMUM_AUDIT_BYTES = 16 * 1024 * 1024
MAXIMUM_TABLE_BYTES = 128 * 1024 * 1024
MAXIMUM_CSV_FIELD = 64 * 1024 * 1024
MINIMUM_PLAUSIBLE_CRATES = 100_000
HTTP_TIMEOUT_SECONDS = 120
DOWNLOAD_RETRY_DELAYS = (0.0, 30.0, 120.0)
TABLE_FILENAME = "table.json.gz"
STATE_FILENAME = "state.json"
DUMP_FILENAME = "db-dump.tar.gz.part"
DOWNLOAD_STATE_FILENAME = "download.json"
#: The last good copy of each recognised audit set, as the crate names it
#: covers, beside the table and never in the folder sandboxes see. It stands
#: in for a set that cannot be read for at most `MAXIMUM_AUDIT_COPY_AGE`.
AUDIT_COPY_DIRECTORY = "audits"
AUDIT_COPY_SCHEMA = 1
MAXIMUM_AUDIT_COPY_AGE = timedelta(days=90)
MAXIMUM_AUDIT_COPY_BYTES = 4 * 1024 * 1024
#: HTTP statuses that say an audit set is gone rather than briefly out of
#: reach: retrying them would only delay the build.
GONE_HTTP_STATUSES = frozenset({404, 410})
#: The account's host-only crate standing folder, below its NSS home. Keep in
#: step with `seeddesk_core::sandbox::CRATE_STANDING_RELATIVE` and with
#: scripts/crate_standing.py; sandboxes bind only its `table`, read-only.
PUBLISHED_RELATIVE = ".cache/seeddesk/crate-standing"
PUBLISHED_TABLE_DIRECTORY = "table"
#: Beside `table/`, never in it: a flock needs only a read-only descriptor,
#: so the rebuild lock lies where no sandbox can open it.
REFRESH_LOCK_FILENAME = "refresh.lock"
DOWNLOAD_CHUNK_BYTES = 1024 * 1024
PROGRESS_BYTES = 8 * 1024 * 1024
TABLE_SCHEMA = 1
NEEDED_TABLES = ("crates", "crate_downloads", "crate_owners", "default_versions", "dependencies")
#: Dependency kinds in the dump: 0 normal, 1 build, 2 dev.
COUNTED_DEPENDENCY_KINDS = frozenset({"0", "1"})
PACKAGE_NAME = re.compile(r"[A-Za-z0-9][A-Za-z0-9_-]{0,127}\Z")
AUDIT_SET_NAME = re.compile(r"[a-z0-9][a-z0-9-]{0,63}\Z")

ROUTES = frozenset({"dependents", "audit", "owner", "family"})


class StandingUnavailable(RuntimeError):
    """The crates.io standing of the locked crates could not be established safely."""


class _AuditGone(Exception):
    """An audit set's server says it is gone (`GONE_HTTP_STATUSES`)."""


def printable_line(value: str, limit: int) -> str:
    """`value` as one printable line of at most `limit` characters.

    Text a public server chose (a reason phrase, a status line, an address)
    enters SeedDesk's messages only this way: white-space runs become one space
    and every other unprintable character becomes `?`, so it can neither break
    a line nor send the terminal a control sequence.
    """

    collapsed = " ".join(value.split())[:limit]
    return "".join(character if character.isprintable() else "?" for character in collapsed)


def published_directory() -> Path:
    """The account's host-only crate standing folder, below its NSS home.

    NSS rather than HOME: sandboxes and remote runners redirect HOME.
    """

    return Path(pwd.getpwuid(os.geteuid()).pw_dir) / PUBLISHED_RELATIVE


@dataclass(frozen=True)
class Verdict:
    """One crate's standing: how it is established, or the facts it falls short on."""

    route: str
    created: date
    downloads: int
    independent_dependents: int

    @property
    def established(self) -> bool:
        return bool(self.route)


@dataclass
class Facts:
    """What the rules read from crates.io's database dump, keyed by crate id."""

    names: dict[int, str] = field(default_factory=dict)
    created: dict[int, date] = field(default_factory=dict)
    downloads: dict[int, int] = field(default_factory=dict)
    owners: dict[int, frozenset[tuple[str, str]]] = field(default_factory=dict)
    dependents: dict[int, set[int]] = field(default_factory=lambda: defaultdict(set))
    forward: dict[int, set[int]] = field(default_factory=lambda: defaultdict(set))
    dump_time: datetime | None = None


def compute(facts: Facts, audited: set[str], today: date) -> dict[str, Verdict]:
    """Every crate's verdict under the rules, from the dump's facts.

    `audited` names the crates a recognised organisation's audit set covers.
    """

    cutoff = today - timedelta(days=MINIMUM_AGE_DAYS)
    empty: frozenset[tuple[str, str]] = frozenset()
    established = {
        crate for crate, made in facts.created.items()
        if made <= cutoff and facts.downloads.get(crate, 0) >= MINIMUM_DOWNLOADS
    }
    independent: dict[int, int] = {}
    for crate in facts.names:
        mine = facts.owners.get(crate, empty)
        independent[crate] = sum(
            1 for dependent in facts.dependents.get(crate, ())
            if dependent in established and not (facts.owners.get(dependent, empty) & mine)
        )
    route: dict[int, str] = {}
    for crate in established:
        if facts.names[crate] in audited:
            route[crate] = "audit"
        elif independent[crate] >= MINIMUM_INDEPENDENT_DEPENDENTS:
            route[crate] = "dependents"
    trusted_owners: set[tuple[str, str]] = set()
    for crate in route:
        trusted_owners |= facts.owners.get(crate, empty)
    for crate in facts.names:
        if crate not in route and facts.owners.get(crate, empty) & trusted_owners:
            route[crate] = "owner"
    frontier = list(route)
    while frontier:
        dependent = frontier.pop()
        mine = facts.owners.get(dependent, empty)
        for target in facts.forward.get(dependent, ()):
            if target not in route and target in facts.names and facts.owners.get(target, empty) & mine:
                route[target] = "family"
                frontier.append(target)
    return {
        name: Verdict(route.get(crate, ""), facts.created[crate],
                      facts.downloads.get(crate, 0), independent[crate])
        for crate, name in facts.names.items()
    }


class _Progress:
    """Bounded, byte-triggered evidence, including the phase's endpoints."""

    def __init__(self, say: Callable[[str], None], phase: str, expected: int | None,
                 offset: int = 0) -> None:
        self.say, self.phase, self.expected = say, phase, expected
        self.offset = self.count = offset
        self.next = offset + PROGRESS_BYTES
        self.started = time.monotonic()
        self.report()

    def report(self) -> None:
        elapsed = max(time.monotonic() - self.started, 0.001)
        total = f"{self.expected:,}" if self.expected is not None else "unknown expected"
        self.say(f"Crate standing {self.phase}: {self.count:,}/{total} bytes; "
                 f"{(self.count - self.offset) / elapsed:,.0f} bytes/s.")

    def advance(self, count: int) -> None:
        self.count += count
        if self.count >= self.next:
            self.report()
            self.next = self.count + PROGRESS_BYTES


class _BoundedReader(io.RawIOBase):
    """A readable stream that refuses to deliver more than `maximum` bytes."""

    def __init__(self, stream: Any, maximum: int, progress: _Progress | None = None) -> None:
        self.stream = stream
        self.remaining = maximum
        self.progress = progress

    def readable(self) -> bool:
        return True

    def readinto(self, buffer: Any) -> int:
        data = self.stream.read(min(len(buffer), self.remaining + 1))
        if len(data) > self.remaining:
            raise StandingUnavailable(
                f"crates.io's database dump is larger than {MAXIMUM_DUMP_BYTES} bytes"
            )
        self.remaining -= len(data)
        if self.progress is not None:
            self.progress.advance(len(data))
        buffer[:len(data)] = data
        return len(data)


class _Forward(io.RawIOBase):
    """A member of a streamed archive as a plain forward-only byte stream.

    A text decoder asks its stream whether it can seek, which tarfile's stream
    mode cannot answer.
    """

    def __init__(self, stream: Any) -> None:
        self.stream = stream

    def readable(self) -> bool:
        return True

    def seekable(self) -> bool:
        return False

    def readinto(self, buffer: Any) -> int:
        data = self.stream.read(len(buffer))
        buffer[:len(data)] = data
        return len(data)


def _rows(archive: tarfile.TarFile, member: tarfile.TarInfo, columns: tuple[str, ...]) -> Iterable[dict[str, str]]:
    extracted = archive.extractfile(member)
    if extracted is None:
        raise StandingUnavailable(f"crates.io's database dump has an unreadable {member.name}")
    reader = csv.DictReader(io.TextIOWrapper(io.BufferedReader(_Forward(extracted), 1 << 20),
                                             encoding="utf-8", newline=""))
    missing = [column for column in columns if column not in (reader.fieldnames or ())]
    if missing:
        raise StandingUnavailable(
            f"crates.io's database dump {member.name} lacks the columns {', '.join(missing)}"
        )
    return reader


def _dump_time(raw: bytes) -> datetime:
    try:
        value = json.loads(raw.decode("utf-8"))["timestamp"]
        # crates.io writes nanoseconds, which datetime cannot hold.
        return datetime.strptime(value[:19], "%Y-%m-%dT%H:%M:%S").replace(tzinfo=timezone.utc)
    except (ValueError, KeyError, TypeError, UnicodeDecodeError) as error:
        raise StandingUnavailable("crates.io's database dump has no valid timestamp") from error


def read_dump(stream: Any, *, say: Callable[[str], None] | None = None,
              size: int | None = None) -> Facts:
    """Read the facts the rules need from a streamed crates.io database dump.

    The archive is read front to back once: the tables the rules need are
    parsed as they pass, and reading stops after the last one.
    """

    previous_limit = csv.field_size_limit(MAXIMUM_CSV_FIELD)
    facts = Facts()
    default_version: dict[int, int] = {}
    seen: set[str] = set()
    progress = _Progress(say, "unpack", size) if say is not None else None
    try:
        with tarfile.open(fileobj=io.BufferedReader(_BoundedReader(stream, MAXIMUM_DUMP_BYTES, progress)),
                          mode="r|gz") as archive:
            for member in archive:
                if not member.isfile():
                    continue
                parts = member.name.split("/")
                if len(parts) == 2 and parts[1] == "metadata.json":
                    extracted = archive.extractfile(member)
                    if extracted is None or member.size > 65536:
                        raise StandingUnavailable("crates.io's database dump has an unreadable metadata.json")
                    facts.dump_time = _dump_time(extracted.read())
                    continue
                if len(parts) != 3 or parts[1] != "data" or not parts[2].endswith(".csv"):
                    continue
                table = parts[2][:-len(".csv")]
                if table not in NEEDED_TABLES:
                    continue
                if say is not None:
                    say(f"Crate standing unpack: reading {table} ({member.size:,} unpacked bytes).")
                if table == "crates":
                    for row in _rows(archive, member, ("id", "name", "created_at")):
                        crate = int(row["id"])
                        facts.names[crate] = row["name"]
                        facts.created[crate] = date.fromisoformat(row["created_at"][:10])
                elif table == "crate_downloads":
                    for row in _rows(archive, member, ("crate_id", "downloads")):
                        facts.downloads[int(row["crate_id"])] = int(row["downloads"])
                elif table == "crate_owners":
                    owners: dict[int, set[tuple[str, str]]] = defaultdict(set)
                    for row in _rows(archive, member, ("crate_id", "owner_id", "owner_kind")):
                        owners[int(row["crate_id"])].add((row["owner_kind"], row["owner_id"]))
                    facts.owners = {crate: frozenset(found) for crate, found in owners.items()}
                elif table == "default_versions":
                    for row in _rows(archive, member, ("crate_id", "version_id")):
                        default_version[int(row["version_id"])] = int(row["crate_id"])
                elif table == "dependencies":
                    if "default_versions" not in seen:
                        raise StandingUnavailable(
                            "crates.io's database dump lists dependencies before default versions, "
                            "which this reader does not support"
                        )
                    for row in _rows(archive, member, ("crate_id", "version_id", "kind")):
                        if row["kind"] not in COUNTED_DEPENDENCY_KINDS:
                            continue
                        dependent = default_version.get(int(row["version_id"]))
                        target = int(row["crate_id"])
                        if dependent is None or dependent == target:
                            continue
                        facts.dependents[target].add(dependent)
                        facts.forward[dependent].add(target)
                seen.add(table)
                if seen == set(NEEDED_TABLES) and facts.dump_time is not None:
                    break
    except (ValueError, KeyError, csv.Error) as error:
        # A malformed table is permanent; an interrupted transfer (a truncated
        # archive, a reset connection) propagates for the caller to retry.
        raise StandingUnavailable(f"crates.io's database dump could not be read: {error}") from error
    finally:
        csv.field_size_limit(previous_limit)
    if progress is not None:
        progress.report()
    missing = [table for table in NEEDED_TABLES if table not in seen]
    if missing or facts.dump_time is None:
        absent = missing + ([] if facts.dump_time is not None else ["metadata.json"])
        raise StandingUnavailable(
            f"crates.io's database dump is incomplete: it lacks {', '.join(absent)}"
        )
    if len(facts.names) < MINIMUM_PLAUSIBLE_CRATES:
        raise StandingUnavailable(
            f"crates.io's database dump lists only {len(facts.names)} crates, which is implausibly few"
        )
    unnamed = set(facts.downloads) - set(facts.names)
    for crate in unnamed:
        del facts.downloads[crate]
    return facts


def audited_names(raw: bytes, source: str, *, admitting: frozenset[str] | None = None) -> dict[str, list[str]]:
    """The crates a cargo-vet `audits.toml` admits, each with the criteria that admit it.

    Violation entries never admit. With `admitting` given (this repository's own
    file), an audit admits only under one of those criteria and the file is held
    to cargo-vet's shape strictly; a recognised organisation's set admits under any
    criteria and is read leniently, since its other sections are its own business.
    """

    try:
        document = tomllib.loads(raw.decode("utf-8"))
    except (tomllib.TOMLDecodeError, UnicodeDecodeError) as error:
        raise StandingUnavailable(f"{source} is not valid TOML: {error}") from error
    audits = document.get("audits", {})
    if not isinstance(audits, dict):
        raise StandingUnavailable(f"{source} has an [audits] section that is not a table")
    admitted: dict[str, list[str]] = {}
    for name, entries in audits.items():
        if not isinstance(entries, list) or not all(isinstance(entry, dict) for entry in entries):
            raise StandingUnavailable(f"{source} lists the audits of {name!r} in an unknown shape")
        if admitting is not None and not PACKAGE_NAME.fullmatch(name):
            raise StandingUnavailable(f"{source} audits {name!r}, which is not a crate name")
        for entry in entries:
            if "violation" in entry:
                continue
            criteria = entry.get("criteria")
            criteria = [criteria] if isinstance(criteria, str) else criteria
            if not isinstance(criteria, list) or not all(isinstance(item, str) for item in criteria):
                raise StandingUnavailable(f"{source} has an audit of {name!r} without valid criteria")
            if admitting is not None:
                if not isinstance(entry.get("who"), (str, list)) or not (
                        isinstance(entry.get("version"), str) or isinstance(entry.get("delta"), str)):
                    raise StandingUnavailable(
                        f"{source} has an audit of {name!r} without a `who` and a `version` or `delta`"
                    )
                criteria = [item for item in criteria if item in admitting]
                if not criteria:
                    continue
            admitted.setdefault(name, []).extend(criteria)
    if admitting is None:
        for section in ("trusted", "wildcard-audits"):
            value = document.get(section, {})
            if isinstance(value, dict):
                for name in value:
                    admitted.setdefault(name, []).append(section)
    return admitted


def release_key(package: Any) -> tuple[str, str]:
    return package.name, package.version


def _read_audit_bytes(path: Path) -> bytes:
    try:
        descriptor = os.open(path, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW | os.O_NONBLOCK)
        with os.fdopen(descriptor, "rb") as stream:
            metadata = os.fstat(stream.fileno())
            if not stat.S_ISREG(metadata.st_mode) or metadata.st_size > MAXIMUM_AUDIT_BYTES:
                raise StandingUnavailable(f"{path} is not a bounded regular audit file")
            return stream.read(MAXIMUM_AUDIT_BYTES + 1)
    except OSError as error:
        raise StandingUnavailable(f"cannot read dependency audits {path}: {error}") from error


def declared_audits(raw: bytes, source: str) -> dict[tuple[str, str], list[str]]:
    """Exact `(name, version)` releases an `audits.toml` declares with an admitting criterion.

    Names, reviewer prose, wildcard entries and delta endpoints never admit:
    only a full audit declaration naming an exact `version` and one of
    `ADMITTING_CRITERIA` counts.
    """
    audited_names(raw, source, admitting=ADMITTING_CRITERIA)
    document = tomllib.loads(raw.decode("utf-8"))
    declared: dict[tuple[str, str], list[str]] = {}
    for name, entries in document.get("audits", {}).items():
        for entry in entries:
            if "violation" in entry or not isinstance(entry.get("version"), str):
                continue
            criteria = entry.get("criteria")
            criteria = [criteria] if isinstance(criteria, str) else criteria
            admitting = [item for item in criteria if item in ADMITTING_CRITERIA]
            if not admitting:
                continue
            bucket = declared.setdefault((name, entry["version"]), [])
            for item in admitting:
                if item not in bucket:
                    bucket.append(item)
    return declared


def approved_crates(paths: Iterable[Path]) -> dict[tuple[str, str], str]:
    """Exact releases declared by full audits in this repository's `audits.toml` files.

    Names, reviewer prose, wildcard entries and delta endpoints are never
    authority; only a full audit declaration with an admitting criterion counts.
    On a computer that keeps unestablished-crate approvals, the Merge Manager
    also asks the person to confirm each release before it lands.
    """
    approved: dict[tuple[str, str], str] = {}
    for path in paths:
        try:
            path.lstat()
        except FileNotFoundError:
            continue
        raw = _read_audit_bytes(path)
        for key in declared_audits(raw, str(path)):
            approved[key] = str(path)
    return approved


def _normalised(name: str) -> str:
    return name.casefold().replace("_", "-")


def _within_edits(left: str, right: str, limit: int) -> bool:
    """Whether `left` becomes `right` with at most `limit` insertions, deletions,
    substitutions or swaps of neighbouring characters."""

    if abs(len(left) - len(right)) > limit:
        return False
    previous_previous: list[int] | None = None
    previous = list(range(len(right) + 1))
    for i, character in enumerate(left, 1):
        current = [i] + [0] * len(right)
        for j, other in enumerate(right, 1):
            cost = 0 if character == other else 1
            current[j] = min(previous[j] + 1, current[j - 1] + 1, previous[j - 1] + cost)
            if (previous_previous is not None and i > 1 and j > 1
                    and character == right[j - 2] and left[i - 2] == other):
                current[j] = min(current[j], previous_previous[j - 2] + 1)
        if min(current) > limit:
            return False
        previous_previous, previous = previous, current
    return previous[-1] <= limit


class StandingTable:
    """Every crates.io crate's verdict, as computed from one database dump.

    `unreadable_audits` names the recognised audit sets the table was built
    without, because neither the set nor a recent copy of it could be read.
    """

    def __init__(self, verdicts: dict[str, Verdict], *, dump_time: datetime, rules: str = RULES_DIGEST,
                 unreadable_audits: Iterable[str] = ()) -> None:
        self.verdicts = verdicts
        self.dump_time = dump_time
        self.rules = rules
        self.unreadable_audits = tuple(sorted(set(unreadable_audits)))
        self._by_normalised: dict[str, str] | None = None

    def get(self, name: str) -> Verdict | None:
        verdict = self.verdicts.get(name)
        if verdict is not None:
            return verdict
        if self._by_normalised is None:
            self._by_normalised = {_normalised(known): known for known in self.verdicts}
        known = self._by_normalised.get(_normalised(name))
        return None if known is None else self.verdicts[known]

    def __contains__(self, name: str) -> bool:
        return self.get(name) is not None

    def suggestion(self, name: str) -> str | None:
        """An established crate whose name is a near miss of `name`, when one is
        far more downloaded: the crate an invented or mistyped name most likely meant."""

        verdict = self.get(name)
        floor = max(MINIMUM_DOWNLOADS, 100 * (verdict.downloads if verdict else 0))
        wanted = _normalised(name)
        limit = 1 if len(wanted) < 8 else 2
        best: tuple[int, str] | None = None
        for known, candidate in self.verdicts.items():
            if not candidate.established or candidate.downloads < floor:
                continue
            other = _normalised(known)
            if other != wanted and _within_edits(wanted, other, limit):
                if best is None or candidate.downloads > best[0]:
                    best = (candidate.downloads, known)
        return None if best is None else best[1]

    def to_bytes(self) -> bytes:
        document = {
            "schema": TABLE_SCHEMA,
            "rules": self.rules,
            "dump_time": self.dump_time.strftime("%Y-%m-%dT%H:%M:%SZ"),
            "crates": {
                name: [verdict.route, verdict.created.isoformat(), verdict.downloads,
                       verdict.independent_dependents]
                for name, verdict in sorted(self.verdicts.items())
            },
        }
        if self.unreadable_audits:
            # Last, and only when there is something to say, so a complete
            # table keeps its earlier bytes.
            document["unreadable_audits"] = list(self.unreadable_audits)
        return gzip.compress(json.dumps(document, separators=(",", ":")).encode(), compresslevel=6, mtime=0)

    @classmethod
    def from_bytes(cls, raw: bytes) -> StandingTable:
        try:
            document = json.loads(gzip.decompress(raw).decode("utf-8"))
            if document["schema"] != TABLE_SCHEMA:
                raise ValueError("unknown crate standing table schema")
            dump_time = datetime.strptime(document["dump_time"], "%Y-%m-%dT%H:%M:%SZ").replace(tzinfo=timezone.utc)
            verdicts = {}
            for name, (route, created, downloads, independent) in document["crates"].items():
                if route and route not in ROUTES:
                    raise ValueError(f"unknown standing route {route!r}")
                verdicts[name] = Verdict(route, date.fromisoformat(created), int(downloads), int(independent))
            return cls(verdicts, dump_time=dump_time, rules=str(document["rules"]),
                       unreadable_audits=audit_set_names(document.get("unreadable_audits", [])))
        except (OSError, EOFError, ValueError, KeyError, TypeError, UnicodeDecodeError) as error:
            raise StandingUnavailable(f"the crate standing table is unreadable: {error}") from error


def audit_set_names(value: Any) -> tuple[str, ...]:
    """Recorded audit set names, each a short name such as `RECOGNISED_AUDITS` keys."""

    if not isinstance(value, list) or not all(isinstance(name, str) and AUDIT_SET_NAME.match(name)
                                              for name in value):
        raise ValueError("the unreadable audit sets are not a list of audit set names")
    return tuple(value)


@dataclass(frozen=True)
class RefreshState:
    checked: datetime | None = None
    last_modified: str | None = None


def usable(table: StandingTable | None, now: datetime) -> bool:
    return (table is not None and table.rules == RULES_DIGEST
            and now - table.dump_time <= MAXIMUM_TABLE_AGE)


def refresh_reason(table: StandingTable | None, state: RefreshState, names: Iterable[str], now: datetime,
                   maximum_age: timedelta = MAXIMUM_TABLE_AGE) -> str | None:
    """Why the host table must be rebuilt before it can answer for `names`, or None."""

    if table is None:
        return "no crate standing table exists on this host yet"
    if table.rules != RULES_DIGEST:
        return "the table was computed under different rules"
    if now - table.dump_time > maximum_age:
        return f"the table is older than {maximum_age.days} days"
    missing = sorted(name for name in names if name not in table)
    if missing and (state.checked is None or now - state.checked >= RECHECK_INTERVAL):
        return f"the table does not know {', '.join(missing[:5])}{' and more' if len(missing) > 5 else ''}"
    if table.unreadable_audits and (state.checked is None or now - state.checked >= RECHECK_INTERVAL):
        return unreadable_reason(table)
    return None


def unreadable_reason(table: StandingTable) -> str:
    """The refresh reason of a table built without some audit sets. A refresh
    for this reason alone asks for those sets first and downloads crates.io's
    dump only when one of them can be read again."""

    return f"the audit sets of {', '.join(table.unreadable_audits)} could not be read when it was built"


def unreadable_audit_could_admit(table: StandingTable, name: str, now: datetime) -> bool:
    """Whether a crate the table does not establish might be established by an
    audit set the table was built without: it meets the age and download
    minimums, so a recognised audit is all it lacks. A person's own build may
    accept such a crate with ACCEPT_UNREADABLE_AUDITS=1; gates never do."""

    verdict = table.get(name)
    return (bool(table.unreadable_audits) and verdict is not None and not verdict.established
            and (now.date() - verdict.created).days >= MINIMUM_AGE_DAYS
            and verdict.downloads >= MINIMUM_DOWNLOADS)


def judge(
    packages: Iterable[Any], table: StandingTable, approved: dict[tuple[str, str], str], now: datetime
) -> list[tuple[Any, str]]:
    """The locked packages whose crate is neither established nor admitted by an
    audit, each with a plain explanation of what it falls short on."""

    failures: list[tuple[Any, str]] = []
    judged: set[tuple[str, str, str]] = set()
    snapshot = table.dump_time.strftime("%Y-%m-%d")
    for package in packages:
        identity = (package.name, package.version, getattr(package, "checksum", ""))
        if identity in judged:
            continue
        judged.add(identity)
        if release_key(package) in approved:
            continue
        verdict = table.get(package.name)
        if verdict is not None and verdict.established:
            continue
        if verdict is None:
            detail = (f"crates.io's database snapshot of {snapshot} has no crate of this name; "
                      "it was deleted, renamed, or first published after that snapshot.")
        else:
            age = (now.date() - verdict.created).days
            shortfalls = []
            if age < MINIMUM_AGE_DAYS:
                shortfalls.append(f"it was first released {verdict.created.isoformat()}, {age} days ago "
                                  f"(at least {MINIMUM_AGE_DAYS} are required)")
            if verdict.downloads < MINIMUM_DOWNLOADS:
                shortfalls.append(f"it has {verdict.downloads:,} downloads "
                                  f"(at least {MINIMUM_DOWNLOADS:,} are required)")
            shortfalls.append(
                f"{verdict.independent_dependents} established "
                f"{'crate' if verdict.independent_dependents == 1 else 'crates'} owned by someone else "
                f"{'depends' if verdict.independent_dependents == 1 else 'depend'} on it "
                f"(at least {MINIMUM_INDEPENDENT_DEPENDENTS} are required, or an audit by a recognised organisation)"
            )
            detail = ("Nobody besides its publisher vouches for this crate: " + "; ".join(shortfalls)
                      + ", and none of its owners publishes an established crate.")
            if unreadable_audit_could_admit(table, package.name, now):
                detail += (f" When this computer's crate standing table was built, the audit sets of "
                           f"{', '.join(table.unreadable_audits)} could not be read, and one of them may "
                           "vouch for it; the table is built again once they can be read.")
        suggestion = table.suggestion(package.name)
        if suggestion is not None:
            detail += f" Did you mean `{suggestion}`? That crate is established."
        detail += (" This exact release needs a full audit in supply-chain/audits.toml; on a computer "
                   "that keeps unestablished-crate approvals, the Merge Manager asks the person to "
                   "confirm it before it lands.")
        failures.append((package, detail))
    return failures


def _read_private(path: Path, maximum: int) -> bytes | None:
    try:
        descriptor = os.open(path, os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW)
    except FileNotFoundError:
        return None
    with os.fdopen(descriptor, "rb") as stream:
        metadata = os.fstat(stream.fileno())
        if (not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != os.geteuid()
                or metadata.st_mode & 0o077 or metadata.st_nlink != 1 or metadata.st_size > maximum):
            raise StandingUnavailable(f"{path} is not a private regular file of at most {maximum} bytes")
        return stream.read(maximum + 1)


def _write_private(path: Path, raw: bytes) -> None:
    descriptor, temporary = tempfile.mkstemp(dir=path.parent, prefix=f".{path.name}.")
    try:
        with os.fdopen(descriptor, "wb") as stream:
            stream.write(raw)
        # No fsync: a table a power cut loses is rebuilt by the next check.
        os.replace(temporary, path)
    finally:
        Path(temporary).unlink(missing_ok=True)


def _refresh_state(raw: bytes | None) -> RefreshState | None:
    if raw is None:
        return None
    try:
        value = json.loads(raw.decode("utf-8"))
        checked = value.get("checked")
        return RefreshState(
            datetime.strptime(checked, "%Y-%m-%dT%H:%M:%SZ").replace(tzinfo=timezone.utc)
            if isinstance(checked, str) else None,
            value.get("last_modified") if isinstance(value.get("last_modified"), str) else None,
        )
    except (ValueError, UnicodeDecodeError, AttributeError):
        return None


def _saved_download(raw: bytes | None, now: datetime) -> dict[str, Any]:
    """An interrupted download's record, when its prefix may still be resumed."""
    if raw is None:
        return {}
    try:
        value = json.loads(raw)
        age = now - datetime.strptime(value["started"], "%Y-%m-%dT%H:%M:%SZ").replace(tzinfo=timezone.utc)
        if (value["schema"] == 1 and value["url"] == DUMP_URL
                and timedelta() <= age <= MAXIMUM_TABLE_AGE
                and (value["size"] is None or type(value["size"]) is int
                     and 0 < value["size"] <= MAXIMUM_DUMP_BYTES)):
            return value
    except (ValueError, KeyError, TypeError):
        pass
    return {}


def _open_private_dump(path: Path, flags: int, mode: str) -> Any:
    descriptor = os.open(path, flags | os.O_CLOEXEC | os.O_NOFOLLOW | os.O_NONBLOCK, 0o600)
    stream = os.fdopen(descriptor, mode, buffering=0)
    metadata = os.fstat(descriptor)
    if (not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != os.geteuid()
            or metadata.st_mode & 0o077 or metadata.st_nlink != 1
            or metadata.st_size > MAXIMUM_DUMP_BYTES):
        stream.close()
        raise StandingUnavailable("the saved crates.io dump is not a private bounded regular file")
    return stream


def _owned_folder(folder: Path) -> None:
    """Create `folder` and its missing ancestors as private directories this
    account owns, and hold `folder` itself to that."""

    missing = []
    for ancestor in folder.parents:
        if os.path.lexists(ancestor):
            break
        missing.append(ancestor)
    for ancestor in reversed(missing):
        try:
            ancestor.mkdir(mode=0o700)
        except FileExistsError:
            pass
    owned_directory(folder)


class HostStanding:
    """A crate standing table this process rebuilds from crates.io when it must.

    With `published`, the account's host-only folder: the table and its state
    in its `table/`, the rebuild lock, the dump and its download record beside
    it. Otherwise the table beside the shared public record store, under that
    store's lock and network slots.
    """

    def __init__(
        self,
        *,
        opener: Callable[..., Any],
        user_agent: str,
        directory: Path | None = None,
        published: Path | None = None,
        say: Callable[[str], None] | None = None,
        retry_delays: tuple[float, ...] = DOWNLOAD_RETRY_DELAYS,
    ) -> None:
        if published is not None:
            self.records: GlobalRecordCache | None = None
            _owned_folder(published)
            self.work = published
            self.directory = published / PUBLISHED_TABLE_DIRECTORY
        else:
            self.records = GlobalRecordCache(directory)
            self.directory = self.work = self.records.directory / "crate-standing"
        owned_directory(self.directory)
        self.opener = opener
        self.user_agent = user_agent
        self.say = say or (lambda line: print(line, file=sys.stderr, flush=True))
        self.retry_delays = retry_delays
        self._loaded: tuple[tuple[int, int, int], StandingTable] | None = None

    def _load(self) -> tuple[StandingTable | None, RefreshState]:
        path = self.directory / TABLE_FILENAME
        table = None
        try:
            metadata = path.lstat()
            identity = (metadata.st_ino, metadata.st_mtime_ns, metadata.st_size)
            if self._loaded is not None and self._loaded[0] == identity:
                table = self._loaded[1]
            else:
                raw = _read_private(path, MAXIMUM_TABLE_BYTES)
                if raw is not None:
                    try:
                        table = StandingTable.from_bytes(raw)
                        self._loaded = (identity, table)
                    except StandingUnavailable as error:
                        self.say(f"Ignoring the unreadable crate standing table: {error}")
        except FileNotFoundError:
            pass
        raw_state = _read_private(self.directory / STATE_FILENAME, 65536)
        return table, _refresh_state(raw_state) or RefreshState()

    def current(self, names: Iterable[str], now: datetime) -> StandingTable | None:
        """The host's table if it answers for `names` as it stands, or None when
        it would have to be rebuilt first. Never waits and never downloads."""

        table, state = self._load()
        return table if refresh_reason(table, state, set(names), now) is None else None

    @contextmanager
    def _lock(self, *, blocking: bool = True) -> Any:
        """The rebuild lock: the record store's for its table, and
        `refresh.lock` beside `table/` for the host-only one."""

        if self.records is not None:
            with self.records.lock("crate-standing", LockPurpose.DEPENDENCY_PUBLIC_RECORD,
                                   blocking=blocking) as acquired:
                yield acquired
            return
        path = self.work / REFRESH_LOCK_FILENAME
        descriptor = os.open(path, os.O_RDWR | os.O_CREAT | os.O_CLOEXEC | os.O_NOFOLLOW, 0o600)
        try:
            metadata = os.fstat(descriptor)
            if (not stat.S_ISREG(metadata.st_mode) or metadata.st_uid != os.geteuid()
                    or metadata.st_mode & 0o077 or metadata.st_nlink != 1):
                raise StandingUnavailable(f"{path} is not a private regular file")
            with held_flock(descriptor, LockMode.EXCLUSIVE, purpose=LockPurpose.DEPENDENCY_PUBLIC_RECORD,
                            blocking=blocking) as acquired:
                yield acquired
        finally:
            os.close(descriptor)

    def _network_slot(self) -> Any:
        return self.records.network_slot() if self.records is not None else nullcontext()

    @contextmanager
    def _rebuilding(self) -> Any:
        with ExitStack() as locks:
            if not locks.enter_context(self._lock(blocking=False)):
                self.say("Waiting for another build's crate standing refresh; its download "
                         "and saved partial dump are shared by every checkout on this host.")
                locks.enter_context(self._lock())
            yield

    def table(self, names: Iterable[str], now: datetime, *,
              say: Callable[[str], None] | None = None,
              maximum_age: timedelta = MAXIMUM_TABLE_AGE) -> StandingTable:
        """A table that can answer for `names`, rebuilding the host's when it must."""

        if say is not None:
            # A service shares this reader across threads; each request owns
            # its reporter, never a mutable process-wide output destination.
            reporting = copy.copy(self)
            reporting.say = say
            return reporting.table(names, now, maximum_age=maximum_age)
        names = set(names)
        table, state = self._load()
        if refresh_reason(table, state, names, now, maximum_age) is None:
            return table  # type: ignore[return-value]
        with self._rebuilding():
            # Another process may have rebuilt it while this one waited.
            table, state = self._load()
            reason = refresh_reason(table, state, names, now, maximum_age)
            if reason is None:
                return table  # type: ignore[return-value]
            try:
                return self._refresh(table, state, now, reason)
            except StandingUnavailable as error:
                if usable(table, now):
                    self.say(f"The crate standing table could not be refreshed, so the one from "
                             f"{table.dump_time:%Y-%m-%d} is used: {error}")  # type: ignore[union-attr]
                    return table  # type: ignore[return-value]
                raise

    def _get(self, url: str, headers: dict[str, str]) -> Any:
        if not url.startswith("https://"):
            raise StandingUnavailable("crate standing records require HTTPS")
        request = Request(url, headers={"User-Agent": self.user_agent, **headers})
        response = self.opener(request, timeout=HTTP_TIMEOUT_SECONDS)
        if not response.geturl().startswith("https://"):
            response.close()
            raise StandingUnavailable(f"{url} redirected away from HTTPS")
        return response

    def _audit_set(self, source: str, url: str) -> set[str]:
        """The crate names one recognised audit set covers.

        Raises OSError while the set is briefly out of reach, `_AuditGone`
        when its server says it is gone, and `StandingUnavailable` when what
        it serves is no readable audit set; only the first is worth a retry.
        """

        try:
            with self._get(url, {"Accept": "text/plain"}) as response:
                raw = response.read(MAXIMUM_AUDIT_BYTES + 1)
        except HTTPError as error:
            error.close()
            if error.code in GONE_HTTP_STATUSES:
                raise _AuditGone(f"{url} answered HTTP {error.code}") from error
            raise OSError(f"{url}: {printable_line(str(error), 300)}") from error
        except (URLError, OSError, EOFError, http.client.HTTPException) as error:
            raise OSError(f"{url}: {printable_line(str(error), 300)}") from error
        if len(raw) > MAXIMUM_AUDIT_BYTES:
            raise StandingUnavailable(f"{url} serves more than {MAXIMUM_AUDIT_BYTES} bytes")
        return set(audited_names(raw, f"{source}'s audit set ({url})"))

    def _audit_copy_path(self, source: str) -> Path:
        return self.work / AUDIT_COPY_DIRECTORY / f"{source}.json"

    def _keep_audit_copy(self, source: str, url: str, names: set[str], now: datetime) -> None:
        """Keep what `source` covers, for a later rebuild that cannot read it."""

        try:
            owned_directory(self.work / AUDIT_COPY_DIRECTORY)
            _write_private(self._audit_copy_path(source), json.dumps({
                "schema": AUDIT_COPY_SCHEMA, "source": source, "url": url,
                "fetched": now.strftime("%Y-%m-%dT%H:%M:%SZ"), "crates": sorted(names),
            }, separators=(",", ":")).encode())
        except (OSError, RuntimeError) as error:
            self.say(f"Crate standing audits: no copy of {source}'s audit set could be kept: {error}")

    def _audit_copy(self, source: str, now: datetime) -> tuple[datetime, set[str]] | None:
        """The kept copy of `source` when it is at most `MAXIMUM_AUDIT_COPY_AGE` old."""

        try:
            raw = _read_private(self._audit_copy_path(source), MAXIMUM_AUDIT_COPY_BYTES)
            if raw is None:
                return None
            document = json.loads(raw.decode("utf-8"))
            if document["schema"] != AUDIT_COPY_SCHEMA or document["source"] != source:
                raise ValueError("it describes something else")
            fetched = datetime.strptime(document["fetched"], "%Y-%m-%dT%H:%M:%SZ").replace(tzinfo=timezone.utc)
            names = document["crates"]
            if not isinstance(names, list) or not all(isinstance(name, str) and PACKAGE_NAME.match(name)
                                                      for name in names):
                raise ValueError("its crate names are malformed")
        except (OSError, StandingUnavailable, ValueError, KeyError, TypeError, UnicodeDecodeError) as error:
            self.say(f"Crate standing audits: ignoring the unreadable copy of {source}'s audit set: {error}")
            return None
        if fetched > now or now - fetched > MAXIMUM_AUDIT_COPY_AGE:
            return None
        return fetched, set(names)

    def _audits(self, now: datetime) -> tuple[set[str], tuple[str, ...]]:
        """The crate names the recognised audit sets cover, and the sets the
        table is built without.

        Each set is read on its own and its copy kept. A set out of reach is
        retried on the dump's schedule, one its server says is gone is not,
        and either is then replaced by its kept copy while that is recent
        enough. Without one, the set is left out: an audit only adds a way to
        be established, so its absence refuses crates and never admits one.
        """

        audited: set[str] = set()
        failures: dict[str, str] = {}
        pending = sorted(RECOGNISED_AUDITS)
        for attempt, delay in enumerate(self.retry_delays):
            if not pending:
                break
            if delay:
                self.say(f"Retrying the audit sets of {', '.join(pending)} in {delay:.0f}s "
                         f"(attempt {attempt + 1}/{len(self.retry_delays)}).")
                # sleep: exempt a retry backoff: a public audit set offers nothing to wait on but time
                time.sleep(delay)
            retry = []
            for source in pending:
                url = RECOGNISED_AUDITS[source]
                try:
                    names = self._audit_set(source, url)
                except OSError as error:
                    failures[source] = str(error)
                    retry.append(source)
                    continue
                except (_AuditGone, StandingUnavailable) as error:
                    failures[source] = str(error)
                    continue
                failures.pop(source, None)
                audited |= names
                self._keep_audit_copy(source, url, names, now)
            pending = retry
        unreadable = []
        for source, failure in sorted(failures.items()):
            kept = self._audit_copy(source, now)
            if kept is not None:
                audited |= kept[1]
                self.say(f"Crate standing audits: {source}'s audit set could not be read, so its copy from "
                         f"{kept[0]:%Y-%m-%d} stands in for it: {printable_line(failure, 300)}")
                continue
            unreadable.append(source)
            self.say(f"Crate standing audits: {source}'s audit set could not be read and no copy from the last "
                     f"{MAXIMUM_AUDIT_COPY_AGE.days} days is kept, so the table is built without it. A crate only "
                     f"that set vouches for is refused until it can be read; if this lasts, a newer SeedDesk "
                     f"commit may read it from where it moved: {printable_line(failure, 300)}")
        return audited, tuple(unreadable)

    def _unreadable_returned(self, table: StandingTable, now: datetime) -> bool:
        """Whether any audit set `table` was built without can be read again:
        one attempt each, and nothing else is downloaded."""

        returned = False
        for source in table.unreadable_audits:
            url = RECOGNISED_AUDITS.get(source)
            if url is None:
                continue
            try:
                names = self._audit_set(source, url)
            except (OSError, _AuditGone, StandingUnavailable) as error:
                self.say(f"Crate standing audits: {source}'s audit set still cannot be read: "
                         f"{printable_line(str(error), 300)}")
                continue
            self._keep_audit_copy(source, url, names, now)
            returned = True
        return returned

    def _open_dump(self) -> Any:
        return _open_private_dump(self.work / DUMP_FILENAME, os.O_RDWR | os.O_CREAT, "r+b")

    def _discard_dump(self) -> None:
        (self.work / DOWNLOAD_STATE_FILENAME).unlink(missing_ok=True)
        (self.work / DUMP_FILENAME).unlink(missing_ok=True)

    def _download(self, headers: dict[str, str], now: datetime) -> str | None:
        """Keep a host-wide prefix, resuming only the same HTTP representation.

        Unbuffered writes survive client cancellation and SIGKILL. A complete
        dump is kept until publication, so interruption during parsing also
        costs no second transfer. The caller holds the crate-standing lock.
        """
        saved = _saved_download(_read_private(self.work / DOWNLOAD_STATE_FILENAME, 65536), now)
        with self._open_dump() as output:
            offset = output.seek(0, os.SEEK_END)
            if offset and offset == saved.get("size"):
                self.say(f"Crate standing download: reusing the complete saved dump ({offset:,} bytes).")
                return saved.get("last_modified")
            validator = saved.get("validator")
            resumable = (saved.get("validator_header") in ("ETag", "Last-Modified")
                         and isinstance(validator, str) and 0 < len(validator) <= 1024
                         and "\r" not in validator and "\n" not in validator
                         and (saved.get("size") is None or offset < saved["size"]))
            if offset and not resumable:
                self.say("Crate standing download: the saved prefix has no usable validator; restarting safely.")
                output.truncate(0)
                offset = 0
            request_headers = {**headers, "Accept-Encoding": "identity"}
            if offset:
                request_headers.pop("If-Modified-Since", None)
                request_headers.update({"Range": f"bytes={offset}-", "If-Range": validator})
                self.say(f"Crate standing download: resuming at offset {offset:,} bytes.")
            with self._network_slot():
                try:
                    response = self._get(DUMP_URL, request_headers)
                except HTTPError as error:
                    if error.code != 416 or not offset:
                        raise
                    error.close()
                    self.say("Crate standing download: the server rejected the saved range; restarting safely.")
                    offset = 0
                    response = self._get(DUMP_URL, {**headers, "Accept-Encoding": "identity"})
                with response:
                    status = getattr(response, "status", 200)
                    length = response.headers.get("Content-Length")
                    if length is not None and not str(length).isdigit():
                        raise StandingUnavailable("the database dump has an invalid Content-Length")
                    expected = int(length) if length is not None else None
                    if response.headers.get("Content-Encoding", "identity") != "identity":
                        raise StandingUnavailable("the database dump has an unexpected HTTP content encoding")
                    if status == 206:
                        match = re.fullmatch(r"bytes (\d+)-(\d+)/(\d+)", response.headers.get("Content-Range", ""))
                        if match is None:
                            raise StandingUnavailable("the database dump has an invalid Content-Range")
                        start, end, total = map(int, match.groups())
                        if (not offset or start != offset or end != total - 1
                                or total <= offset or saved.get("size") not in (None, total)
                                or expected not in (None, total - offset)
                                or response.headers.get(saved.get("validator_header", "ETag"), validator) != validator):
                            raise StandingUnavailable("the database dump's resumed range does not match the saved prefix")
                        expected = total
                    elif status == 200:
                        if offset:
                            self.say("Crate standing download: the dump changed or the server ignored Range; restarting safely.")
                        offset = 0
                    else:
                        raise StandingUnavailable(f"unexpected database dump HTTP status {status}")
                    if expected is not None and not 0 < expected <= MAXIMUM_DUMP_BYTES:
                        raise StandingUnavailable("the database dump's expected size is outside the download limit")
                    if not offset:
                        output.seek(0)
                        output.truncate(0)
                    etag = response.headers.get("ETag")
                    validator_header = "ETag" if etag and not etag.startswith("W/") else "Last-Modified"
                    next_validator = response.headers.get(validator_header)
                    if offset and next_validator is None:
                        validator_header = saved["validator_header"]
                        next_validator = validator
                    saved = {"schema": 1, "url": DUMP_URL, "size": expected, "complete": False,
                             "validator_header": validator_header,
                             "validator": next_validator,
                             "last_modified": response.headers.get("Last-Modified"),
                             "started": now.strftime("%Y-%m-%dT%H:%M:%SZ")}
                    _write_private(self.work / DOWNLOAD_STATE_FILENAME, json.dumps(saved).encode())
                    progress = _Progress(self.say, "download", expected, offset)
                    while True:
                        chunk = response.read(DOWNLOAD_CHUNK_BYTES)
                        if not chunk:
                            break
                        if progress.count + len(chunk) > min(expected or MAXIMUM_DUMP_BYTES, MAXIMUM_DUMP_BYTES):
                            raise StandingUnavailable("the database dump exceeds its expected size or download limit")
                        written = output.write(chunk)
                        progress.advance(written)
                        if written != len(chunk):
                            raise OSError("short write of the database dump; prefix saved")
                    progress.report()
                    if expected is not None and progress.count != expected:
                        raise EOFError(f"the database dump ended at {progress.count:,} of {expected:,} bytes; prefix saved")
                    saved.update(complete=True, size=progress.count)
                    _write_private(self.work / DOWNLOAD_STATE_FILENAME, json.dumps(saved).encode())
                    return saved["last_modified"]

    def _refresh(self, table: StandingTable | None, state: RefreshState, now: datetime, reason: str) -> StandingTable:
        conditional = usable(table, now) and state.last_modified is not None
        if usable(table, now) and table.unreadable_audits and reason == unreadable_reason(table):  # type: ignore[union-attr]
            # Only missing audit sets are wrong with this table: ask for them
            # before downloading anything, and keep the table while they stay away.
            self.say(f"Crate standing audits: asking again for the audit sets of "
                     f"{', '.join(table.unreadable_audits)}.")  # type: ignore[union-attr]
            if not self._unreadable_returned(table, now):  # type: ignore[arg-type]
                self._write_state(RefreshState(now, state.last_modified))
                return table  # type: ignore[return-value]
            # The dump may be unchanged, but the verdicts are not.
            conditional = False
        self.say(
            f"Refreshing the crates.io crate standing table because {reason}. This downloads "
            "crates.io's public database dump (about 2 GB); progress follows, and interrupted "
            "downloads retain their prefix for the next attempt. Every SeedDesk "
            f"checkout on this host then reuses the table for up to {MAXIMUM_TABLE_AGE.days} days."
        )
        last_error: BaseException | None = None
        audits: tuple[set[str], tuple[str, ...]] | None = None
        for attempt, delay in enumerate(self.retry_delays):
            if delay:
                self.say(f"Retrying the crates.io database dump in {delay:.0f}s "
                         f"(attempt {attempt + 1}/{len(self.retry_delays)}): "
                         f"{printable_line(str(last_error), 300)}")
                # sleep: exempt a retry backoff: the public dump offers nothing to wait on but time
                time.sleep(delay)
            started = time.monotonic()
            try:
                headers = {"Accept": "application/gzip"}
                if conditional:
                    headers["If-Modified-Since"] = state.last_modified  # type: ignore[assignment]
                try:
                    last_modified = self._download(headers, now)
                except HTTPError as error:
                    if error.code == 304 and conditional:
                        error.close()
                        self._discard_dump()
                        self._write_state(RefreshState(now, state.last_modified))
                        self.say("crates.io's database dump has not changed since the table was computed.")
                        return table  # type: ignore[return-value]
                    raise
                if audits is None:
                    # After the dump, so an offline computer fails on the dump
                    # alone instead of first waiting out every set's retries.
                    self.say("Crate standing audits: fetching the recognised public audit sets.")
                    audits = self._audits(now)
                audited, unreadable = audits
                try:
                    with self._open_dump() as dump:
                        facts = read_dump(dump, say=self.say, size=os.fstat(dump.fileno()).st_size)
                except (StandingUnavailable, EOFError, tarfile.TarError):
                    self._discard_dump()
                    raise
                self.say(f"Crate standing index: computing verdicts for {len(facts.names):,} crates.")
                refreshed = StandingTable(compute(facts, audited, now.date()),
                                          dump_time=facts.dump_time,  # type: ignore[arg-type]
                                          unreadable_audits=unreadable)
                if now - refreshed.dump_time > MAXIMUM_TABLE_AGE:
                    self._discard_dump()
                    raise StandingUnavailable(
                        f"crates.io's newest database dump is from {refreshed.dump_time:%Y-%m-%d}, "
                        f"more than {MAXIMUM_TABLE_AGE.days} days ago"
                    )
                _write_private(self.directory / TABLE_FILENAME, refreshed.to_bytes())
                self._write_state(RefreshState(now, last_modified if isinstance(last_modified, str) else None))
                self._discard_dump()
                established = sum(1 for verdict in refreshed.verdicts.values() if verdict.established)
                self.say(f"Crate standing table refreshed from crates.io's dump of "
                         f"{refreshed.dump_time:%Y-%m-%d} in {time.monotonic() - started:.0f}s: "
                         f"{established:,} of {len(refreshed.verdicts):,} crates are established"
                         + (f", without the audit sets of {', '.join(unreadable)}." if unreadable else "."))
                return refreshed
            except (URLError, OSError, EOFError, tarfile.TarError, http.client.HTTPException) as error:
                # Every network failure and interrupted transfer is retried;
                # HTTPError and TimeoutError are among them.
                if isinstance(error, HTTPError):
                    error.close()
                last_error = error
            except StandingUnavailable as error:
                last_error = error
                break
        raise StandingUnavailable(f"the crate standing table could not be refreshed: "
                                  f"{printable_line(str(last_error), 300)}")

    def _write_state(self, state: RefreshState) -> None:
        _write_private(self.directory / STATE_FILENAME, json.dumps({
            "schema": 1,
            "checked": state.checked.strftime("%Y-%m-%dT%H:%M:%SZ") if state.checked else None,
            "last_modified": state.last_modified,
        }, separators=(",", ":")).encode())


#: A gate runner server never builds the table itself: the trusted service on
#: the person's machine sends each job there the verdicts of exactly the crates
#: its checkout's lockfiles name, and the job reads them from the file this
#: variable names. Rebuilding the table means downloading crates.io's whole
#: database dump, which a server must not do.
SUPPLIED_ENVIRONMENT = "SEEDDESK_CRATE_STANDING_SUPPLIED"
SUPPLIED_SCHEMA = 1
MAXIMUM_SUPPLIED_BYTES = 4 * 1024 * 1024



class _SuppliedTable(StandingTable):
    def __init__(self, verdicts: dict[str, Verdict], suggestions: dict[str, str], **fields: Any) -> None:
        super().__init__(verdicts, **fields)
        self.suggestions = suggestions

    def suggestion(self, name: str) -> str | None:
        return self.suggestions.get(name)


class SuppliedStanding:
    """The verdicts the trusted service sent a gate runner server's job. It
    never downloads anything: a crate it was not sent is refused as unknown
    to this job, never judged."""

    def __init__(self, path: Path) -> None:
        self.path = Path(path)
        self._table: tuple[_SuppliedTable, set[str]] | None = None

    def load(self) -> tuple[_SuppliedTable, set[str]]:
        if self._table is None:
            try:
                with self.path.open("rb") as stream:
                    raw = stream.read(MAXIMUM_SUPPLIED_BYTES + 1)
                if len(raw) > MAXIMUM_SUPPLIED_BYTES:
                    raise ValueError("the file is too large")
                document = json.loads(gzip.decompress(raw).decode("utf-8"))
                if document["schema"] != SUPPLIED_SCHEMA:
                    raise ValueError("unknown schema")
                if document["rules"] != RULES_DIGEST:
                    raise ValueError("this machine sent verdicts computed under different rules")
                dump_time = datetime.strptime(document["dump_time"], "%Y-%m-%dT%H:%M:%SZ").replace(tzinfo=timezone.utc)
                verdicts = {}
                for name, (route, created, downloads, independent) in document["crates"].items():
                    if route and route not in ROUTES:
                        raise ValueError(f"unknown standing route {route!r}")
                    verdicts[name] = Verdict(route, date.fromisoformat(created), int(downloads), int(independent))
                suggestions = {str(name): str(value) for name, value in document["suggestions"].items()}
                asked = {_normalised(str(name)) for name in document["names"]}
                unreadable = audit_set_names(document.get("unreadable_audits", []))
            except (OSError, EOFError, ValueError, KeyError, TypeError, AttributeError, UnicodeDecodeError) as error:
                raise StandingUnavailable(f"the crate standing sent to this gate runner server is unreadable: {error}") from error
            self._table = (_SuppliedTable(verdicts, suggestions, dump_time=dump_time, rules=RULES_DIGEST,
                                          unreadable_audits=unreadable), asked)
        return self._table

    def table(self, names: Iterable[str], now: datetime, *, say: Callable[[str], None] | None = None) -> StandingTable:
        table, asked = self.load()
        missing = sorted(name for name in set(names) if _normalised(name) not in asked)
        if missing:
            raise StandingUnavailable(
                f"the trusted service sent this gate runner server no standing for "
                f"{', '.join(missing[:5])}{' and more' if len(missing) > 5 else ''}: it sends the crates the "
                "checkout's tracked lockfiles name, and a server never downloads crates.io's database dump")
        return table


