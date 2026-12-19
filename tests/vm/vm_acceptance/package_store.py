"""Host-side store the provisioning guest downloads through.

Guest provisioning installs a few hundred packages from Ubuntu's pinned
snapshot server, which answers slowly and refuses requests in bursts, and it
used to fetch every archive again for every new guest identity. This module
keeps an immutable content store beside the provisioned images. QEMU's
user-mode network forwards each guest connection to one fixed address to a
fresh ``serve`` process, which answers from the store and fetches what is
missing from the pinned snapshot -- or, for package archives, from the
ordinary Ubuntu mirrors that serve the same immutable files -- while writing
the bytes into the store for the next builder. A new guest identity therefore
downloads only what no earlier builder fetched, an upstream outage only
affects files nobody has fetched yet, and a failed attempt keeps its downloads.

Trust does not move. APT still verifies the InRelease signature, every index
against the hashes authenticated by InRelease, and every archive against that
index, so a wrong file from any origin fails loudly in the guest. The store
additionally seals only what it can verify itself: a by-hash index by its name,
an archive by the SHA256 the snapshot's own index declares, and an external
download by its pinned digest.
Ordinary non-pool indexes and InRelease files may also be retained when their
exact declared length proves transfer completeness; that is not authenticity,
and APT still checks the InRelease signature and index hashes in the guest.
Without a digest or declared length an object is answered but not sealed. An
archive without its index SHA256 is never sealed, even when its length is
declared.
"""

from __future__ import annotations

import argparse
import bz2
import ctypes
import email.utils
import gzip
import hashlib
import io
import json
import lzma
import os
import re
import shlex
import shutil
import signal
import socket
import stat
import sys
import tempfile
import time
import urllib.error
import urllib.parse
import urllib.request
import uuid
from collections.abc import Callable
from dataclasses import dataclass, field
from pathlib import Path, PurePosixPath
from typing import BinaryIO

import atomic_file

STORE_DIRECTORY_NAME = "provisioning-store"
# Fixed guest APT address inside QEMU user-mode net but outside DHCP range; answered only via
# `guestfwd` so sealed sources omit host ports and cache identity stays slot-independent.
GUEST_ADDRESS = "10.0.2.100"
GUEST_PORT = 80
SNAPSHOT_ORIGIN = "https://snapshot.ubuntu.com/ubuntu"
# Archives are immutable by path/name (so mirrors and Launchpad's librarian serve identical bytes),
# whereas timestamp-specific indexes come only from snapshot.
POOL_FALLBACK_ORIGINS = (
    # rolling by design: a later attempt behind the snapshot; the mirror drops superseded versions.
    "https://archive.ubuntu.com/ubuntu/{path}",
    # rolling by design: a later attempt behind the snapshot; the mirror drops superseded versions.
    "https://security.ubuntu.com/ubuntu/{path}",
    "https://launchpad.net/ubuntu/+archive/primary/+files/{name}",
)
# Indexes have no fallback (retry 3x); archives have 3 equivalent origins so snapshot refusals move
# on immediately (1 try), while the last fallback retries 3x for old versions only kept there.
INDEX_ATTEMPTS = 3
POOL_ATTEMPTS = 1
LAST_POOL_ORIGIN_ATTEMPTS = 3
EXTERNAL_ATTEMPTS = 3
RETRY_PAUSE_SECONDS = 3.0
# Consecutive refusals after which an origin is skipped for a while within one
# connection, so a snapshot outage costs one refused request rather than one
# per archive.
ORIGIN_SKIP_AFTER_FAILURES = 3
ORIGIN_SKIP_SECONDS = 60.0
SOCKET_TIMEOUT_SECONDS = 30.0
# The guest's APT waits GUEST_REQUEST_TIMEOUT_SECONDS for the first byte of
# each answer; every origin attempt for one request must fit inside that.
FETCH_BUDGET_SECONDS = 150.0
GUEST_REQUEST_TIMEOUT_SECONDS = 180
CHUNK_BYTES = 256 * 1024
MAX_REQUEST_LINE_BYTES = 8192
MAX_HEADER_COUNT = 64
MAX_PATH_COMPONENTS = 24
MAX_INDEX_BYTES = 512 * 1024 * 1024
PARTIAL_DIRECTORY_NAME = ".partial"
USED_MARKER_NAME = ".used"
# Snapshot and external entries an earlier revision still names are kept this
# long after their last build, so two revisions alternating in one cache do not
# throw each other's downloads away.
STALE_ENTRY_SECONDS = 14 * 24 * 3600
USER_AGENT = "SeedDesk-provisioning-store/1"
SERVER_NAME = "seeddesk-provisioning-store"
COMPONENT = re.compile(r"[A-Za-z0-9][A-Za-z0-9._+~-]{0,254}")
SHA256_HEX = re.compile(r"[0-9a-f]{64}")
SERVER_SCRIPT = Path(__file__).resolve().parents[1] / "package_store_server.py"


