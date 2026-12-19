"""An exact-name Archive store behind the recipe's guest-forward interface.

The builder supplies frozen database digests and a pinned keyring bootstrap.
Unsigned databases are digest-authenticated, never implicitly trusted because
a server omitted a signature. Packages are authenticated before publication
or delivery. HTTP framing, ranges and the event vocabulary are shared with
the historical store; its APT implementation is unchanged.
"""

from __future__ import annotations

import base64
import binascii
from contextlib import contextmanager
from dataclasses import asdict, dataclass, field
import datetime
import hashlib
import http.client
import io
import json
import os
from pathlib import Path, PurePosixPath
import re
import subprocess
import tarfile
import tempfile
from typing import Callable
import urllib.error
import urllib.parse
import urllib.request

import atomic_file
from lock_context import LockMode, LockPurpose, held_flock
from release_signatures import PrivateKeyring
from .. import package_store as transport

NAME = re.compile(r"[a-zA-Z0-9@_+][a-zA-Z0-9@_.+\-]{0,254}")
COMPONENT = re.compile(r"[A-Za-z0-9@_+][A-Za-z0-9@_.+:~\-]{0,510}")
VERSION = re.compile(r"(?:[0-9]+:)?[a-zA-Z0-9][a-zA-Z0-9.+_~\-]{0,254}")
SHA256 = re.compile(r"[0-9a-f]{64}")
MAX_DATABASE_BYTES = 32 * 1024 * 1024
MAX_METADATA_BYTES = 256 * 1024 * 1024
MAX_DESC_BYTES = 256 * 1024
MAX_RECORDS = 100_000
MAX_PACKAGE_BYTES = 4 * 1024 * 1024 * 1024
MAX_SIGNATURE_BYTES = 64 * 1024
MAX_CLEANUP_ENTRIES = 128
MAX_MANIFEST_BYTES = 32 * 1024 * 1024
STORE_DIRECTORY_NAME = "arch-provisioning-store"
GUEST_ADDRESS = transport.GUEST_ADDRESS
GUEST_PORT = transport.GUEST_PORT
GUEST_REQUEST_TIMEOUT_SECONDS = transport.GUEST_REQUEST_TIMEOUT_SECONDS
guestfwd_rule = transport.guestfwd_rule
summarize_log = transport.summarize_log


class StoreError(ValueError):
    """Missing or unauthenticated provisioning inputs, never a usable cache hit."""


digest = transport.sha256_bytes
canonical = transport.canonical_json


def check_digest(value: str) -> None:
    if not isinstance(value, str) or SHA256.fullmatch(value) is None:
        raise StoreError("an Archive input needs an exact SHA256 digest")


def check_date(value: str) -> None:
    try:
        parsed = datetime.datetime.strptime(value, "%Y/%m/%d")
    except (ValueError, TypeError) as error:
        raise StoreError("an Archive date must be YYYY/MM/DD") from error
    if parsed.strftime("%Y/%m/%d") != value:
        raise StoreError("an Archive date must be YYYY/MM/DD")


def snapshot_reference_time(date: str) -> int:
    """Judge Arch signatures and keys at the pinned Archive snapshot day's last UTC second so
    post-snapshot key expiry does not break pinned packages while keys expired or revoked by then
    remain refused.
    """
    check_date(date)
    day = datetime.datetime.strptime(date, "%Y/%m/%d").replace(tzinfo=datetime.timezone.utc)
    return int((day + datetime.timedelta(days=1, seconds=-1)).timestamp())


def check_reference_time(value: int) -> None:
    if type(value) is not int or value <= 0:
        raise StoreError("the Arch signature reference time must be a positive whole number of seconds")


def parse_sections(text: str) -> dict[str, tuple[str, ...]]:
    """Pacman's percent-delimited desc format; reject ambiguous sections."""
    result: dict[str, list[str]] = {}
    current = None
    for line in text.splitlines():
        if not line:
            continue
        if re.fullmatch(r"%[A-Z0-9_]+%", line):
            current = line[1:-1]
            if current in result:
                raise StoreError(f"duplicate package metadata section {current}")
            result[current] = []
        elif current is None:
            raise StoreError("package metadata has no section header")
        else:
            result[current].append(line)
    return {key: tuple(values) for key, values in result.items()}


def scalar(fields: dict[str, tuple[str, ...]], name: str) -> str:
    values = fields.get(name, ())
    if len(values) != 1:
        raise StoreError(f"package metadata needs exactly one {name}")
    return values[0]


