"""An exact-package Fedora store behind the recipe's guest-forward interface.

Every package is authenticated before it is published or served: its RPM
structure, header digest and payload digest, the pin the plan recorded (the
release repository's file digest, the host rpmdb's header digest, or both)
and its header signature, checked by `gpg` in a private keyring holding only
the pinned Fedora key. The curated repository metadata is generated from the
authenticated packages and published as digest-pinned bytes. HTTP framing,
ranges and the event vocabulary are the shared provisioning store's.
"""

from __future__ import annotations

from contextlib import contextmanager
from dataclasses import asdict, dataclass
import http.client
import json
import os
from pathlib import Path, PurePosixPath
import re
import shutil
import tempfile
from typing import Callable
import urllib.error
import urllib.parse
import urllib.request

import atomic_file
from lock_context import LockMode, LockPurpose, held_flock
from release_signatures import PrivateKeyring
from .. import package_store as transport
from . import rpm
from .repodata import curated_repository
from .resolver import KeyPin

COMPONENT = re.compile(r"[A-Za-z0-9._+^~-]{1,255}")
MAX_PACKAGE_BYTES = 4 * 1024 * 1024 * 1024
MAX_METADATA_BYTES = 256 * 1024 * 1024
MAX_KEY_BYTES = 256 * 1024
MAX_RESOURCES = 20_000
MAX_CLEANUP_ENTRIES = 128
MAX_MANIFEST_BYTES = 64 * 1024 * 1024
ATTEMPTS = 3
PREFIX = "/fedora/"


class StoreError(ValueError):
    """Missing or unauthenticated provisioning inputs, never a usable cache hit."""


digest = transport.sha256_bytes
canonical = transport.canonical_json


def check_target(target: str) -> None:
    parts = target.split("/")
    if not target.startswith(PREFIX) or any(COMPONENT.fullmatch(part) is None for part in parts[1:]):
        raise StoreError("invalid exact Fedora request target")


@dataclass(frozen=True)
class Resource:
    target: str
    origins: tuple[str, ...]
    nevra: str
    sha256: str | None = None
    size: int | None = None
    header_sha256: str | None = None

    def __post_init__(self) -> None:
        check_target(self.target)
        if not self.target.endswith(".rpm") or not self.origins:
            raise StoreError("a Fedora package resource needs an rpm name and an exact origin")
        if self.sha256 is None and self.header_sha256 is None:
            raise StoreError("a Fedora package resource needs a pinned digest")
        for value in (self.sha256, self.header_sha256):
            if value is not None:
                rpm.check_sha256(value)
        if (self.sha256 is None) != (self.size is None) or (
                self.size is not None and (type(self.size) is not int or not 0 < self.size <= MAX_PACKAGE_BYTES)):
            raise StoreError("a Fedora package file pin needs its size")
        for url in self.origins:
            parsed = urllib.parse.urlsplit(url)
            if (parsed.scheme != "https" or not parsed.netloc or parsed.username or parsed.password
                    or parsed.query or parsed.fragment or PurePosixPath(parsed.path).name != PurePosixPath(self.target).name):
                raise StoreError("a Fedora origin must be a fixed HTTPS URL of the same package")

    @property
    def key(self) -> str:
        # Equal authenticated packages share one entry across plans.
        return digest(canonical({"nevra": self.nevra, "sha256": self.sha256, "header_sha256": self.header_sha256}))


@dataclass(frozen=True)
class Generated:
    """Repository metadata generated on the host, served only by its digest."""
    target: str
    sha256: str
    size: int

    def __post_init__(self) -> None:
        check_target(self.target)
        rpm.check_sha256(self.sha256)
        if "/repodata/" not in self.target or type(self.size) is not int or not 0 < self.size <= MAX_METADATA_BYTES:
            raise StoreError("generated Fedora metadata must be pinned repository data")

    @property
    def key(self) -> str:
        return digest(canonical({"generated": self.sha256, "size": self.size}))


@dataclass(frozen=True)
class StoreConfig:
    store: Path
    resources: tuple[Resource, ...]
    key: KeyPin
    key_file: Path
    log: Path | None = None
    generated: tuple[Generated, ...] = ()
    fetch_budget_seconds: float = transport.FETCH_BUDGET_SECONDS
    socket_timeout_seconds: float = transport.SOCKET_TIMEOUT_SECONDS
    retry_pause_seconds: float = transport.RETRY_PAUSE_SECONDS
    external: tuple[tuple[str, str], ...] = ()

    def __post_init__(self) -> None:
        targets = [value.target for value in (*self.resources, *self.generated)]
        if len(targets) != len(set(targets)) or len(targets) > MAX_RESOURCES:
            raise StoreError("duplicate or excessive Fedora targets")
        if min(self.fetch_budget_seconds, self.socket_timeout_seconds) <= 0 or self.retry_pause_seconds < 0:
            raise StoreError("invalid Fedora transfer budgets")
        if len(dict(self.external)) != len(self.external):
            raise StoreError("duplicate external resources")
        for sha256, url in self.external:
            rpm.check_sha256(sha256)
            if urllib.parse.urlsplit(url).scheme != "https":
                raise StoreError("invalid pinned external origin")