@dataclass(frozen=True)
class StoreConfig:

    store: Path
    snapshot: str
    snapshot_origin: str = SNAPSHOT_ORIGIN
    pool_fallback_origins: tuple[str, ...] = POOL_FALLBACK_ORIGINS
    external: dict[str, str] = field(default_factory=dict)
    log: Path | None = None
    fetch_budget_seconds: float = FETCH_BUDGET_SECONDS
    socket_timeout_seconds: float = SOCKET_TIMEOUT_SECONDS
    retry_pause_seconds: float = RETRY_PAUSE_SECONDS


@dataclass(frozen=True)
class Clock:
    monotonic: Callable[[], float]
    sleep: Callable[[float], None]


SYSTEM_CLOCK = Clock(time.monotonic, time.sleep)


def external_name(url: str) -> str:

    return PurePosixPath(urllib.parse.urlparse(url).path).name


@dataclass(frozen=True)
class Resource:

    kind: str
    relative: PurePosixPath
    origins: tuple[tuple[str, int], ...]
    expected_sha256: str | None

    @property
    def pool_path(self) -> str:
        return "/".join(self.relative.parts[2:])


def resolve_target(target: str, config: StoreConfig) -> Resource | None:

    if not target.startswith("/") or any(mark in target for mark in "?#\\"):
        return None
    parts = urllib.parse.unquote(target).split("/")[1:]
    if not parts or len(parts) > MAX_PATH_COMPONENTS:
        return None
    if any(COMPONENT.fullmatch(part) is None for part in parts):
        return None
    if parts[0] == "ubuntu" and len(parts) >= 4 and parts[1] == config.snapshot:
        rest = "/".join(parts[2:])
        snapshot_url = f"{config.snapshot_origin}/{config.snapshot}/{rest}"
        if parts[2] == "dists" and len(parts) >= 5:
            expected = None
            if (
                len(parts) >= 7
                and parts[-3] == "by-hash"
                and parts[-2] == "SHA256"
                and SHA256_HEX.fullmatch(parts[-1]) is not None
            ):
                expected = parts[-1]
            return Resource(
                "index",
                PurePosixPath(*parts),
                ((snapshot_url, INDEX_ATTEMPTS),),
                expected,
            )
        if parts[2] == "pool":
            origins = [(snapshot_url, POOL_ATTEMPTS)]
            origins.extend(
                (template.format(path=rest, name=parts[-1]),
                 LAST_POOL_ORIGIN_ATTEMPTS if index == len(config.pool_fallback_origins) - 1 else POOL_ATTEMPTS)
                for index, template in enumerate(config.pool_fallback_origins)
            )
            return Resource("pool", PurePosixPath(*parts), tuple(origins), None)
        return None
    if parts[0] == "external" and len(parts) == 3:
        url = config.external.get(parts[1])
        if url is not None and external_name(url) == parts[2]:
            return Resource(
                "external",
                PurePosixPath(*parts),
                ((url, EXTERNAL_ATTEMPTS),),
                parts[1],
            )
    return None


class IndexMap:

    def __init__(self, store: Path, snapshot: str) -> None:
        self._root = store / "ubuntu" / snapshot / "dists"
        self._digests: dict[str, str] | None = None

    def sha256_for(self, pool_path: str) -> str | None:
        if self._digests is None:
            self._digests = self._load()
        return self._digests.get(pool_path)

    def _load(self) -> dict[str, str]:
        digests: dict[str, str] = {}
        if not self._root.is_dir():
            return digests
        for path in sorted(self._root.rglob("*")):
            if "binary-amd64" not in path.parts:
                continue
            try:
                metadata = path.lstat()
            except OSError:
                continue
            if not stat.S_ISREG(metadata.st_mode) or metadata.st_size > MAX_INDEX_BYTES:
                continue
            try:
                text = decompress(path.read_bytes()).decode("utf-8", "replace")
            except (OSError, ValueError, EOFError, lzma.LZMAError):
                continue
            digests.update(parse_packages(text))
        return digests


def decompress(data: bytes) -> bytes:
    if data.startswith(b"\xfd7zXZ\x00"):
        return lzma.decompress(data)
    if data.startswith(b"\x1f\x8b"):
        return gzip.decompress(data)
    if data.startswith(b"BZh"):
        return bz2.decompress(data)
    return data


def parse_packages(text: str) -> dict[str, str]:

    digests: dict[str, str] = {}
    filename: str | None = None
    digest: str | None = None
    for line in text.splitlines():
        if not line:
            if filename is not None and digest is not None:
                digests[filename] = digest
            filename = digest = None
        elif line.startswith("Filename: "):
            filename = line[len("Filename: "):].strip()
        elif line.startswith("SHA256: "):
            digest = line[len("SHA256: "):].strip().lower()
    if filename is not None and digest is not None:
        digests[filename] = digest
    return digests