@dataclass(frozen=True)
class PackageRecord:
    name: str
    version: str
    architecture: str
    filename: str
    sha256: str
    size: int
    signature: str = ""  # Database PGPSIG, base64 of the detached signature.
    depends: tuple[str, ...] = ()
    provides: tuple[str, ...] = ()
    conflicts: tuple[str, ...] = ()
    # Preserve all remaining authenticated fields when building the curated
    # repository (BASE, ISIZE, licenses, replacements, description, etc.).
    metadata: tuple[tuple[str, tuple[str, ...]], ...] = ()

    def __post_init__(self) -> None:
        if NAME.fullmatch(self.name) is None or VERSION.fullmatch(self.version) is None:
            raise StoreError("invalid Archive package name or version")
        if self.architecture not in ("x86_64", "any"):
            raise StoreError("the Archive package is not for the guest architecture")
        # ALPM permits full versions both with and without epoch in filenames;
        # the authenticated FILENAME field selects the exact spelling.
        versions = {self.version, self.version.split(':')[-1]}
        expected = {f"{self.name}-{version}-{self.architecture}.pkg.tar.{extension}"
                    for version in versions for extension in ("zst", "xz", "gz")}
        if self.filename not in expected:
            raise StoreError("the Archive filename disagrees with its package version")
        check_digest(self.sha256)
        if type(self.size) is not int or not 0 < self.size <= MAX_PACKAGE_BYTES:
            raise StoreError("the Archive package size exceeds its bound")
        if self.signature:
            try:
                signature = base64.b64decode(self.signature, validate=True)
            except (ValueError, binascii.Error) as error:
                raise StoreError("invalid package PGPSIG") from error
            if not 0 < len(signature) <= MAX_SIGNATURE_BYTES:
                raise StoreError("the package signature exceeds its bound")
        reserved = {"FILENAME", "NAME", "VERSION", "ARCH", "CSIZE", "SHA256SUM",
                    "PGPSIG", "DEPENDS", "PROVIDES", "CONFLICTS"}
        keys = [key for key, _ in self.metadata]
        if len(keys) != len(set(keys)) or any(key in reserved or re.fullmatch(r"[A-Z0-9_]+", key) is None for key in keys):
            raise StoreError("ambiguous additional package metadata")
        if any(not value or "\n" in value or "\r" in value for _, values in self.metadata for value in values):
            raise StoreError("invalid additional package metadata")

    def identity(self) -> dict:
        return asdict(self)


def parse_database(data: bytes) -> tuple[PackageRecord, ...]:
    """Parse a bounded gzip/xz/plain tar without extracting any filesystem path."""
    if len(data) > MAX_DATABASE_BYTES:
        raise StoreError("the pacman database exceeds its compressed bound")
    records = []
    names = set()
    expanded = 0
    members = 0
    try:
        with tarfile.open(fileobj=io.BytesIO(data), mode="r|*") as archive:
            for member in archive:
                members += 1
                expanded += max(0, member.size) + 512
                if expanded > MAX_METADATA_BYTES or members > MAX_RECORDS * 4:
                    raise StoreError("the pacman database exceeds its expanded bound")
                parts = PurePosixPath(member.name).parts
                if member.name.startswith("/") or ".." in parts or len(parts) > 2:
                    raise StoreError("the pacman database contains an unsafe member")
                if member.isdir():
                    continue
                if not member.isfile() or len(parts) != 2 or parts[-1] != "desc":
                    raise StoreError("the pacman database contains an unexpected member")
                if not 0 < member.size <= MAX_DESC_BYTES:
                    raise StoreError("the pacman desc exceeds its bound")
                fields = parse_sections(archive.extractfile(member).read().decode("utf-8"))
                size_text = scalar(fields, "CSIZE")
                if not size_text.isdecimal():
                    raise StoreError("invalid package CSIZE")
                record = PackageRecord(
                    scalar(fields, "NAME"), scalar(fields, "VERSION"), scalar(fields, "ARCH"),
                    scalar(fields, "FILENAME"), scalar(fields, "SHA256SUM"), int(size_text),
                    scalar(fields, "PGPSIG") if "PGPSIG" in fields else "",
                    fields.get("DEPENDS", ()), fields.get("PROVIDES", ()), fields.get("CONFLICTS", ()),
                    tuple((key, fields[key]) for key in sorted(fields) if key not in
                          {"FILENAME", "NAME", "VERSION", "ARCH", "CSIZE", "SHA256SUM",
                           "PGPSIG", "DEPENDS", "PROVIDES", "CONFLICTS"}),
                )
                if record.name in names or len(records) >= MAX_RECORDS:
                    raise StoreError("duplicate or excessive package records")
                names.add(record.name)
                records.append(record)
    except (tarfile.TarError, OSError, EOFError, UnicodeError) as error:
        raise StoreError("the pacman database is malformed or truncated") from error
    if not records:
        raise StoreError("the pacman database contains no packages")
    return tuple(sorted(records, key=lambda record: record.name))