def read_key(path: Path, pin: KeyPin) -> bytes:
    with open(path, "rb") as source:
        data = source.read(MAX_KEY_BYTES + 1)
    if len(data) > MAX_KEY_BYTES or digest(data) != pin.sha256:
        raise StoreError("the Fedora signing key disagrees with its pin")
    return data


class SignatureVerifier(PrivateKeyring):
    """Verify header signature against only the pinned Fedora key with no account keyring,
    keyserver, options, or auto-retrieval (`scripts/release_signatures.py` owns PrivateKeyring).
    """
    error = StoreError

    def __init__(self, home: Path, pin: KeyPin, key: bytes, *, executable: str = "/usr/bin/gpg",
                 run: Callable | None = None) -> None:
        if digest(key) != pin.sha256:
            raise StoreError("the Fedora signing key disagrees with its pin")
        self.pin = pin
        options = {"executable": executable}
        if run is not None:
            options["run"] = run
        try:
            super().__init__(home, (key,), **options)
        except StoreError as error:
            if isinstance(error.__cause__, FileNotFoundError):
                raise StoreError("Fedora guest package verification needs virtual-machine-package-signatures "
                                 f"({executable}). Install the mapped development packages with "
                                 "sudo make run-fast; "
                                 "on Fedora, install gnupg2 with sudo dnf install gnupg2.") from error
            raise

    def __call__(self, header: bytes, signature: bytes) -> None:
        with tempfile.TemporaryDirectory(dir=self.home, prefix="header-") as directory:
            path = Path(directory) / "header"
            atomic_file.write_bytes(path, header)
            verification = self.verify(path, signature, tolerate_failure=True)
        if verification.refused() or any(signer.primary_key != self.pin.fingerprint
                                         for signer in verification.signers):
            raise StoreError("the package header signature is invalid, expired, revoked or not by the pinned Fedora key")


def authenticate(resource: Resource, path: Path, verify: Callable[[bytes, bytes], None]) -> rpm.PackageFile:
    try:
        package = rpm.read_package(path)
    except (OSError, rpm.PackageError) as error:
        raise StoreError(f"{resource.nevra} is not an intact rpm: {error}") from error
    if resource.sha256 is not None and (package.sha256, package.size) != (resource.sha256, resource.size):
        raise StoreError(f"{resource.nevra} disagrees with its release repository record")
    if resource.header_sha256 is not None and package.header_sha256 != resource.header_sha256:
        raise StoreError(f"{resource.nevra} is not the host's exact installed build")
    if package.metadata.nevra != resource.nevra:
        raise StoreError(f"the package at {resource.target} is not {resource.nevra}")
    verify(package.header_bytes, package.signature)
    return package


def open_url(url: str, timeout: float) -> object:
    request = urllib.request.Request(url, headers={"User-Agent": transport.USER_AGENT})
    return urllib.request.urlopen(request, timeout=timeout)