class EventLog:

    def __init__(self, path: Path | None) -> None:
        self._descriptor: int | None = None
        if path is not None:
            self._descriptor = os.open(
                path, os.O_WRONLY | os.O_APPEND | os.O_CREAT, 0o644
            )

    def record(self, **fields: object) -> None:
        if self._descriptor is None:
            return
        line = json.dumps(
            {"at": round(time.time(), 3), "pid": os.getpid(), **fields},
            sort_keys=True,
        )
        os.write(self._descriptor, (line + "\n").encode())

    def close(self) -> None:
        if self._descriptor is not None:
            os.close(self._descriptor)
            self._descriptor = None


class MalformedRequest(Exception):
    pass


@dataclass(frozen=True)
class Request:
    method: str
    target: str
    headers: dict[str, str]
    keep_alive: bool


def read_request(reader: BinaryIO) -> Request | None:

    while True:
        line = reader.readline(MAX_REQUEST_LINE_BYTES + 1)
        if not line:
            return None
        if len(line) > MAX_REQUEST_LINE_BYTES:
            raise MalformedRequest("request line too long")
        if line.strip():
            break
    words = line.decode("ascii", "replace").strip().split(" ")
    if len(words) != 3 or not words[2].startswith("HTTP/1."):
        raise MalformedRequest("unrecognized request line")
    method, target, version = words
    headers: dict[str, str] = {}
    while True:
        line = reader.readline(MAX_REQUEST_LINE_BYTES + 1)
        if not line or len(line) > MAX_REQUEST_LINE_BYTES:
            raise MalformedRequest("unterminated headers")
        if line in (b"\r\n", b"\n"):
            break
        name, separator, value = line.decode("latin-1").partition(":")
        if not separator or len(headers) >= MAX_HEADER_COUNT:
            raise MalformedRequest("unrecognized header")
        headers[name.strip().lower()] = value.strip()
    connection = headers.get("connection", "").lower()
    if version == "HTTP/1.0":
        keep_alive = connection == "keep-alive"
    else:
        keep_alive = connection != "close"
    return Request(method, target, headers, keep_alive)


class Client:

    def __init__(self, write: Callable[[bytes], None]) -> None:
        self._write = write
        self.alive = True

    def send(self, data: bytes) -> None:
        if not self.alive or not data:
            return
        try:
            self._write(data)
        except OSError:
            self.alive = False


REASONS = {
    200: "OK",
    206: "Partial Content",
    304: "Not Modified",
    400: "Bad Request",
    404: "Not Found",
    405: "Method Not Allowed",
    416: "Range Not Satisfiable",
    502: "Bad Gateway",
}


def response_head(
    status: int, headers: list[tuple[str, str]], *, keep_alive: bool
) -> bytes:
    lines = [f"HTTP/1.1 {status} {REASONS[status]}", f"Server: {SERVER_NAME}"]
    lines.extend(f"{name}: {value}" for name, value in headers)
    lines.append("Connection: keep-alive" if keep_alive else "Connection: close")
    return ("\r\n".join(lines) + "\r\n\r\n").encode("latin-1")


def http_date(timestamp: int) -> str:
    return email.utils.formatdate(timestamp, usegmt=True)


def parse_http_date(value: str | None) -> int | None:
    if value is None:
        return None
    try:
        parsed = email.utils.parsedate_to_datetime(value)
    except (TypeError, ValueError, IndexError):
        return None
    if parsed is None:
        return None
    return int(parsed.timestamp())


def parse_range(value: str, size: int) -> tuple[int, int] | None | str:

    match = re.fullmatch(r"\s*bytes=(\d*)-(\d*)\s*", value)
    if match is None or (not match.group(1) and not match.group(2)):
        return None
    if not match.group(1):
        suffix = int(match.group(2))
        if suffix == 0:
            return "unsatisfiable"
        return (max(size - suffix, 0), size - 1) if size else "unsatisfiable"
    first = int(match.group(1))
    last = int(match.group(2)) if match.group(2) else size - 1
    if first >= size or first > last:
        return "unsatisfiable"
    return first, min(last, size - 1)


def requested_span(
    request: Request, size: int, last_modified: str
) -> tuple[int, int] | None | str:
    header = request.headers.get("range")
    if header is None:
        return None
    if_range = request.headers.get("if-range")
    if if_range is not None:
        stamp = parse_http_date(if_range)
        if stamp is None or stamp != parse_http_date(last_modified):
            return None
    return parse_range(header, size)