@dataclass(frozen=True)
class DatabasePin:
    repository: str
    sha256: str
    date: str | None = None  # None: trusted, frozen host sync database.
    signature_sha256: str | None = None  # Explicit unsigned metadata when None.

    def __post_init__(self) -> None:
        if NAME.fullmatch(self.repository) is None:
            raise StoreError("invalid Archive repository")
        check_digest(self.sha256)
        if self.date is not None:
            check_date(self.date)
        if self.signature_sha256 is not None:
            check_digest(self.signature_sha256)


@dataclass(frozen=True)
class RepositoryDatabase:
    pin: DatabasePin
    records: tuple[PackageRecord, ...]

    def identity(self) -> dict:
        return asdict(self.pin)


def authenticate_database(data: bytes, pin: DatabasePin, *, signature: bytes | None = None,
                          verify: Callable[[Path, bytes], None] | None = None) -> RepositoryDatabase:
    if digest(data) != pin.sha256:
        raise StoreError("the pacman database digest disagrees with its pin")
    if pin.signature_sha256 is None:
        if signature is not None:
            raise StoreError("a published database signature needs its own pinned input")
    else:
        if signature is None or digest(signature) != pin.signature_sha256 or verify is None:
            raise StoreError("the required database signature is absent or disagrees with its pin")
        with tempfile.TemporaryDirectory(prefix="seeddesk-archive-db-") as directory:
            path = Path(directory) / "database"
            atomic_file.write_bytes(path, data)
            verify(path, signature)
    return RepositoryDatabase(pin, parse_database(data))


@dataclass(frozen=True)
class KeyringPin:
    package_sha256: str
    keyring_sha256: str
    trusted_sha256: str
    revoked_sha256: str

    def __post_init__(self) -> None:
        for value in asdict(self).values():
            check_digest(value)