class Store:
    def __init__(self, config: StoreConfig, verify: Callable[[bytes, bytes], None], *,
                 opener: Callable = open_url, clock: transport.Clock = transport.SYSTEM_CLOCK,
                 log: transport.EventLog | None = None) -> None:
        self.config, self.verify, self.opener, self.clock = config, verify, opener, clock
        self.log = log if log is not None else transport.EventLog(config.log)
        self.targets = {value.target: value for value in (*config.resources, *config.generated)}

    def _directory(self, key: str) -> Path:
        return self.config.store / "objects" / key[:2] / key

    @contextmanager
    def _entry_lock(self, key: str):
        deadline = self.clock.monotonic() + self.config.fetch_budget_seconds
        locks = self.config.store / ".locks"
        locks.mkdir(parents=True, exist_ok=True)
        # Fixed stripes bound bookkeeping; equal resources exclude each other.
        with open(locks / key[:2], "a+b") as lock:  # atomic-write: exempt fixed lock inode, contains no published data and is never unlinked
            while True:
                with held_flock(lock, LockMode.EXCLUSIVE, purpose=LockPurpose.VM_CACHE_PROVISION,
                                blocking=False) as acquired:
                    if acquired:
                        yield deadline
                        return
                if self.clock.monotonic() >= deadline:
                    raise StoreError("the Fedora store entry is still being published")
                self.clock.sleep(min(0.1, deadline - self.clock.monotonic()))

    def package(self, resource: Resource) -> tuple[Path, rpm.PackageFile]:
        with self._entry_lock(resource.key) as deadline:
            directory = self._directory(resource.key)
            path = directory / "data"
            try:
                if not directory.is_symlink() and path.is_file() and not path.is_symlink():
                    package = authenticate(resource, path, self.verify)
                    (directory / transport.USED_MARKER_NAME).touch()
                    self.log.record(event="hit", bytes=package.size)
                    return path, package
            except (OSError, StoreError):
                pass
            transport.remove_entry(directory)
            partial = self.config.store / ".partial" / resource.key[:2] / resource.key
            if partial.exists():
                shutil.rmtree(partial)
            partial.mkdir(parents=True)
            try:
                origin, package = self._download(resource, partial / "data", deadline)
            except (OSError, StoreError) as error:
                self.log.record(event="rejected", attempts=1)
                raise StoreError(f"Fedora package {resource.nevra} could not be authenticated from "
                                 + ", ".join(resource.origins) + f": {error}") from error
            atomic_file.write_bytes(partial / transport.USED_MARKER_NAME, b"")
            os.chmod(partial / "data", 0o444)
            directory.parent.mkdir(parents=True, exist_ok=True)
            os.replace(partial, directory)
            self.log.record(event="stored", bytes=package.size, origin_kind="snapshot" if origin == 0 else "fallback")
            return path, package

    def generated(self, resource: Generated) -> Path:
        directory = self._directory(resource.key)
        path = directory / "data"
        with self._entry_lock(resource.key):
            try:
                if not directory.is_symlink() and path.is_file() and not path.is_symlink() and \
                        digest(path.read_bytes()) == resource.sha256:
                    (directory / transport.USED_MARKER_NAME).touch()
                    return path
            except OSError:
                pass
        raise StoreError(f"generated Fedora metadata {resource.target} is absent; prepare the store again")

    def seed(self, resource: Generated, data: bytes) -> None:
        if (digest(data), len(data)) != (resource.sha256, resource.size):
            raise StoreError("the generated metadata disagrees with its pin")
        directory = self._directory(resource.key)
        with self._entry_lock(resource.key):
            path = directory / "data"
            try:
                if not directory.is_symlink() and path.is_file() and digest(path.read_bytes()) == resource.sha256:
                    return
            except OSError:
                pass
            transport.publish_atomic_entry(directory, data, replace=os.replace)

    def _download(self, resource: Resource, path: Path, deadline: float) -> tuple[int, rpm.PackageFile]:
        """Fetch from the first origin supplying an authenticated package; transfer failures retry,
        but bytes failing authentication never retry from the same origin.
        """
        limit = resource.size if resource.size is not None else MAX_PACKAGE_BYTES
        failures = []
        for index, url in enumerate(resource.origins):
            for attempt in range(ATTEMPTS):
                remaining = deadline - self.clock.monotonic()
                if remaining <= 0:
                    raise StoreError("the Fedora transfer exhausted its budget")
                response = None
                try:
                    response = self.opener(url, min(remaining, self.config.socket_timeout_seconds))
                    status = getattr(response, "status", 200)
                    if status != 200:
                        raise StoreError(f"the origin answered {status}")
                    declared = response.headers.get("Content-Length")
                    if declared is not None and (not declared.isdecimal() or int(declared) > limit
                                                 or (resource.size is not None and int(declared) != resource.size)):
                        raise StoreError("the origin declared the wrong package size")
                    received = 0
                    with open(path, "wb") as destination:  # atomic-write: exempt private partial under the entry lock, published by directory rename
                        while chunk := response.read(min(transport.CHUNK_BYTES, limit - received + 1)):
                            received += len(chunk)
                            if received > limit or self.clock.monotonic() >= deadline:
                                raise StoreError("the origin sent an excessive or overdue package")
                            destination.write(chunk)
                    if declared is not None and received != int(declared):
                        raise StoreError("the package transfer was truncated")
                except (OSError, ValueError, urllib.error.URLError, http.client.HTTPException) as error:
                    self.log.record(event="incomplete", attempts=1)
                    path.unlink(missing_ok=True)
                    if isinstance(error, urllib.error.HTTPError):
                        error.close()
                        if error.code == 404:
                            failures.append(f"{url}: absent")
                            break
                    if attempt == ATTEMPTS - 1:
                        failures.append(f"{url}: {error}")
                    else:
                        self.clock.sleep(min(self.config.retry_pause_seconds, max(0, deadline - self.clock.monotonic())))
                    continue
                finally:
                    if response is not None:
                        response.close()
                try:
                    return index, authenticate(resource, path, self.verify)
                except StoreError as error:
                    path.unlink(missing_ok=True)
                    failures.append(f"{url}: {error}")
                    break
        raise StoreError(f"no Fedora origin still serves exact package {resource.nevra}: " + "; ".join(failures))

    def prepare_repository(self, prefix: str, packages: list[tuple[Resource, rpm.PackageFile]]) -> tuple[Generated, ...]:
        files = curated_repository([(package, "Packages/" + PurePosixPath(resource.target).name)
                                    for resource, package in packages])
        generated = []
        for name, data in sorted(files.items()):
            resource = Generated(f"{prefix}/{name}", digest(data), len(data))
            self.seed(resource, data)
            generated.append(resource)
        return tuple(generated)