class UpstreamHealth:

    def __init__(self, clock: Clock) -> None:
        self._clock = clock
        self._failures: dict[str, int] = {}
        self._skip_until: dict[str, float] = {}

    def origin(self, url: str) -> str:
        return urllib.parse.urlsplit(url).netloc

    def skipped(self, url: str) -> bool:
        return self._clock.monotonic() < self._skip_until.get(self.origin(url), 0.0)

    def succeeded(self, url: str) -> None:
        self._failures.pop(self.origin(url), None)
        self._skip_until.pop(self.origin(url), None)

    def failed(self, url: str) -> None:
        origin = self.origin(url)
        self._failures[origin] = self._failures.get(origin, 0) + 1
        if self._failures[origin] >= ORIGIN_SKIP_AFTER_FAILURES:
            self._skip_until[origin] = self._clock.monotonic() + ORIGIN_SKIP_SECONDS


@dataclass
class Upstream:
    response: object
    url: str
    origin_index: int
    length: int | None
    attempts: list[dict[str, object]]


@dataclass(frozen=True)
class UpstreamFailure:
    status: int
    attempts: list[dict[str, object]]


def open_url(url: str, timeout: float) -> object:
    request = urllib.request.Request(url, headers={"User-Agent": USER_AGENT})
    return urllib.request.urlopen(request, timeout=timeout)


def open_upstream(
    resource: Resource,
    config: StoreConfig,
    opener: Callable[[str, float], object],
    clock: Clock,
    health: UpstreamHealth,
) -> Upstream | UpstreamFailure:

    deadline = clock.monotonic() + config.fetch_budget_seconds
    attempts: list[dict[str, object]] = []
    only_missing = True
    # Indexes have a single origin, so the health memory must not silence it.
    alternatives = len(resource.origins) > 1
    for origin_index, (url, tries) in enumerate(resource.origins):
        if alternatives and health.skipped(url):
            attempts.append({"url": url, "outcome": "skipped"})
            only_missing = False
            continue
        for attempt in range(tries):
            if attempts and clock.monotonic() >= deadline:
                attempts.append({"url": url, "outcome": "budget"})
                return UpstreamFailure(502, attempts)
            try:
                response = opener(url, min(config.socket_timeout_seconds, max(0, deadline - clock.monotonic())))
            except urllib.error.HTTPError as error:
                attempts.append({"url": url, "outcome": error.code})
                error.close()
                if error.code == 404:
                    break
                only_missing = False
                health.failed(url)
            except (urllib.error.URLError, OSError, socket.timeout) as error:
                attempts.append({"url": url, "outcome": str(error)[:120]})
                only_missing = False
                health.failed(url)
            else:
                status = getattr(response, "status", 200)
                if status == 200:
                    health.succeeded(url)
                    header = response.headers.get("Content-Length")
                    try:
                        length = int(header) if header is not None else None
                    except ValueError:
                        length = None
                    if length is not None and length < 0:
                        length = None
                    return Upstream(response, url, origin_index, length, attempts)
                attempts.append({"url": url, "outcome": status})
                response.close()
                only_missing = False
                health.failed(url)
            if attempt + 1 < tries:
                clock.sleep(min(config.retry_pause_seconds, max(0, deadline - clock.monotonic())))
    return UpstreamFailure(404 if only_missing else 502, attempts)


class PartialFile:

    def __init__(self, store: Path) -> None:
        directory = store / PARTIAL_DIRECTORY_NAME
        directory.mkdir(parents=True, exist_ok=True)
        self.path = directory / uuid.uuid4().hex
        self._file = open(self.path, "xb")

    def write(self, chunk: bytes) -> None:
        self._file.write(chunk)

    def publish(self, target: Path) -> None:
        self._file.close()
        target.parent.mkdir(parents=True, exist_ok=True)
        os.chmod(self.path, 0o444)
        os.replace(self.path, target)

    def discard(self) -> None:
        self._file.close()
        try:
            self.path.unlink()
        except OSError:
            pass