class GpgVerifier(PrivateKeyring):
    """Private PGP trust DB from pinned bootstrap files only (no host keyring, keyserver, or user
    options; scripts/release_signatures.py owns it). Arch master ownertrust and revocations still
    apply, with expiry/revocation judged at reference_time rather than host clock.
    """
    error = StoreError

    def command(self, arguments: list[str], **kwargs) -> bytes:
        try:
            return super().command(arguments, **kwargs)
        except StoreError as error:
            if isinstance(error.__cause__, FileNotFoundError):
                raise StoreError("Arch guest package verification needs virtual-machine-package-signatures "
                                 f"({self.executable}). Install the mapped development packages with "
                                 "sudo make run-fast; "
                                 "on Arch, install gnupg with sudo pacman -Syu --needed gnupg.") from error
            raise

    def __init__(self, home: Path, pin: KeyringPin, files: dict[str, bytes], *, reference_time: int,
                 executable: str = "/usr/bin/gpg", run: Callable = subprocess.run) -> None:
        check_reference_time(reference_time)
        if home.exists():
            raise StoreError("signature verification needs a fresh private keyring directory")
        expected = {"archlinux.gpg": pin.keyring_sha256,
                    "archlinux-trusted": pin.trusted_sha256, "archlinux-revoked": pin.revoked_sha256}
        if set(files) != set(expected) or any(digest(files[name]) != value for name, value in expected.items()):
            raise StoreError("the Arch keyring bootstrap disagrees with its pins")
        try:
            self.revoked = frozenset(files["archlinux-revoked"].decode("ascii").splitlines())
            trusted = files["archlinux-trusted"].decode("ascii").splitlines()
        except UnicodeError as error:
            raise StoreError("malformed Arch trust policy") from error
        if any(re.fullmatch(r"[A-F0-9]{40}", value) is None for value in self.revoked) or not trusted or any(
                re.fullmatch(r"[A-F0-9]{40}:[456]:", value) is None for value in trusted):
            raise StoreError("malformed Arch trust policy")
        self.masters = {value.split(":")[0]: int(value.split(":")[1]) for value in trusted}
        if len(self.masters) != len(trusted) or self.revoked.intersection(self.masters):
            raise StoreError("ambiguous or revoked Arch master trust")
        self.certified = set()
        super().__init__(home, (files["archlinux.gpg"],), executable=executable, run=run,
                         reference_time=reference_time, options=(
            "--trust-model", "pgp",
            *[option for master in sorted(self.masters) for option in ("--trusted-key", master)]))
        self._command(["--import-ownertrust"], input=files["archlinux-trusted"])
        self._command(["--check-trustdb"])

    def _command(self, arguments: list[str], **kwargs) -> bytes:
        return self.command(arguments, **kwargs)

    def __call__(self, path: Path, signature: bytes) -> None:
        if not 0 < len(signature) <= MAX_SIGNATURE_BYTES:
            raise StoreError("a required package signature is absent or too large")
        verification = self.verify(path, signature)
        signers = [key for signer in verification.signers for key in (signer.signing_key, signer.primary_key)]
        if (verification.refused() or not {"TRUST_FULLY", "TRUST_ULTIMATE"}.intersection(verification.tags)
                or self.revoked.intersection(signers)):
            raise StoreError("the package signature is invalid, expired, revoked or not fully trusted")
        for signer in verification.signers:
            self._require_master_certifications(signer.primary_key)

    def _require_master_certifications(self, primary: str) -> None:
        """Enforce Arch's 3-marginal or 1-full master certification rule without generating a local
        secret key/agent: --trusted-key alone accepts one marginal master, so valid, non-expired,
        non-revoked UID certifications are verified.
        """
        if primary in self.certified:
            return
        # Recheck certifications cryptographically. GPG's cached result does
        # not authenticate an asserted issuer fingerprint in field 13.
        active_masters = set()
        for master in self.masters:
            listing = self._command(["--with-colons", "--with-fingerprint", "--no-sig-cache", "--check-sigs", master])
            fields = [line.split(":") for line in listing.decode().splitlines()]
            pubs = [row for row in fields if row[0] == "pub"]
            fingerprints = [row[9] for row in fields if row[0] == "fpr" and len(row) > 9]
            if (master not in self.revoked and len(pubs) == 1 and len(pubs[0]) > 6 and master in fingerprints
                    and pubs[0][1] not in ("r", "e", "d")
                    and (pubs[0][6] in ("", "0") or
                         (pubs[0][6].isdecimal() and int(pubs[0][6]) > self.reference_time))):
                active_masters.add(master)
        if primary in self.masters:
            if primary not in active_masters:
                raise StoreError("the signing Arch master is revoked or expired")
            self.certified.add(primary)
            return
        output = self._command(["--with-colons", "--with-fingerprint", "--no-sig-cache", "--check-sigs", primary])
        authorities = {}
        accepted = False
        active_uid = False
        def enough():
            levels = [self.masters[fingerprint] for fingerprint, valid in authorities.items() if valid]
            return sum(level == 4 for level in levels) >= 3 or any(level >= 5 for level in levels)
        for line in output.decode("utf-8", "replace").splitlines():
            fields = line.split(":")
            if fields[0] in ("uid", "uat", "sub", "pub"):
                accepted = accepted or (active_uid and enough())
                authorities = {}
                active_uid = fields[0] == "uid" and fields[1] not in ("r", "e", "d")
                continue
            if fields[0] not in ("sig", "rev") or len(fields) < 13 or fields[1] != "!":
                continue
            master = fields[12]
            if master not in active_masters or fields[4] != master[-16:]:
                continue
            expires = fields[6]
            if expires not in ("", "0") and (not expires.isdecimal() or int(expires) <= self.reference_time):
                continue
            if fields[0] == "rev":
                authorities[master] = False
            elif fields[10].startswith(("10", "11", "12", "13")) and master not in authorities:
                authorities[master] = True
        accepted = accepted or (active_uid and enough())
        # A revoked certification is present in the mapping only to prevent
        # an older certificate later in the output from counting again.
        if not accepted:
            raise StoreError("the signing key lacks sufficient pinned Arch master certifications")
        self.certified.add(primary)


def bootstrap_files(package: Path, pin: KeyringPin) -> dict[str, bytes]:
    """Read only pinned trust-policy members without executing or extracting paths. Host zstd
    decompresses while Python bounds the expanded stream and always terminates/reaps the
    decompressor, even on early failure.
    """
    if file_digest(package, MAX_DATABASE_BYTES)[0] != pin.package_sha256:
        raise StoreError("the keyring bootstrap archive disagrees with its pin")
    expected = {"archlinux.gpg": pin.keyring_sha256, "archlinux-trusted": pin.trusted_sha256,
                "archlinux-revoked": pin.revoked_sha256}
    result = {}
    process = None
    try:
        if package.name.endswith(".zst"):
            try:
                process = subprocess.Popen(["/usr/bin/zstd", "--decompress", "--stdout", "--", str(package)],
                                           stdout=subprocess.PIPE, stderr=subprocess.DEVNULL)
            except FileNotFoundError as error:
                raise StoreError("Arch guest package extraction needs virtual-machine-package-compression "
                                 "(/usr/bin/zstd). Install the mapped development packages with "
                                 "sudo make run-fast; "
                                 "on Arch, install zstd with sudo pacman -Syu --needed zstd.") from error
            source = process.stdout
        else:
            source = open(package, "rb")
        with source, tarfile.open(fileobj=source, mode="r|*") as archive:
            expanded = 0
            members = 0
            for member in archive:
                expanded += max(0, member.size) + 512
                members += 1
                if expanded > MAX_METADATA_BYTES or members > MAX_RECORDS:
                    raise StoreError("the keyring bootstrap exceeds its expanded bound")
                prefix = "usr/share/pacman/keyrings/"
                if not member.name.startswith(prefix):
                    continue
                name = member.name[len(prefix):]
                if name not in expected:
                    continue
                if name in result or not member.isfile() or not 0 <= member.size <= MAX_DATABASE_BYTES:
                    raise StoreError("the keyring bootstrap has an invalid policy member")
                data = archive.extractfile(member).read()
                if digest(data) != expected[name]:
                    raise StoreError("the keyring bootstrap policy disagrees with its pins")
                result[name] = data
    except (OSError, tarfile.TarError, EOFError) as error:
        raise StoreError("the keyring bootstrap is malformed or truncated") from error
    finally:
        if process is not None:
            process.stdout.close()
            process.terminate()
            try:
                process.wait(timeout=10)
            except subprocess.TimeoutExpired:
                process.kill()
                process.wait()
    if set(result) != set(expected):
        raise StoreError("the keyring bootstrap has missing policy files")
    return result