class Connection(transport.AuthenticatedConnection):
    """Reuse bounded HTTP framing and range delivery, after full authentication."""

    def answer(self, request: transport.Request, client: transport.Client) -> bool:
        def resolve(req: transport.Request):
            # dnf percent-encodes a location's `^`, as in a snapshot version's
            # aribb24-1.0.3^20160216git5e9be27; the store names it plainly.
            resource = self.store.targets.get(urllib.parse.unquote(req.target))
            if resource is None:
                return None
            return resource, (
                (lambda: self.store.generated(resource))
                if isinstance(resource, Generated)
                else (lambda: self.store.package(resource)[0])
            )
        return self._answer_authenticated(request, client, resolve, StoreError)

    def prefetch(self, targets: tuple[str, ...]) -> None:
        """Warm only frozen packages, through Store.package's authentication."""
        if len(targets) > MAX_RESOURCES:
            raise ValueError("package prefetch closure exceeds its bound")
        for target in dict.fromkeys(targets):
            resource = self.store.targets.get(target)
            if not isinstance(resource, Resource):
                raise ValueError("prefetch accepts only pinned packages")
            self.store.package(resource)


def prepare_store(config: StoreConfig) -> bool:
    """Bounded cleanup while the builder holds the global provisioning lock."""
    active = {value.key for value in (*config.resources, *config.generated)}
    return transport.prepare_bucketed_store(config.store, active, MAX_CLEANUP_ENTRIES)


def serve_command(*, config: StoreConfig, manifest: Path) -> list[str]:
    """Freeze the per-connection config; the recipe passes this to guestfwd_rule."""
    document = {"store": str(config.store), "resources": [asdict(value) for value in config.resources],
                "generated": [asdict(value) for value in config.generated],
                "key": asdict(config.key), "key_file": str(config.key_file),
                "log": str(config.log) if config.log else None,
                "fetch_budget_seconds": config.fetch_budget_seconds,
                "socket_timeout_seconds": config.socket_timeout_seconds,
                "retry_pause_seconds": config.retry_pause_seconds, "external": config.external}
    return transport.write_serving_manifest(
        manifest, document, MAX_MANIFEST_BYTES, StoreError,
        "the Fedora serving manifest exceeds its bound",
        Path(__file__).resolve().parents[2] / "fedora_package_store_server.py",
    )


def read_config(manifest: Path) -> StoreConfig:
    encoded = transport.read_serving_manifest(
        manifest, MAX_MANIFEST_BYTES, StoreError, "the Fedora serving manifest exceeds its bound",
    )
    try:
        document = json.loads(encoded)
        document["resources"] = tuple(Resource(**{**value, "origins": tuple(value["origins"])})
                                      for value in document["resources"])
        document["generated"] = tuple(Generated(**value) for value in document["generated"])
        document["external"] = tuple(tuple(value) for value in document.get("external", ()))
        document["key"] = KeyPin(**document["key"])
        document["key_file"] = Path(document["key_file"])
        document["store"] = Path(document["store"])
        document["log"] = Path(document["log"]) if document["log"] is not None else None
        return StoreConfig(**document)
    except (ValueError, KeyError, TypeError, AttributeError) as error:
        raise StoreError("the Fedora serving manifest is malformed") from error


def main(argv: list[str]) -> int:
    return transport.run_authenticated_server(
        argv, __doc__.splitlines()[0], read_config,
        lambda config, directory: Connection(
            Store(config, SignatureVerifier(directory / "keyring", config.key, read_key(config.key_file, config.key)))
        ),
        verify_prefix="seeddesk-fedora-verify-",
    )