class Connection:

    def __init__(
        self,
        config: StoreConfig,
        *,
        opener: Callable[[str, float], object] = open_url,
        clock: Clock = SYSTEM_CLOCK,
        log: EventLog | None = None,
    ) -> None:
        self.config = config
        self.opener = opener
        self.clock = clock
        self.log = log if log is not None else EventLog(config.log)
        self.health = UpstreamHealth(clock)
        self.index_map = IndexMap(config.store, config.snapshot)

    def serve(self, reader: BinaryIO, write: Callable[[bytes], None]) -> None:
        client = Client(write)
        while client.alive:
            try:
                request = read_request(reader)
            except MalformedRequest as error:
                self._answer_text(client, 400, str(error), keep_alive=False)
                self.log.record(event="invalid", detail=str(error))
                return
            if request is None:
                return
            if not self.answer(request, client):
                return

    def prefetch(self, targets: tuple[str, ...]) -> None:
        """Warm an APT-resolved closure using exact URIs resolved from the guest's signed indexes;
        accepts only archives named in stored indexes (no alternate repo format or dependency
        resolver).
        """
        if len(targets) > 4096:
            raise ValueError("package prefetch closure exceeds its bound")
        for target in dict.fromkeys(targets):
            resource = resolve_target(target, self.config)
            if resource is None or resource.kind != "pool":
                raise ValueError("prefetch accepts only pinned package archives")
            digest = self.index_map.sha256_for(resource.pool_path)
            if digest is None:
                raise ValueError("prefetch archive has no stored index digest")
            self.answer(Request("GET", target, {}, False), Client(lambda _: None))
            path = self.config.store / resource.relative
            try:
                with path.open("rb") as sealed:
                    actual = hashlib.file_digest(sealed, "sha256").hexdigest()
            except OSError as error:
                raise OSError("the package store could not seal prefetch archive " + resource.pool_path) from error
            if actual != digest:
                raise OSError("the package store could not seal prefetch archive " + resource.pool_path)

    def answer(self, request: Request, client: Client) -> bool:

        if request.method not in ("GET", "HEAD"):
            self._answer_text(client, 405, "only GET and HEAD are served", keep_alive=False)
            self.log.record(event="invalid", method=request.method, target=request.target)
            return False
        resource = resolve_target(request.target, self.config)
        if resource is None:
            self._answer_text(client, 404, "not a provisioning resource", keep_alive=request.keep_alive)
            self.log.record(event="invalid", target=request.target)
            return request.keep_alive and client.alive
        path = self.config.store / resource.relative
        try:
            metadata = path.lstat()
        except OSError:
            metadata = None
        if metadata is not None and stat.S_ISREG(metadata.st_mode):
            return self._answer_stored(request, resource, path, metadata, client)
        return self._answer_fetched(request, resource, path, client)

    def _answer_text(
        self, client: Client, status: int, text: str, *, keep_alive: bool
    ) -> None:
        body = (text + "\n").encode()
        client.send(
            response_head(
                status,
                [("Content-Type", "text/plain"), ("Content-Length", str(len(body)))],
                keep_alive=keep_alive,
            )
        )
        client.send(body)

    def _answer_stored(
        self,
        request: Request,
        resource: Resource,
        path: Path,
        metadata: os.stat_result,
        client: Client,
    ) -> bool:
        size = metadata.st_size
        modified = int(metadata.st_mtime)
        last_modified = http_date(modified)
        since = parse_http_date(request.headers.get("if-modified-since"))
        if since is not None and modified <= since:
            client.send(
                response_head(
                    304, [("Last-Modified", last_modified)], keep_alive=request.keep_alive
                )
            )
            self.log.record(event="hit", path=str(resource.relative), status=304)
            return request.keep_alive and client.alive
        span = requested_span(request, size, last_modified)
        if span == "unsatisfiable":
            client.send(
                response_head(
                    416,
                    [("Content-Range", f"bytes */{size}"), ("Content-Length", "0")],
                    keep_alive=request.keep_alive,
                )
            )
            self.log.record(event="hit", path=str(resource.relative), status=416)
            return request.keep_alive and client.alive
        first, last = span if span is not None else (0, size - 1)
        headers = [
            ("Content-Type", "application/octet-stream"),
            ("Last-Modified", last_modified),
            ("Accept-Ranges", "bytes"),
        ]
        if span is not None:
            headers.append(("Content-Range", f"bytes {first}-{last}/{size}"))
        headers.append(("Content-Length", str(max(last - first + 1, 0))))
        client.send(
            response_head(206 if span is not None else 200, headers, keep_alive=request.keep_alive)
        )
        if request.method == "GET" and size:
            with open(path, "rb") as source:
                source.seek(first)
                remaining = last - first + 1
                while remaining > 0 and client.alive:
                    chunk = source.read(min(CHUNK_BYTES, remaining))
                    if not chunk:
                        break
                    client.send(chunk)
                    remaining -= len(chunk)
        self.log.record(
            event="hit",
            path=str(resource.relative),
            status=206 if span is not None else 200,
            bytes=max(last - first + 1, 0),
        )
        return request.keep_alive and client.alive

    def _answer_fetched(
        self, request: Request, resource: Resource, path: Path, client: Client
    ) -> bool:
        upstream = open_upstream(resource, self.config, self.opener, self.clock, self.health)
        if isinstance(upstream, UpstreamFailure):
            self._answer_text(
                client,
                upstream.status,
                "no origin could answer for this resource",
                keep_alive=request.keep_alive,
            )
            self.log.record(
                event="missing" if upstream.status == 404 else "failed",
                path=str(resource.relative),
                attempts=upstream.attempts,
            )
            return request.keep_alive and client.alive
        origin_kind = origin_kind_for(resource, upstream.origin_index)
        try:
            partial: PartialFile | None = PartialFile(self.config.store)
        except OSError as error:
            partial = None
            self.log.record(
                event="unwritable", path=str(resource.relative), detail=str(error)[:120]
            )
        length = upstream.length
        keep_alive = request.keep_alive and length is not None
        span: tuple[int, int] | None = None
        if length is not None:
            candidate = requested_span(request, length, http_date(int(time.time())))
            span = candidate if isinstance(candidate, tuple) else None
        headers = [("Content-Type", "application/octet-stream"), ("Accept-Ranges", "bytes")]
        if length is not None:
            first, last = span if span is not None else (0, length - 1)
            if span is not None:
                headers.append(("Content-Range", f"bytes {first}-{last}/{length}"))
            headers.append(("Content-Length", str(max(last - first + 1, 0))))
        else:
            first, last = 0, -1
        client.send(
            response_head(206 if span is not None else 200, headers, keep_alive=keep_alive)
        )
        send_body = request.method == "GET"
        hasher = hashlib.sha256()
        received = 0
        error_detail: str | None = None
        try:
            while True:
                chunk = upstream.response.read(CHUNK_BYTES)
                if not chunk:
                    break
                if partial is not None:
                    partial.write(chunk)
                hasher.update(chunk)
                if send_body and client.alive:
                    if length is None:
                        client.send(chunk)
                    else:
                        start = max(first - received, 0)
                        stop = min(last + 1 - received, len(chunk))
                        if stop > start:
                            client.send(chunk[start:stop])
                received += len(chunk)
                if length is not None and received > length:
                    error_detail = "origin sent more than its declared length"
                    break
                if not client.alive and partial is None:
                    error_detail = "client left and the store is not writable"
                    break
        except (OSError, urllib.error.URLError, socket.timeout, ValueError) as error:
            error_detail = str(error)[:120]
        finally:
            upstream.response.close()
        complete = error_detail is None and (length is None or received == length)
        if not complete:
            if partial is not None:
                partial.discard()
            self.log.record(
                event="incomplete",
                path=str(resource.relative),
                origin=upstream.url,
                origin_kind=origin_kind,
                bytes=received,
                detail=error_detail or f"received {received} of {length}",
            )
            return False
        digest = hasher.hexdigest()
        verdict, expected = self._verify(resource, digest, length_declared=length is not None)
        event = verdict
        if verdict == "verified" and partial is not None:
            partial.publish(path)
            event = "stored"
        elif partial is not None:
            partial.discard()
        self.log.record(
            event=event,
            path=str(resource.relative),
            origin=upstream.url,
            origin_kind=origin_kind,
            bytes=received,
            sha256=digest,
            expected=expected,
            attempts=upstream.attempts,
        )
        return keep_alive and client.alive

    def _verify(
        self, resource: Resource, digest: str, *, length_declared: bool
    ) -> tuple[str, str | None]:
        """Return verified/unverified/rejected for sealing. Files without a declared digest are
        sealed only if the origin declared Content-Length and all bytes arrived; an unbounded stream
        could be a truncated index breaking later builds' signature checks.
        """

        if resource.expected_sha256 is not None:
            expected = resource.expected_sha256
        elif resource.kind == "pool":
            expected = self.index_map.sha256_for(resource.pool_path)
            if expected is None:
                return "unverified", None
        else:
            return ("verified" if length_declared else "unverified"), None
        return ("verified" if digest == expected else "rejected"), expected