def archive_urls(record: PackageRecord, origin: str, date: str | None,
                 repository: str) -> tuple[str, ...]:
    """A dated origin and the identical archive fallback, never a latest mirror."""
    prefix = origin.rstrip("/")
    archive = f"{prefix}/packages/{record.name[0]}/{record.name}/{record.filename}"
    if date is None:
        return (archive,)
    check_date(date)
    return (f"{prefix}/repos/{date}/{repository}/os/x86_64/{record.filename}", archive)


@dataclass(frozen=True)
class Resource:
    target: str
    origins: tuple[str, ...]
    sha256: str
    size: int
    package: PackageRecord | None = None
    signature_sha256: str | None = None

    def __post_init__(self) -> None:
        parts = self.target.split("/")
        if not self.target.startswith("/arch/") or any(
                COMPONENT.fullmatch(part) is None for part in parts[1:]):
            raise StoreError("invalid exact Archive request target")
        check_digest(self.sha256)
        if self.signature_sha256 is not None:
            check_digest(self.signature_sha256)
        if type(self.size) is not int or not 0 < self.size <= MAX_PACKAGE_BYTES:
            raise StoreError("invalid Archive resource size")
        if self.package is not None and (self.sha256, self.size) != (self.package.sha256, self.package.size):
            raise StoreError("the package download disagrees with its database record")
        if self.package is not None and parts[-1] != self.package.filename:
            raise StoreError("the served package name disagrees with its database record")
        if self.package is None and not parts[-1].endswith((".db", ".db.tar.gz", ".db.tar.xz")):
            raise StoreError("an unsigned resource must be an explicitly pinned database")
        if not self.origins and (self.package is not None or self.signature_sha256 is not None):
            raise StoreError("an Archive resource needs an exact origin")
        if self.package is not None and self.signature_sha256 is not None:
            raise StoreError("a package signature is bound by its package record")
        if self.package is None and self.size > MAX_DATABASE_BYTES:
            raise StoreError("a database resource exceeds its bound")
        for url in self.origins:
            parsed = urllib.parse.urlsplit(url)
            if parsed.scheme != "https" or not parsed.netloc or parsed.username or parsed.password or parsed.query or parsed.fragment:
                raise StoreError("an Archive origin must be a fixed HTTPS URL")

    @property
    def key(self) -> str:
        # Reuse equal authenticated bytes across plans, dates and origins.
        # Delivery paths are allowlisted by this plan, not cache identity.
        signature = self.signature_sha256
        if self.package is not None:
            signature = digest(base64.b64decode(self.package.signature)) if self.package.signature else "required"
        return digest(canonical({"sha256": self.sha256, "size": self.size, "signature": signature}))