def origin_kind_for(resource: Resource, origin_index: int) -> str:
    if resource.kind == "external":
        return "external"
    return "snapshot" if origin_index == 0 else "fallback"


def summarize_log(path: Path) -> str | None:

    counts: dict[str, int] = {}
    try:
        with open(path, encoding="utf-8") as source:
            for line in source:
                try:
                    record = json.loads(line)
                except ValueError:
                    continue
                event = record.get("event")
                if event == "hit":
                    key = "hit"
                elif event == "stored":
                    key = f"stored-{record.get('origin_kind')}"
                elif event in ("unverified", "rejected", "incomplete", "failed", "missing"):
                    key = str(event)
                else:
                    continue
                counts[key] = counts.get(key, 0) + 1
    except OSError:
        return None
    if not counts:
        return None
    parts = [
        f"{counts.get('hit', 0)} answered from the store",
        f"{counts.get('stored-snapshot', 0)} fetched from the pinned snapshot",
        f"{counts.get('stored-fallback', 0)} from fallback mirrors",
        f"{counts.get('stored-external', 0)} external downloads",
    ]
    problems = [
        f"{counts[key]} {label}"
        for key, label in (
            ("unverified", "passed through unverified"),
            ("rejected", "rejected by verification"),
            ("incomplete", "cut off"),
            ("failed", "refused by every origin"),
            ("missing", "absent from every origin"),
        )
        if counts.get(key)
    ]
    summary = "Provisioning package store: " + ", ".join(parts)
    if problems:
        summary += "; " + ", ".join(problems)
    return summary + "."