@dataclass(frozen=True)
class StoreConfig:
    store: Path
    resources: tuple[Resource, ...]
    keyring: KeyringPin
    log: Path | None = None
    fetch_budget_seconds: float = transport.FETCH_BUDGET_SECONDS
    socket_timeout_seconds: float = transport.SOCKET_TIMEOUT_SECONDS
    retry_pause_seconds: float = transport.RETRY_PAUSE_SECONDS
    external: tuple[tuple[str, str], ...] = ()
    # When package signatures and keys are judged; see snapshot_reference_time.
    reference_time: int = field(kw_only=True)

    def __post_init__(self) -> None:
        check_reference_time(self.reference_time)
        targets = [resource.target for resource in self.resources]
        if len(targets) != len(set(targets)) or len(targets) > MAX_RECORDS:
            raise StoreError("duplicate or excessive Archive targets")
        if any(target.endswith(".sig") for target in targets):
            raise StoreError("signatures are served only with their exact authenticated object")
        if min(self.fetch_budget_seconds, self.socket_timeout_seconds) <= 0 or self.retry_pause_seconds < 0:
            raise StoreError("invalid Archive transfer budgets")
        if len(dict(self.external)) != len(self.external):
            raise StoreError("duplicate external resources")
        for sha256, url in self.external:
            check_digest(sha256)
            parsed = urllib.parse.urlsplit(url)
            if parsed.scheme != "https" or not parsed.netloc or parsed.username or parsed.password or parsed.fragment:
                raise StoreError("invalid pinned external origin")


def open_url(url: str, timeout: float, headers: dict[str, str]) -> object:
    request = urllib.request.Request(url, headers={"User-Agent": transport.USER_AGENT, **headers})
    return urllib.request.urlopen(request, timeout=timeout)


def file_digest(path: Path, limit: int) -> tuple[str, int]:
    hasher = hashlib.sha256()
    size = 0
    with open(path, "rb") as source:
        while chunk := source.read(transport.CHUNK_BYTES):
            size += len(chunk)
            if size > limit:
                raise StoreError("an Archive object exceeds its bound")
            hasher.update(chunk)
    return hasher.hexdigest(), size


class Store:
    def __init__(self, config: StoreConfig, verify: Callable[[Path, bytes], None], *,
                 opener: Callable = open_url, clock: transport.Clock = transport.SYSTEM_CLOCK,
                 log: transport.EventLog | None = None) -> None:
        self.config, self.verify, self.opener, self.clock = config, verify, opener, clock
        self.log = log if log is not None else transport.EventLog(config.log)
        self.targets = {resource.target: resource for resource in config.resources}

    @contextmanager
    def _entry_lock(self, resource: Resource):
        deadline = self.clock.monotonic() + self.config.fetch_budget_seconds
        locks = self.config.store / ".locks"
        locks.mkdir(parents=True, exist_ok=True)
        # Fixed lock stripes bound bookkeeping; equal resources always exclude
        # one another. Locks are never unlinked while a serving process exists.
        with open(locks / resource.key[:2], "a+b") as lock:  # atomic-write: exempt fixed lock inode, contains no published data and is never unlinked
            while True:
                with held_flock(lock, LockMode.EXCLUSIVE, purpose=LockPurpose.VM_CACHE_PROVISION,
                                blocking=False) as acquired:
                    if acquired:
                        yield deadline
                        return
                if self.clock.monotonic() >= deadline:
                    raise StoreError("the Archive entry is still being published")
                self.clock.sleep(min(0.1, deadline - self.clock.monotonic()))

    def get(self, resource: Resource) -> tuple[Path, Path | None]:
        """Publish a verified object and signature together under an entry lock."""
        with self._entry_lock(resource) as deadline:
            return self._get_locked(resource, deadline)

    def seed_database(self, resource: Resource, data: bytes) -> None:
        """Atomically retain a generated unsigned, digest-pinned curated DB under the same entry
        lock as serving; valid existing publications stay untouched (only serving marks access), and
        empty origins mean locally generated metadata.
        """
        if (resource.origins or resource.package is not None or resource.signature_sha256 is not None
                or (digest(data), len(data)) != (resource.sha256, resource.size)):
            raise StoreError("the generated database disagrees with its resource pin")
        parse_database(data)
        with self._entry_lock(resource):
            directory = self.config.store / "objects" / resource.key[:2] / resource.key
            path = directory / "data"
            try:
                if (not directory.is_symlink() and path.is_file() and not path.is_symlink()
                        and file_digest(path, resource.size) == (resource.sha256, resource.size)):
                    return
            except (OSError, StoreError):
                pass
            transport.publish_atomic_entry(directory, data, replace=os.replace)

    def _get_locked(self, resource: Resource, deadline: float) -> tuple[Path, Path | None]:
        directory = self.config.store / "objects" / resource.key[:2] / resource.key
        path, signature_path = directory / "data", directory / "signature"
        needs_signature = resource.package is not None or resource.signature_sha256 is not None
        try:
            if path.is_file() and not path.is_symlink() and file_digest(path, resource.size) == (resource.sha256, resource.size):
                self._verify(resource, path, signature_path if needs_signature else None)
                (directory / transport.USED_MARKER_NAME).touch()
                self.log.record(event="hit", bytes=resource.size)
                return path, signature_path if needs_signature else None
        except (OSError, StoreError):
            pass
        transport.remove_entry(directory)
        partial = self.config.store / ".partial" / resource.key[:2] / resource.key
        partial.mkdir(parents=True, exist_ok=True)
        downloaded, detached = partial / "data", partial / "signature"
        try:
            if needs_signature:
                expected = resource.signature_sha256
                if resource.package is not None and resource.package.signature:
                    expected = digest(base64.b64decode(resource.package.signature))
                self._download(tuple(url + ".sig" for url in resource.origins), detached,
                               expected, None, MAX_SIGNATURE_BYTES, deadline)
            self._download(resource.origins, downloaded, resource.sha256, resource.size, resource.size, deadline)
            self._verify(resource, downloaded, detached if needs_signature else None)
        except (OSError, StoreError) as error:
            self.log.record(event="rejected", attempts=1)
            raise StoreError(f"Archive resource could not be authenticated: {resource.target}: {error}") from error
        atomic_file.write_bytes(partial / transport.USED_MARKER_NAME, b"")
        for file in partial.iterdir():
            os.chmod(file, 0o444)
        directory.parent.mkdir(parents=True, exist_ok=True)
        os.replace(partial, directory)
        self.log.record(event="stored", bytes=resource.size, origin_kind="snapshot")
        return path, signature_path if needs_signature else None

    def _verify(self, resource: Resource, path: Path, signature_path: Path | None) -> None:
        if signature_path is None:
            return
        if signature_path.is_symlink() or not signature_path.is_file():
            raise StoreError("the required detached signature is absent")
        with open(signature_path, "rb") as source:
            signature = source.read(MAX_SIGNATURE_BYTES + 1)
        expected = resource.signature_sha256
        if resource.package is not None and resource.package.signature:
            expected = digest(base64.b64decode(resource.package.signature))
        if expected is not None and digest(signature) != expected:
            raise StoreError("the signature disagrees with the database record")
        self.verify(path, signature)

    def _download(self, origins: tuple[str, ...], path: Path, expected: str | None,
                  size: int | None, limit: int, deadline: float) -> None:
        """Resume an interrupted exact object, bounded by size and elapsed budget."""
        for url in origins:
            for attempt in range(3):
                remaining = deadline - self.clock.monotonic()
                if remaining <= 0:
                    raise StoreError("the Archive transfer exhausted its budget")
                offset = path.stat().st_size if path.exists() else 0
                # Detached signatures are small and have no trusted size.
                # A completed prefix must not request bytes past EOF forever.
                # Reuse a digest-bound signature, otherwise refetch it whole.
                if size is None and offset:
                    if expected is not None and offset <= limit and file_digest(path, limit)[0] == expected:
                        return
                    path.unlink()
                    offset = 0
                if size is not None and offset == size and file_digest(path, limit)[0] == expected:
                    return
                if offset >= limit:
                    path.unlink()
                    offset = 0
                headers = {"Range": f"bytes={offset}-"} if offset else {}
                response = None
                try:
                    response = self.opener(url, min(remaining, self.config.socket_timeout_seconds), headers)
                    status = getattr(response, "status", 200)
                    if status not in (200, 206):
                        raise StoreError("the Archive origin refused the resource")
                    if status == 206:
                        match = re.fullmatch(r"bytes (\d+)-(\d+)/(\d+)", response.headers.get("Content-Range", ""))
                        if (not match or int(match[1]) != offset or int(match[2]) + 1 != int(match[3])
                                or int(match[3]) > limit or (size is not None and int(match[3]) != size)):
                            raise StoreError("the Archive origin returned a wrong byte range")
                    else:
                        offset = 0
                    declared = response.headers.get("Content-Length")
                    if declared is not None and (not declared.isdecimal() or int(declared) + offset > limit):
                        raise StoreError("the Archive origin declared an excessive length")
                    if declared is not None and size is not None and int(declared) + offset != size:
                        raise StoreError("the Archive origin declared the wrong package size")
                    received = 0
                    # This private partial is never delivered, and its entry lock
                    # excludes every writer; retaining a prefix enables resume.
                    with open(path, "ab" if status == 206 else "wb") as destination:  # atomic-write: exempt private resumable prefix under the entry lock, never a published name
                        while True:
                            if self.clock.monotonic() >= deadline:
                                raise StoreError("the Archive transfer exhausted its budget")
                            chunk = response.read(min(transport.CHUNK_BYTES, limit - offset - received + 1))
                            if not chunk:
                                break
                            received += len(chunk)
                            if received + offset > limit:
                                raise StoreError("the Archive origin sent an excessive object")
                            destination.write(chunk)
                    if declared is not None and received != int(declared):
                        raise StoreError("the Archive transfer was truncated")
                    actual, actual_size = file_digest(path, limit)
                    if (size is not None and actual_size != size):
                        raise StoreError("the Archive transfer was truncated")
                    if expected is not None and actual != expected:
                        path.unlink()
                        raise StoreError("the Archive object digest disagrees with its record")
                    if actual_size == 0:
                        raise StoreError("the Archive object is empty")
                    return
                except (OSError, ValueError, urllib.error.URLError, http.client.HTTPException) as error:
                    self.log.record(event="incomplete", attempts=1)
                    if isinstance(error, urllib.error.HTTPError):
                        error.close()
                        if error.code == 404:
                            break
                    if attempt < 2:
                        self.clock.sleep(min(self.config.retry_pause_seconds, max(0, deadline - self.clock.monotonic())))
                finally:
                    if response is not None:
                        response.close()
        raise StoreError("no Archive origin supplied the complete exact object")