def prepare_store(config: StoreConfig) -> bool:
    """Prepare the store for one build (False if unwritable). Caller must hold the provisioned
    cache's global exclusive lock so nothing else serves or writes concurrently.
    """

    now = time.time()
    try:
        current = config.store / "ubuntu" / config.snapshot
        current.mkdir(parents=True, exist_ok=True)
        (current / USED_MARKER_NAME).touch()
        externals = config.store / "external"
        externals.mkdir(exist_ok=True)
        for digest in config.external:
            entry = externals / digest
            entry.mkdir(exist_ok=True)
            (entry / USED_MARKER_NAME).touch()
        partial = config.store / PARTIAL_DIRECTORY_NAME
        if partial.is_dir():
            shutil.rmtree(partial)
        partial.mkdir()
        for entry in list((config.store / "ubuntu").iterdir()) + list(externals.iterdir()):
            if not entry.is_dir() or entry.is_symlink():
                continue
            if entry == current or entry.name in config.external:
                continue
            try:
                last_used = (entry / USED_MARKER_NAME).stat().st_mtime
            except OSError:
                last_used = 0.0
            if now - last_used > STALE_ENTRY_SECONDS:
                shutil.rmtree(entry)
    except OSError:
        return False
    return True


def serve_command(
    *, store: Path, log: Path, snapshot: str, external: dict[str, str]
) -> list[str]:

    command = [
        sys.executable,
        os.fspath(SERVER_SCRIPT),
        "serve",
        f"--store={store}",
        f"--snapshot={snapshot}",
        f"--log={log}",
    ]
    command.extend(f"--external={digest}={url}" for digest, url in external.items())
    return command


def guestfwd_rule(command: list[str]) -> str:
    """Build the QEMU `guestfwd` netdev option; QEMU splits options on commas (requiring `,,` for
    literal commas) and libslirp then parses the command using shell quoting rules.
    """

    quoted = " ".join(shlex.quote(part) for part in command)
    return f"guestfwd=tcp:{GUEST_ADDRESS}:{GUEST_PORT}-cmd:{quoted.replace(',', ',,')}"


def _arm_parent_death_signal() -> None:
    try:
        libc = ctypes.CDLL(None, use_errno=True)
        libc.prctl(1, signal.SIGTERM, 0, 0, 0)
    except (OSError, AttributeError):
        pass


def _write_all(descriptor: int) -> Callable[[bytes], None]:
    def write(data: bytes) -> None:
        view = memoryview(data)
        while view:
            written = os.write(descriptor, view)
            view = view[written:]

    return write


def parse_external(values: list[str]) -> dict[str, str]:
    external: dict[str, str] = {}
    for value in values:
        digest, separator, url = value.partition("=")
        if not separator or SHA256_HEX.fullmatch(digest) is None or not url:
            raise argparse.ArgumentTypeError(
                "external downloads are SHA256=URL assignments"
            )
        external[digest] = url
    return external


def main(argv: list[str]) -> int:
    parser = argparse.ArgumentParser(description=__doc__.splitlines()[0])
    commands = parser.add_subparsers(dest="command", required=True)
    serve = commands.add_parser("serve", help="answer one guest connection on stdin/stdout")
    serve.add_argument("--store", required=True, type=Path)
    serve.add_argument("--snapshot", required=True)
    serve.add_argument("--log", type=Path)
    serve.add_argument("--snapshot-origin", default=SNAPSHOT_ORIGIN)
    serve.add_argument("--external", action="append", default=[])
    arguments = parser.parse_args(argv)
    config = StoreConfig(
        store=arguments.store,
        snapshot=arguments.snapshot,
        snapshot_origin=arguments.snapshot_origin,
        external=parse_external(arguments.external),
        log=arguments.log,
    )
    _arm_parent_death_signal()
    if config.log is not None:
        # The connection is stdin, stdout and stderr alike; a traceback must
        # land in the log rather than in the middle of an HTTP answer.
        log_descriptor = os.open(config.log, os.O_WRONLY | os.O_APPEND | os.O_CREAT, 0o644)
        os.dup2(log_descriptor, 2)
        os.close(log_descriptor)
    reader = io.open(0, "rb", buffering=CHUNK_BYTES, closefd=False)
    Connection(config).serve(reader, _write_all(1))
    return 0




def sha256_bytes(data: bytes) -> str:
    return hashlib.sha256(data).hexdigest()


def canonical_json(value: object) -> bytes:
    return json.dumps(value, sort_keys=True, separators=(",", ":"), ensure_ascii=True).encode()


def remove_entry(directory: Path) -> None:
    if directory.is_symlink():
        directory.unlink()
    elif directory.exists():
        shutil.rmtree(directory)