class Connection(transport.AuthenticatedConnection):
    """Reuse bounded HTTP framing and range delivery, after full authentication."""

    def answer(self, request: transport.Request, client: transport.Client) -> bool:
        def resolve(req: transport.Request):
            signature = req.target.endswith(".sig")
            target = req.target[:-4] if signature else req.target
            resource = self.store.targets.get(target)
            if resource is None or (signature and resource.package is None and resource.signature_sha256 is None):
                return None
            return resource, lambda: self.store.get(resource)[1 if signature else 0]
        return self._answer_authenticated(request, client, resolve, StoreError)

    def prefetch(self, targets: tuple[str, ...]) -> None:
        """Warm only the frozen signed packages, using Store.get's verifier."""
        if len(targets) > 4096:
            raise ValueError("package prefetch closure exceeds its bound")
        for target in dict.fromkeys(targets):
            resource = self.store.targets.get(target)
            if resource is None or resource.package is None:
                raise ValueError("prefetch accepts only pinned package archives")
            self.store.get(resource)


def prepare_store(config: StoreConfig) -> bool:
    """Bounded cleanup while the builder holds the global provisioning lock."""
    active = {resource.key for resource in config.resources}
    return transport.prepare_bucketed_store(config.store, active, MAX_CLEANUP_ENTRIES)


def serve_command(*, config: StoreConfig, manifest: Path, bootstrap: Path) -> list[str]:
    """Freeze the per-connection config; the recipe passes this to guestfwd_rule."""
    document = {"store": str(config.store), "resources": [asdict(resource) for resource in config.resources],
                "keyring": asdict(config.keyring), "bootstrap": str(bootstrap),
                "log": str(config.log) if config.log else None,
                "fetch_budget_seconds": config.fetch_budget_seconds,
                "socket_timeout_seconds": config.socket_timeout_seconds,
                "retry_pause_seconds": config.retry_pause_seconds,
                "external": config.external, "reference_time": config.reference_time}
    return transport.write_serving_manifest(
        manifest, document, MAX_MANIFEST_BYTES, StoreError,
        "the Archive serving manifest exceeds its bound",
        Path(__file__).resolve().parents[2] / "arch_package_store_server.py",
    )


def read_config(manifest: Path) -> tuple[StoreConfig, Path]:
    encoded = transport.read_serving_manifest(
        manifest, MAX_MANIFEST_BYTES, StoreError, "the Archive serving manifest exceeds its bound",
    )
    try:
        document = json.loads(encoded)
        resources = []
        for raw in document.pop("resources"):
            raw["origins"] = tuple(raw["origins"])
            package = raw.get("package")
            if package is not None:
                for key in ("depends", "provides", "conflicts"):
                    package[key] = tuple(package[key])
                package["metadata"] = tuple((key, tuple(values)) for key, values in package.get("metadata", ()))
                raw["package"] = PackageRecord(**package)
            resources.append(Resource(**raw))
        document["resources"] = tuple(resources)
        document["external"] = tuple(tuple(value) for value in document.get("external", ()))
        document["keyring"] = KeyringPin(**document["keyring"])
        document["store"] = Path(document["store"])
        document["log"] = Path(document["log"]) if document["log"] is not None else None
        bootstrap = Path(document.pop("bootstrap"))
        return StoreConfig(**document), bootstrap
    except (ValueError, KeyError, TypeError, AttributeError) as error:
        raise StoreError("the Archive serving manifest is malformed") from error


def main(argv: list[str]) -> int:
    return transport.run_authenticated_server(
        argv, __doc__.splitlines()[0], read_config,
        lambda parsed, directory: Connection(
            Store(
                parsed[0],
                GpgVerifier(
                    directory / "keyring", parsed[0].keyring,
                    bootstrap_files(parsed[1], parsed[0].keyring), reference_time=parsed[0].reference_time,
                ),
            )
        ),
        verify_prefix="seeddesk-archive-verify-",
    )