def publish_atomic_entry(directory: Path, data: bytes, *, replace=os.replace) -> None:
    directory.parent.mkdir(parents=True, exist_ok=True)
    with tempfile.TemporaryDirectory(dir=directory.parent, prefix=".publish-") as temporary:
        partial = Path(temporary) / "entry"
        partial.mkdir()
        atomic_file.write_bytes(partial / "data", data)
        os.chmod(partial / "data", 0o444)
        atomic_file.write_bytes(partial / USED_MARKER_NAME, b"")
        remove_entry(directory)
        replace(partial, directory)


class AuthenticatedConnection(Connection):

    def __init__(self, store) -> None:
        self.store, self.config = store, store.config
        # The backing store already reports complete resources once; counting
        # the delivery too would double-count in BuilderStatus.StoreCounters.
        self.log = EventLog(None)
        self.external = Connection(
            StoreConfig(store=store.config.store, snapshot="external-only", external=dict(store.config.external)),
            log=store.log,
        )

    def _answer_authenticated(self, request: Request, client: Client, resolve, error_type: type[Exception]) -> bool:
        if request.target.startswith("/external/"):
            return self.external.answer(request, client)
        if request.method not in ("GET", "HEAD"):
            self._answer_text(client, 405, "only GET and HEAD are served", keep_alive=False)
            return False
        resolved = resolve(request)
        if resolved is None:
            self._answer_text(client, 404, "not an exact provisioning resource", keep_alive=request.keep_alive)
            return request.keep_alive and client.alive
        resource, fetch_path = resolved
        try:
            path = fetch_path()
            relative = Resource("external", PurePosixPath(resource.target.lstrip("/")), (), resource.sha256)
            return self._answer_stored(request, relative, path, path.stat(), client)
        except (OSError, error_type):
            self._answer_text(client, 502, "the provisioning resource could not be authenticated", keep_alive=False)
            return False


def prepare_bucketed_store(store: Path, active: set[str], max_entries: int = 128) -> bool:
    """Bounded cleanup while the builder holds the global provisioning lock."""
    try:
        store.mkdir(parents=True, exist_ok=True)
        (store / ".locks").mkdir(exist_ok=True)
        cursor_path = store / ".cleanup-cursor"
        try:
            cursor = int(cursor_path.read_text()) % 256
        except (OSError, ValueError):
            cursor = 0
        inspected = advance = 0
        for advance in range(16):
            bucket = f"{(cursor + advance) % 256:02x}"
            for name in ("objects", ".partial"):
                directory = store / name / bucket
                if not directory.is_dir():
                    continue
                with os.scandir(directory) as entries:
                    for entry in entries:
                        if inspected >= max_entries:
                            break
                        inspected += 1
                        if entry.name in active or not entry.is_dir(follow_symlinks=False):
                            continue
                        path = Path(entry.path)
                        marker = path / USED_MARKER_NAME
                        last_used = marker.stat().st_mtime if marker.exists() else path.stat().st_mtime
                        if time.time() - last_used > STALE_ENTRY_SECONDS:
                            shutil.rmtree(path)
            if inspected >= max_entries:
                break
        atomic_file.write_text(cursor_path, str((cursor + advance + 1) % 256))
    except OSError:
        return False
    return True


def write_serving_manifest(
    manifest: Path, document: dict, max_bytes: int, error_type: type[Exception], oversize_message: str, server_script: Path,
) -> list[str]:
    encoded = canonical_json(document)
    if len(encoded) > max_bytes:
        raise error_type(oversize_message)
    atomic_file.write_bytes(manifest, encoded)
    return [sys.executable, str(server_script), "--config", str(manifest)]


def read_serving_manifest(manifest: Path, max_bytes: int, error_type: type[Exception], oversize_message: str) -> bytes:
    with open(manifest, "rb") as source:
        encoded = source.read(max_bytes + 1)
    if len(encoded) > max_bytes:
        raise error_type(oversize_message)
    return encoded


def run_authenticated_server(
    argv: list[str], description: str, read_config, build_connection, *, verify_prefix: str
) -> int:
    parser = argparse.ArgumentParser(description=description)
    parser.add_argument("--config", type=Path, required=True)
    arguments = parser.parse_args(argv)
    _arm_parent_death_signal()
    parsed = read_config(arguments.config)
    config = parsed[0] if isinstance(parsed, tuple) else parsed
    if config.log is not None:
        descriptor = os.open(config.log, os.O_WRONLY | os.O_APPEND | os.O_CREAT, 0o644)
        os.dup2(descriptor, 2)
        os.close(descriptor)
    with tempfile.TemporaryDirectory(prefix=verify_prefix) as directory:
        connection = build_connection(parsed, Path(directory))
        try:
            connection.serve(io.open(0, "rb", buffering=CHUNK_BYTES, closefd=False), _write_all(1))
        finally:
            connection.store.log.close()
    return 0
