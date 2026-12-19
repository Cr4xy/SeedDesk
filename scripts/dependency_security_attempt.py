#!/usr/bin/env python3
"""Hold exact dependency-security successes for one authoritative gate attempt.

The coordinator keeps the actual authority in a short-lived process.  Children
receive only a sealed anonymous locator for that process; there is no receipt
file, reusable token, or signing key in a target tree or environment variable.
The authority listens on a socket file in a folder only this account may
enter, which the coordinator makes for one attempt and removes after it, and
answers a connection only after the kernel names this account as its peer.
Every request names and independently digests the exact policy inputs and lock
file.  The authority repeats those reads itself and runs the public-record
policy once for each root or application identity it sees, in its own process,
using the same host-wide public record cache as scans, standalone commands
and other gate attempts. Only this process holds authoritative receipts.

An app of an asset repository the trusted host names is one more identity,
`repository-app` with the application `<repository>/<app>`: its manifest is
named through the link `scripts/app_location.py` makes for the repository below
the checkout's `app-repositories/`, because this process sees no host input.
"""

from __future__ import annotations

import argparse
import ctypes
from dataclasses import dataclass, field
from datetime import datetime, timezone
import errno
import fcntl
import hashlib
import importlib.util
import json
import os
from pathlib import Path
import re
import secrets
import selectors
import shutil
import signal
import socket
import stat
import struct
import subprocess
import sys
import tempfile
import traceback
from typing import Any, Callable


PROTOCOL_SCHEMA = 1
LOCATOR_SCHEMA = 2
LOCATOR_FD = 8
LOCATOR_NAME = "seeddesk-dependency-security-attempt"
LOCATOR_MAX_BYTES = 512
SOCKET_NAME = "authority"
SOCKET_DIRECTORY_PREFIX = "seeddesk-dependency-attempt-"
# A Unix socket address holds 108 bytes, one of them the terminating zero.
SOCKET_PATH_MAX_BYTES = 107
REQUEST_MAX_BYTES = 1024
RESPONSE_MAX_BYTES = 1024
SOCKET_TIMEOUT_SECONDS = 60
REQUEST_TIMEOUT_SECONDS = 10
SERVER_START_TIMEOUT_SECONDS = 30
MAX_POLICY_INPUT_BYTES = 2 * 1024 * 1024
MAX_LOCKFILE_BYTES = 16 * 1024 * 1024
ATTEMPT_REQUIRED_ENVIRONMENT = "SEEDDESK_DEPENDENCY_SECURITY_ATTEMPT_REQUIRED"
POLICY_MODULE_NAME = "seeddesk_dependency_security_policy"
# fixture-dependency: supply-chain/audits.toml
POLICY_INPUTS = (
    "scripts/dependency_security.py",
    "scripts/dependency_record_cache.py",
    "scripts/lock_context.py",
    "scripts/crate_standing.py",
    "scripts/dependency_security_attempt.py",
    "scripts/cargo.sh",
    "scripts/cargo_cache_view.py",
    "scripts/crate_archive_store.py",
    "scripts/native_archive_cache.py",
    "scripts/shared_build_cache.py",
    "scripts/atomic_file.py",
    "scripts/native_programs.py",
    # The X server's pins and the code that judges their advisories.
    "scripts/native_sources.py",
    "scripts/release_signatures.py",
    "scripts/xwayland_server.py",
    "supply-chain/audits.toml",
)
APP_ID = re.compile(r"[a-z0-9]+(?:-[a-z0-9]+)*\Z")


def _native_programs(root):
    # As for the policy module below: load the exact candidate file, never a
    # module selected by the caller's Python import path.
    name = "seeddesk_native_programs_" + hashlib.sha256(os.fsencode(root)).hexdigest()
    specification = importlib.util.spec_from_file_location(name, root / "scripts/native_programs.py")
    if specification is None or specification.loader is None:
        raise AttemptError("the native program reader is unavailable")
    module = importlib.util.module_from_spec(specification)
    sys.modules[name] = module
    specification.loader.exec_module(module)
    return module
# Where the links to the asset repositories the host names lie, and how such a
# repository is named (`scripts/app_location.py`).
REPOSITORIES_DIRECTORY = "app-repositories"
REPOSITORY_NAME = re.compile(r"[a-z0-9][a-z0-9._-]{0,63}\Z")
HEX_128 = re.compile(r"[0-9a-f]{32}\Z")
SHA256 = re.compile(r"[0-9a-f]{64}\Z")
EVENT_PREFIX = "SEEDDESK_DEPENDENCY_SECURITY_EVENT "
PR_SET_PDEATHSIG = 1
REQUIRED_SEALS = (
    getattr(fcntl, "F_SEAL_SEAL", 0x0001)
    | getattr(fcntl, "F_SEAL_SHRINK", 0x0002)
    | getattr(fcntl, "F_SEAL_GROW", 0x0004)
    | getattr(fcntl, "F_SEAL_WRITE", 0x0008)
)


class AttemptError(RuntimeError):
    """The attempt authority or one of its exact inputs is unsafe."""


@dataclass(frozen=True)
class FileSnapshot:
    digest: str
    identity: tuple[int, int, int, int, int, int]
    parent_identity: tuple[int, int, int, int, int, int]


@dataclass(frozen=True)
class PolicySnapshot:
    digest: str
    identities: tuple[tuple[int, int, int, int, int, int], ...]
    # Excluded from equality (compare=False) because unrelated entries like __pycache__ can alter a
    # directory between requests; compared explicitly around each single request to prevent
    # parent-directory replacement races during policy reads or validation.
    directory_identities: tuple[tuple[int, int, int, int, int, int], ...] = field(compare=False)


@dataclass(frozen=True)
class Locator:
    attempt: str
    socket_path: str
    server_pid: int

    @property
    def address(self) -> str:
        return self.socket_path


def _valid_socket_path(value: object) -> bool:

    return (
        isinstance(value, str)
        and value.isascii()
        and os.path.isabs(value)
        and os.path.normpath(value) == value
        and os.path.basename(value) == SOCKET_NAME
        and os.path.basename(os.path.dirname(value)).startswith(SOCKET_DIRECTORY_PREFIX)
        and len(os.fsencode(value)) <= SOCKET_PATH_MAX_BYTES
    )


def private_socket_directory(parent: str = "/tmp") -> Path:
    """Creates the authority's private socket directory and re-verifies ownership/mode rather than
    trusting mkdtemp's creation mode alone, keeping other accounts from accessing the socket or
    planting files.
    """

    directory = Path(tempfile.mkdtemp(prefix=SOCKET_DIRECTORY_PREFIX, dir=parent))
    try:
        _verify_socket_directory(directory)
        if len(os.fsencode(os.fspath(directory / SOCKET_NAME))) > SOCKET_PATH_MAX_BYTES:
            raise AttemptError("the dependency-attempt socket path is too long")
    except BaseException:
        shutil.rmtree(directory, ignore_errors=True)
        raise
    return directory


def _verify_socket_directory(directory: Path) -> None:
    try:
        metadata = os.lstat(directory)
    except OSError as error:
        raise AttemptError(f"cannot inspect the dependency-attempt socket folder: {error}") from error
    if (
        not stat.S_ISDIR(metadata.st_mode)
        or metadata.st_uid != os.geteuid()
        or stat.S_IMODE(metadata.st_mode) != 0o700
    ):
        raise AttemptError("the dependency-attempt socket folder is not private to this account")


def _metadata_identity(metadata: os.stat_result) -> tuple[int, int, int, int, int, int]:
    return (
        metadata.st_dev,
        metadata.st_ino,
        metadata.st_mode,
        metadata.st_size,
        metadata.st_mtime_ns,
        metadata.st_ctime_ns,
    )


def _regular_file_bytes(path: Path, maximum: int, label: str) -> tuple[bytes, FileSnapshot]:

    flags = os.O_RDONLY | getattr(os, "O_CLOEXEC", 0) | getattr(os, "O_NOFOLLOW", 0)
    try:
        parent_before = path.parent.lstat()
        named_before = path.lstat()
        descriptor = os.open(path, flags)
    except OSError as error:
        raise AttemptError(f"cannot open {label} safely: {error}") from error
    try:
        opened_before = os.fstat(descriptor)
        if stat.S_ISLNK(parent_before.st_mode) or not stat.S_ISDIR(
            parent_before.st_mode
        ):
            raise AttemptError(f"the directory containing {label} must be real")
        if not stat.S_ISREG(opened_before.st_mode):
            raise AttemptError(f"{label} must be a real regular file")
        if _metadata_identity(named_before) != _metadata_identity(opened_before):
            raise AttemptError(f"{label} changed while it was opened")
        if opened_before.st_nlink != 1:
            raise AttemptError(f"{label} must have exactly one name")
        if opened_before.st_size > maximum:
            raise AttemptError(f"{label} exceeds its size limit")
        raw = bytearray()
        while len(raw) <= maximum:
            piece = os.read(descriptor, min(1024 * 1024, maximum + 1 - len(raw)))
            if not piece:
                break
            raw.extend(piece)
        opened_after = os.fstat(descriptor)
        try:
            parent_after = path.parent.lstat()
            named_after = path.lstat()
        except OSError as error:
            raise AttemptError(f"{label} disappeared while it was read: {error}") from error
        identity = _metadata_identity(opened_before)
        parent_identity = _metadata_identity(parent_before)
        if (
            len(raw) > maximum
            or len(raw) != opened_before.st_size
            or opened_after.st_nlink != 1
            or named_after.st_nlink != 1
            or _metadata_identity(opened_after) != identity
            or _metadata_identity(named_after) != identity
            or _metadata_identity(parent_after) != parent_identity
        ):
            raise AttemptError(f"{label} changed while it was read")
        return bytes(raw), FileSnapshot(
            hashlib.sha256(raw).hexdigest(), identity, parent_identity
        )
    except OSError as error:
        raise AttemptError(f"cannot read {label}: {error}") from error
    finally:
        os.close(descriptor)


def _root_directory(root: Path) -> Path:
    declared = root.absolute()
    try:
        metadata = declared.lstat()
        resolved = declared.resolve(strict=True)
    except OSError as error:
        raise AttemptError(f"cannot inspect the dependency-security root: {error}") from error
    if stat.S_ISLNK(metadata.st_mode) or not stat.S_ISDIR(metadata.st_mode):
        raise AttemptError("the dependency-security root must be a real directory")
    if resolved != declared:
        raise AttemptError("the dependency-security root must be an exact physical path")
    return resolved


def _manifest_identity(root: Path, manifest: Path) -> tuple[str, str | None, Path]:
    declared = manifest.absolute()
    root_manifest = root / "Cargo.toml"
    if declared == root_manifest:
        kind, application = "root", None
    elif declared == root / "root/Cargo.toml" or declared.is_relative_to(root / "host"):
        program = _native_programs(root).for_manifest(root, declared)
        if program is None:
            raise AttemptError("the dependency manifest is not a declared native program")
        kind, application = "native", program.id
    elif declared.is_relative_to(root / "crates" / "apps"):
        relative = declared.relative_to(root / "crates" / "apps")
        if (
            len(relative.parts) != 2
            or relative.parts[1] != "Cargo.toml"
            or APP_ID.fullmatch(relative.parts[0]) is None
            or len(relative.parts[0].encode()) > 48
        ):
            raise AttemptError("the dependency manifest is not one direct shared application crate")
        try:
            resolved = declared.resolve(strict=True)
        except OSError as error:
            raise AttemptError(f"cannot inspect the shared application crate: {error}") from error
        if resolved != declared:
            raise AttemptError("the shared application crate must use an exact physical path")
        kind, application = "app-shared", relative.parts[0]
    elif declared.is_relative_to(root / REPOSITORIES_DIRECTORY):
        kind, application = "repository-app", _repository_application(root, declared)
    else:
        apps_directory = root / "apps"
        try:
            apps_metadata = apps_directory.lstat()
        except OSError as error:
            raise AttemptError(f"cannot inspect the application root: {error}") from error
        if stat.S_ISLNK(apps_metadata.st_mode) or not stat.S_ISDIR(
            apps_metadata.st_mode
        ):
            raise AttemptError("the application root must be a real directory")
        try:
            relative = declared.relative_to(root / "apps")
        except ValueError as error:
            raise AttemptError(
                "the dependency manifest is outside the root and direct apps"
            ) from error
        if len(relative.parts) != 2 or relative.parts[1] != "Cargo.toml":
            raise AttemptError(
                "the dependency manifest is not one direct repository app"
            )
        application = relative.parts[0]
        if APP_ID.fullmatch(application) is None or len(application.encode()) > 48:
            raise AttemptError("the dependency manifest has an invalid application identity")
        directory = root / "apps" / application
        try:
            directory_metadata = directory.lstat()
        except OSError as error:
            raise AttemptError(f"cannot inspect the application directory: {error}") from error
        if stat.S_ISLNK(directory_metadata.st_mode) or not stat.S_ISDIR(
            directory_metadata.st_mode
        ):
            raise AttemptError("the application directory must be a real directory")
        kind = "app"
    try:
        metadata = declared.lstat()
    except OSError as error:
        raise AttemptError(f"cannot inspect the dependency manifest: {error}") from error
    if stat.S_ISLNK(metadata.st_mode) or not stat.S_ISREG(metadata.st_mode):
        raise AttemptError("the dependency manifest must be a real regular file")
    return kind, application, declared


def _repository_application(root: Path, declared: Path) -> str:

    relative = declared.relative_to(root / REPOSITORIES_DIRECTORY)
    if (
        len(relative.parts) != 3
        or relative.parts[2] != "Cargo.toml"
        or REPOSITORY_NAME.fullmatch(relative.parts[0]) is None
        or APP_ID.fullmatch(relative.parts[1]) is None
        or len(relative.parts[1].encode()) > 48
    ):
        raise AttemptError("the dependency manifest is not one app of an asset repository")
    repositories = root / REPOSITORIES_DIRECTORY
    try:
        repositories_metadata = repositories.lstat()
        link_metadata = (repositories / relative.parts[0]).lstat()
        directory_metadata = (repositories / relative.parts[0] / relative.parts[1]).lstat()
    except OSError as error:
        raise AttemptError(f"cannot inspect the asset repository's application: {error}") from error
    if stat.S_ISLNK(repositories_metadata.st_mode) or not stat.S_ISDIR(repositories_metadata.st_mode):
        raise AttemptError("the asset repositories' directory must be a real directory")
    if not stat.S_ISLNK(link_metadata.st_mode):
        raise AttemptError("an asset repository is reached only through the link SeedDesk's tools make")
    if stat.S_ISLNK(directory_metadata.st_mode) or not stat.S_ISDIR(directory_metadata.st_mode):
        raise AttemptError("the asset repository's application directory must be a real directory")
    return f"{relative.parts[0]}/{relative.parts[1]}"


def _manifest_for_request(
    root: Path, kind: str, application: object
) -> tuple[tuple[str, str], Path]:
    if kind == "root" and application is None:
        identity = ("root", "")
        manifest = root / "Cargo.toml"
    elif kind == "repository-app" and isinstance(application, str) and application.count("/") == 1:
        identity = (kind, application)
        manifest = root / REPOSITORIES_DIRECTORY / application / "Cargo.toml"
    elif kind == "native" and isinstance(application, str):
        program = next((entry for entry in _native_programs(root).load(root) if entry.id == application), None)
        if program is None:
            raise AttemptError("the receipt names no declared native program")
        identity = (kind, application)
        manifest = root / program.manifest
    elif (
        kind in ("app", "app-shared")
        and isinstance(application, str)
        and APP_ID.fullmatch(application) is not None
        and len(application.encode()) <= 48
    ):
        identity = (kind, application)
        directory = root / "apps" if kind == "app" else root / "crates" / "apps"
        manifest = directory / application / "Cargo.toml"
    else:
        raise AttemptError("the receipt request has an invalid dependency identity")
    actual_kind, actual_application, manifest = _manifest_identity(root, manifest)
    if (actual_kind, actual_application or "") != identity:
        raise AttemptError("the receipt request does not name its exact manifest")
    return identity, manifest


def _lock_snapshot(manifest: Path) -> FileSnapshot:
    _raw, snapshot = _regular_file_bytes(
        manifest.parent / "Cargo.lock", MAX_LOCKFILE_BYTES, "Cargo lockfile"
    )
    return snapshot


def _policy_snapshot(root: Path) -> PolicySnapshot:
    digest = hashlib.sha256()
    identities: list[tuple[int, int, int, int, int, int]] = []
    directories: dict[str, tuple[int, int, int, int, int, int]] = {}
    for relative in POLICY_INPUTS:
        raw, snapshot = _regular_file_bytes(
            root / relative, MAX_POLICY_INPUT_BYTES, "dependency-policy input"
        )
        encoded = relative.encode("ascii")
        digest.update(len(encoded).to_bytes(4, "big"))
        digest.update(encoded)
        digest.update(len(raw).to_bytes(8, "big"))
        digest.update(raw)
        identities.append(snapshot.identity)
        directory = relative.rpartition("/")[0]
        if directories.setdefault(directory, snapshot.parent_identity) != snapshot.parent_identity:
            raise AttemptError("a dependency-policy directory changed while it was read")
    if not directories:
        raise AttemptError("the dependency policy has no declared inputs")
    return PolicySnapshot(digest.hexdigest(), tuple(identities), tuple(directories.values()))


def _same_policy_observation(left: PolicySnapshot, right: PolicySnapshot) -> bool:
    return left == right and left.directory_identities == right.directory_identities


def _emit_event(authority: str, result: str) -> None:
    value = {
        "authority": authority,
        "event": "dependency_security_reuse",
        "result": result,
        "schema": 1,
    }
    print(EVENT_PREFIX + json.dumps(value, separators=(",", ":"), sort_keys=True), flush=True)


def _locator_bytes(locator: Locator) -> bytes:
    return (
        json.dumps(
            {
                "attempt": locator.attempt,
                "schema": LOCATOR_SCHEMA,
                "server_pid": locator.server_pid,
                "socket_path": locator.socket_path,
            },
            separators=(",", ":"),
            sort_keys=True,
        )
        + "\n"
    ).encode("ascii")


def _descriptor_is_this_attempts_own_file(descriptor: int) -> bool:
    """Distinguishes this module's memfd from unrelated inherited FDs (e.g. gate-lane sealed
    receipts sharing mode 0400, 0 links, and all seals) via its /proc/self/fd kernel name; returns
    True when /proc is unavailable so the remaining identity checks still run.
    """

    try:
        target = os.readlink(f"/proc/self/fd/{descriptor}")
    except OSError:
        return True
    return target.removesuffix(" (deleted)") == f"/memfd:{LOCATOR_NAME}"


def _read_locator(descriptor: int = LOCATOR_FD) -> Locator | None:
    try:
        metadata = os.fstat(descriptor)
    except OSError as error:
        if error.errno == errno.EBADF:
            return None
        raise AttemptError(f"cannot inspect the dependency-attempt locator: {error}") from error
    # Somebody else's descriptor at this number is not a broken locator; it is
    # no locator at all, and is answered exactly as a closed position is. A
    # gate lane which failed here would be refusing to build over a file it
    # never claimed had anything to do with dependency security.
    if not _descriptor_is_this_attempts_own_file(descriptor):
        return None
    if (
        not stat.S_ISREG(metadata.st_mode)
        or metadata.st_uid != os.geteuid()
        or stat.S_IMODE(metadata.st_mode) != 0o400
        or metadata.st_nlink != 0
        or not 1 <= metadata.st_size <= LOCATOR_MAX_BYTES
    ):
        raise AttemptError("the dependency-attempt locator has an unsafe file identity")
    try:
        seals = fcntl.fcntl(descriptor, fcntl.F_GET_SEALS)
        raw = os.pread(descriptor, LOCATOR_MAX_BYTES + 1, 0)
    except OSError as error:
        raise AttemptError(f"cannot read the dependency-attempt locator: {error}") from error
    if seals & REQUIRED_SEALS != REQUIRED_SEALS or len(raw) != metadata.st_size:
        raise AttemptError("the dependency-attempt locator is not sealed exactly")
    try:
        value = json.loads(raw.decode("ascii"))
    except (UnicodeDecodeError, json.JSONDecodeError) as error:
        raise AttemptError("the dependency-attempt locator is malformed") from error
    if not isinstance(value, dict) or set(value) != {
        "attempt",
        "schema",
        "server_pid",
        "socket_path",
    }:
        raise AttemptError("the dependency-attempt locator has unexpected fields")
    attempt = value.get("attempt")
    server_pid = value.get("server_pid")
    socket_path = value.get("socket_path")
    if (
        value.get("schema") != LOCATOR_SCHEMA
        or not isinstance(attempt, str)
        or HEX_128.fullmatch(attempt) is None
        or not _valid_socket_path(socket_path)
        or not isinstance(server_pid, int)
        or isinstance(server_pid, bool)
        or not 1 <= server_pid <= 2**31 - 1
    ):
        raise AttemptError("the dependency-attempt locator has invalid values")
    return Locator(attempt, socket_path, server_pid)


def _optional_locator(descriptor: int = LOCATOR_FD) -> Locator | None:
    """Returns None instead of failing when FD 8 holds an unrelated sealed memfd (e.g. app-format or
    shared-test receipts from cargo.sh in long Python suites); required reads still use
    _read_locator to fail hard on missing or unreadable authority.
    """

    try:
        return _read_locator(descriptor)
    except AttemptError:
        return None


def inherited_attempt_descriptors(*, required: bool = False) -> tuple[int, ...]:
    locator = _read_locator() if required else _optional_locator()
    if locator is None:
        if required:
            raise AttemptError("the authoritative dependency-attempt locator is missing")
        return ()
    return (LOCATOR_FD,)


def descriptor_clear_of_the_locator(descriptor: int) -> int:
    """Moves an inherited receipt or fixture FD off reserved LOCATOR_FD (lowest-free FD allocation
    can land on FD 8 when FDs 0-7 are open, blocking authority handoff). Calls os.dup before
    os.close so the replacement cannot land back on LOCATOR_FD.
    """
    if descriptor != LOCATOR_FD:
        return descriptor
    moved = os.dup(descriptor)
    os.close(descriptor)
    return moved


def _request(locator: Locator, value: dict[str, object]) -> dict[str, object]:
    payload = json.dumps(value, separators=(",", ":"), sort_keys=True).encode("ascii")
    if len(payload) > REQUEST_MAX_BYTES:
        raise AttemptError("the dependency-attempt request exceeds its size limit")
    connection = socket.socket(socket.AF_UNIX, socket.SOCK_SEQPACKET | socket.SOCK_CLOEXEC)
    connection.settimeout(SOCKET_TIMEOUT_SECONDS)
    try:
        connection.connect(locator.address)
        peer = connection.getsockopt(
            socket.SOL_SOCKET, socket.SO_PEERCRED, struct.calcsize("3i")
        )
        peer_pid, peer_uid, _peer_gid = struct.unpack("3i", peer)
        if peer_pid != locator.server_pid or peer_uid != os.geteuid():
            raise AttemptError(
                "the dependency-attempt locator reached the wrong authority process"
            )
        connection.sendall(payload)
        while True:
            try:
                response = connection.recv(RESPONSE_MAX_BYTES + 1)
                break
            except TimeoutError:
                # This is a live, identity-checked local authority. Its public
                # checks have bounded retries, but a whole graph on a loaded
                # host has no honest fixed wall-time budget. EOF still fails.
                print(
                    "Still waiting for this gate's dependency verification. "
                    "Inspect the active gate for its current network and worker state.",
                    file=sys.stderr, flush=True,
                )
    except AttemptError:
        raise
    except OSError as error:
        raise AttemptError(f"the dependency-attempt authority is unavailable: {error}") from error
    finally:
        connection.close()
    if not response or len(response) > RESPONSE_MAX_BYTES:
        raise AttemptError("the dependency-attempt authority returned an invalid response size")
    try:
        parsed = json.loads(response.decode("ascii"))
    except (UnicodeDecodeError, json.JSONDecodeError) as error:
        raise AttemptError("the dependency-attempt authority returned malformed data") from error
    if not isinstance(parsed, dict):
        raise AttemptError("the dependency-attempt authority did not return an object")
    return parsed


def _response_ok(
    response: dict[str, object], locator: Locator, nonce: str, *, operation: str
) -> str | None:
    common = {"attempt", "nonce", "schema", "status"}
    if response.get("status") == "error":
        if set(response) != common:
            raise AttemptError("the dependency-attempt refusal was malformed")
        if (
            response.get("schema") != PROTOCOL_SCHEMA
            or response.get("attempt") != locator.attempt
            or response.get("nonce") != nonce
        ):
            raise AttemptError("the dependency-attempt refusal did not match this request")
        raise AttemptError("the exact dependency validation failed")
    expected = common if operation == "status" else common | {"result"}
    if set(response) != expected:
        raise AttemptError("the dependency-attempt success response was malformed")
    if (
        response.get("schema") != PROTOCOL_SCHEMA
        or response.get("status") != "ok"
        or response.get("attempt") != locator.attempt
        or response.get("nonce") != nonce
    ):
        raise AttemptError("the dependency-attempt response did not match this request")
    if operation == "status":
        return None
    result = response.get("result")
    if result not in {"hit", "miss"}:
        raise AttemptError("the dependency-attempt result is invalid")
    return str(result)


def attempt_status() -> bool:
    locator = _read_locator()
    if locator is None:
        return False
    nonce = secrets.token_hex(16)
    response = _request(
        locator,
        {
            "attempt": locator.attempt,
            "nonce": nonce,
            "operation": "status",
            "schema": PROTOCOL_SCHEMA,
        },
    )
    _response_ok(response, locator, nonce, operation="status")
    return True


def _sanitized_environment() -> dict[str, str]:
    environment = {
        "LANG": "C.UTF-8",
        "LC_ALL": "C.UTF-8",
        "PATH": "/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin",
        "TEMP": "/tmp",
        "TMP": "/tmp",
        "TMPDIR": "/tmp",
    }
    # A gate runner server's job judges crate standing with the verdicts it
    # was sent, and never downloads crates.io's database dump to build them.
    supplied = os.environ.get("SEEDDESK_CRATE_STANDING_SUPPLIED")
    if supplied:
        environment["SEEDDESK_CRATE_STANDING_SUPPLIED"] = supplied
    return environment


def _standalone_check(
    root: Path, manifest: Path, cache_directory: Path | None, *, accept_known_advisories: bool = False,
    invoked_as: str | None = None, accept_unreadable_audits: bool = False,
) -> int:
    command = [
        "/usr/bin/python3",
        "-I",
        os.fspath(root / "scripts/dependency_security.py"),
        "--manifest",
        os.fspath(manifest),
    ]
    if cache_directory is not None:
        command.extend(("--cache-directory", os.fspath(cache_directory)))
    if accept_known_advisories:
        command.append("--accept-known-advisories")
    if accept_unreadable_audits:
        command.append("--accept-unreadable-audits")
    if invoked_as is not None:
        command.extend(("--invoked-as", invoked_as))
    return subprocess.run(command, cwd="/", env=_sanitized_environment(), check=False).returncode


def check_or_reuse(
    root: Path,
    manifest: Path,
    cache_directory: Path | None,
    *,
    required: bool,
    accept_known_advisories: bool = False,
    invoked_as: str | None = None,
    accept_unreadable_audits: bool = False,
) -> int:
    """Checks manifest via live authority or standalone. Authoritative/required checks never honor
    ACCEPT_KNOWN_ADVISORIES=1 or ACCEPT_UNREADABLE_AUDITS=1 (required rejects them; live authority
    ignores them), and invoked_as override hints apply only standalone.
    """
    if required and accept_known_advisories:
        raise AttemptError(
            "an authoritative gate never builds past a known security advisory, "
            "so ACCEPT_KNOWN_ADVISORIES=1 does not apply to it"
        )
    if required and accept_unreadable_audits:
        raise AttemptError(
            "an authoritative gate never accepts a crate only an unreadable audit set "
            "might vouch for, so ACCEPT_UNREADABLE_AUDITS=1 does not apply to it"
        )
    root = _root_directory(root)
    kind, application, manifest = _manifest_identity(root, manifest)
    locator = _read_locator() if required else _optional_locator()
    if locator is None:
        if required:
            raise AttemptError(
                "the authoritative dependency-attempt authority is missing"
            )
        return _standalone_check(root, manifest, cache_directory,
                                 accept_known_advisories=accept_known_advisories,
                                 invoked_as=invoked_as,
                                 accept_unreadable_audits=accept_unreadable_audits)
    if accept_known_advisories:
        print(
            "This build runs inside an authoritative gate attempt, which never builds "
            "past a known security advisory; ACCEPT_KNOWN_ADVISORIES=1 does not apply.",
            file=sys.stderr,
        )
    if accept_unreadable_audits:
        print(
            "This build runs inside an authoritative gate attempt, which never accepts a "
            "crate only an unreadable audit set might vouch for; ACCEPT_UNREADABLE_AUDITS=1 "
            "does not apply.",
            file=sys.stderr,
        )

    before_lock = _lock_snapshot(manifest)
    before_policy = _policy_snapshot(root)
    nonce = secrets.token_hex(16)
    response = _request(
        locator,
        {
            "application": application,
            "attempt": locator.attempt,
            "kind": kind,
            "lock_sha256": before_lock.digest,
            "nonce": nonce,
            "operation": "check",
            "policy_sha256": before_policy.digest,
            "schema": PROTOCOL_SCHEMA,
        },
    )
    result = _response_ok(response, locator, nonce, operation="check")
    after_lock = _lock_snapshot(manifest)
    after_policy = _policy_snapshot(root)
    if after_lock != before_lock or not _same_policy_observation(
        after_policy, before_policy
    ):
        raise AttemptError("a dependency-security input changed around its receipt")
    if result == "hit":
        print(
            "Dependency supply-chain precheck passed using this authoritative "
            "gate attempt's exact receipt."
        )
    return 0


Validator = Callable[[Path], int]


def load_policy_module(root: Path) -> Any:
    """Loads digested scripts/dependency_security.py by exact path under a private module name
    (never via sys.path) so validation uses only the snapshotted file; sets dont_write_bytecode
    because a new __pycache__ entry would alter the policy directory's identity.
    """

    path = root / "scripts/dependency_security.py"
    specification = importlib.util.spec_from_file_location(POLICY_MODULE_NAME, path)
    if specification is None or specification.loader is None:
        raise AttemptError("the dependency policy cannot be loaded")
    module = importlib.util.module_from_spec(specification)
    previous = sys.dont_write_bytecode
    sys.dont_write_bytecode = True
    # Dataclasses resolve the policy's postponed annotations through the
    # module registry, so the module must be registered while it executes.
    sys.modules[POLICY_MODULE_NAME] = module
    try:
        specification.loader.exec_module(module)
    except (Exception, SystemExit) as error:
        sys.modules.pop(POLICY_MODULE_NAME, None)
        raise AttemptError(f"the dependency policy failed to load: {error}") from error
    finally:
        sys.dont_write_bytecode = previous
    return module


class AttemptAuthority:
    """Authority-private mutable receipt state; parsed host-cache public answers may outlive an
    attempt, whereas validated lockfile receipts must not.
    """

    def __init__(
        self,
        root: Path,
        attempt: str,
        *,
        validator: Validator | None = None,
        records: Any = None,
        clock: Callable[[], datetime] = lambda: datetime.now(timezone.utc),
    ) -> None:
        self.root = _root_directory(root)
        self.attempt = attempt
        self.policy = _policy_snapshot(self.root)
        self.validator = validator or self._run_validator
        self.records = records
        self.clock = clock
        self._policy_module: Any = None
        # When the withdrawal exceptions the last validation relied on end.
        self._exceptions_end: datetime | None = None
        # An attempt may run for hours, across the end of an exception that
        # one of its receipts relied on: such a receipt ends with it.
        self.validated_until: dict[tuple[str, str], datetime] = {}
        self.observed: dict[
            tuple[str, str],
            tuple[str, tuple[int, int, int, int, int, int], str],
        ] = {}
        self.validated: dict[
            tuple[str, str],
            tuple[str, tuple[int, int, int, int, int, int], str],
        ] = {}

    def _policy(self) -> Any:
        if self._policy_module is None:
            module = load_policy_module(self.root)
            if _policy_snapshot(self.root) != self.policy:
                raise AttemptError("the dependency-policy inputs changed during the attempt")
            self._policy_module = module
        return self._policy_module

    def _public_records(self) -> Any:
        if self.records is None:
            policy = self._policy()
            self.records = policy.PublicRecords.globally_cached()
        return self.records

    def _run_validator(self, manifest: Path) -> int:
        """Validates one exact manifest against host public records (which hold only public answers,
        never validation proof); checksum, age, and advisory checks always run per identity, and
        failure fails only that receipt.
        """

        try:
            policy = self._policy()
            records = self._public_records()
            try:
                now = self.clock()
                self._exceptions_end = policy.withdrawal_exceptions_end(
                    policy.load_lockfile(manifest).packages, now
                )
                return policy.run_precheck(
                    manifest,
                    None,
                    records=records,
                    now=now,
                    emit_cache_event=False,
                )
            except (policy.PrecheckError, OSError, RuntimeError) as error:
                policy.print_unavailable(
                    error
                    if isinstance(error, policy.PrecheckError)
                    else policy.PrecheckError(str(error))
                )
                return 1
        except AttemptError as error:
            print(f"Dependency security attempt refused: {error}", file=sys.stderr)
            return 1
        except Exception:  # noqa: BLE001
            # A crashed validation is a failed validation. It must not take
            # the authority, and with it every later check of this attempt,
            # down with it.
            traceback.print_exc()
            return 1
        finally:
            sys.stdout.flush()
            sys.stderr.flush()

    def check(
        self,
        kind: str,
        application: object,
        expected_lock: object,
        expected_policy: object,
    ) -> str:
        if not isinstance(expected_lock, str) or SHA256.fullmatch(expected_lock) is None:
            raise AttemptError("the requested lock digest is malformed")
        if not isinstance(expected_policy, str) or SHA256.fullmatch(expected_policy) is None:
            raise AttemptError("the requested policy digest is malformed")
        identity, manifest = _manifest_for_request(self.root, kind, application)
        current_policy = _policy_snapshot(self.root)
        if current_policy != self.policy:
            raise AttemptError("the dependency-policy inputs changed during the attempt")
        if current_policy.digest != expected_policy:
            raise AttemptError(
                "the requester read other dependency-policy inputs or approvals "
                "than this attempt's authority"
            )
        current_lock = _lock_snapshot(manifest)
        if current_lock.digest != expected_lock:
            raise AttemptError("the Cargo lockfile changed before validation")
        # Content digests bind the security decision. File identities additionally
        # make an identical-byte replacement a new observation that must be
        # validated rather than a way to inherit the earlier receipt.
        receipt = (
            current_lock.digest,
            current_lock.identity,
            current_policy.digest,
        )
        ends = self.validated_until.get(identity)
        if (
            self.observed.get(identity) == receipt
            and self.validated.get(identity) == receipt
            and (ends is None or self.clock() < ends)
        ):
            _emit_event("attempt", "hit")
            return "hit"

        # Observing different bytes or file identity invalidates the earlier
        # receipt even when validation fails or the lock later changes back.
        self.observed[identity] = receipt
        self.validated.pop(identity, None)
        self.validated_until.pop(identity, None)
        self._exceptions_end = None
        _emit_event("attempt", "miss")
        if self.validator(manifest) != 0:
            raise AttemptError("the public dependency records did not pass")
        after_policy = _policy_snapshot(self.root)
        after_lock = _lock_snapshot(manifest)
        if (
            not _same_policy_observation(after_policy, current_policy)
            or after_lock != current_lock
        ):
            raise AttemptError("a dependency-security input changed during validation")
        self.validated[identity] = receipt
        if self._exceptions_end is not None:
            self.validated_until[identity] = self._exceptions_end
        return "miss"


def _send_response(connection: socket.socket, value: dict[str, object]) -> None:
    payload = json.dumps(value, separators=(",", ":"), sort_keys=True).encode("ascii")
    if len(payload) > RESPONSE_MAX_BYTES:
        raise AttemptError("the dependency-attempt response exceeds its size limit")
    connection.sendall(payload)


def _serve_connection_with_refusal(
    connection: socket.socket, authority: AttemptAuthority
) -> None:
    """Handle one frame while preserving its nonce for a fail-closed refusal."""

    request: dict[str, object] | None = None
    try:
        connection.settimeout(REQUEST_TIMEOUT_SECONDS)
        peer = connection.getsockopt(
            socket.SOL_SOCKET, socket.SO_PEERCRED, struct.calcsize("3i")
        )
        _pid, uid, _gid = struct.unpack("3i", peer)
        # Nothing another account sends is read: the folder already keeps
        # other accounts out, and the kernel's word on the peer is checked
        # before a single byte of its request is taken.
        if uid != os.geteuid():
            raise AttemptError("the dependency-attempt request came from another account")
        raw = connection.recv(REQUEST_MAX_BYTES + 1)
        if not raw or len(raw) > REQUEST_MAX_BYTES:
            raise AttemptError("the dependency-attempt request size is invalid")
        parsed = json.loads(raw.decode("ascii"))
        if not isinstance(parsed, dict):
            raise AttemptError("the dependency-attempt request is not an object")
        request = parsed
        attempt = request.get("attempt")
        nonce = request.get("nonce")
        if (
            attempt != authority.attempt
            or not isinstance(nonce, str)
            or HEX_128.fullmatch(nonce) is None
            or request.get("schema") != PROTOCOL_SCHEMA
        ):
            raise AttemptError("the dependency-attempt request has invalid common fields")
        operation = request.get("operation")
        if operation == "status":
            if set(request) != {"attempt", "nonce", "operation", "schema"}:
                raise AttemptError("the dependency-attempt status request has unexpected fields")
            result = None
        elif operation == "check":
            if set(request) != {
                "application", "attempt", "kind", "lock_sha256", "nonce",
                "operation", "policy_sha256", "schema",
            }:
                raise AttemptError("the dependency-attempt check request has unexpected fields")
            kind = request.get("kind")
            if not isinstance(kind, str):
                raise AttemptError("the dependency-attempt check kind is invalid")
            result = authority.check(
                kind,
                request.get("application"),
                request.get("lock_sha256"),
                request.get("policy_sha256"),
            )
        else:
            raise AttemptError("the dependency-attempt operation is invalid")
        response: dict[str, object] = {
            "attempt": authority.attempt,
            "nonce": nonce,
            "schema": PROTOCOL_SCHEMA,
            "status": "ok",
        }
        if result is not None:
            response["result"] = result
        _send_response(connection, response)
    except (AttemptError, OSError, UnicodeDecodeError, json.JSONDecodeError) as error:
        nonce = request.get("nonce") if isinstance(request, dict) else None
        attempt = request.get("attempt") if isinstance(request, dict) else None
        if (
            isinstance(nonce, str)
            and HEX_128.fullmatch(nonce) is not None
            and attempt == authority.attempt
        ):
            try:
                _send_response(
                    connection,
                    {
                        "attempt": authority.attempt,
                        "nonce": nonce,
                        "schema": PROTOCOL_SCHEMA,
                        "status": "error",
                    },
                )
            except OSError:
                pass
        print(f"Dependency security attempt refused: {error}", file=sys.stderr, flush=True)


def serve_attempt(
    listener: socket.socket,
    shutdown_descriptor: int,
    authority: AttemptAuthority,
) -> int:
    selector = selectors.DefaultSelector()
    selector.register(listener, selectors.EVENT_READ, "request")
    selector.register(shutdown_descriptor, selectors.EVENT_READ, "shutdown")
    try:
        while True:
            for key, _events in selector.select():
                if key.data == "shutdown":
                    os.read(shutdown_descriptor, 1)
                    return 0
                connection, _address = listener.accept()
                with connection:
                    _serve_connection_with_refusal(connection, authority)
    finally:
        selector.close()


def serve_from_descriptors(
    root: Path,
    attempt: str,
    socket_path: str,
    coordinator_pid: int,
    ready_descriptor: int,
    shutdown_descriptor: int,
) -> int:
    if (
        HEX_128.fullmatch(attempt) is None
        or not _valid_socket_path(socket_path)
        or coordinator_pid <= 1
        or ready_descriptor < 3
        or shutdown_descriptor < 3
        or ready_descriptor == shutdown_descriptor
    ):
        raise AttemptError("the dependency-attempt server descriptors are malformed")
    libc = ctypes.CDLL(None, use_errno=True)
    prctl = libc.prctl
    prctl.argtypes = [
        ctypes.c_int,
        ctypes.c_ulong,
        ctypes.c_ulong,
        ctypes.c_ulong,
        ctypes.c_ulong,
    ]
    prctl.restype = ctypes.c_int
    if prctl(PR_SET_PDEATHSIG, signal.SIGTERM, 0, 0, 0) != 0:
        error = ctypes.get_errno()
        raise AttemptError(
            f"cannot bind the dependency-attempt authority to its coordinator: "
            f"{os.strerror(error)}"
        )
    if os.getppid() != coordinator_pid:
        raise AttemptError("the dependency-attempt coordinator ended during server startup")
    locator = Locator(attempt, socket_path, os.getpid())
    listener = socket.socket(socket.AF_UNIX, socket.SOCK_SEQPACKET | socket.SOCK_CLOEXEC)
    try:
        try:
            ready_metadata = os.fstat(ready_descriptor)
            shutdown_metadata = os.fstat(shutdown_descriptor)
        except OSError as error:
            raise AttemptError(
                f"cannot inspect the dependency-attempt control channels: {error}"
            ) from error
        if not stat.S_ISFIFO(ready_metadata.st_mode) or not stat.S_ISFIFO(
            shutdown_metadata.st_mode
        ):
            raise AttemptError("the dependency-attempt server channels are unsafe")
        _verify_socket_directory(Path(socket_path).parent)
        listener.bind(locator.address)
        listener.listen(64)
        authority = AttemptAuthority(root, attempt)
        if os.write(ready_descriptor, b"1") != 1:
            raise AttemptError("the dependency-attempt readiness signal was incomplete")
        os.close(ready_descriptor)
        ready_descriptor = -1
        return serve_attempt(listener, shutdown_descriptor, authority)
    finally:
        listener.close()
        if ready_descriptor >= 0:
            try:
                os.close(ready_descriptor)
            except OSError:
                pass
        try:
            os.close(shutdown_descriptor)
        except OSError:
            pass


def _create_locator(locator: Locator) -> int:
    if not hasattr(os, "memfd_create"):
        raise AttemptError("the kernel has no sealed anonymous-file support")
    descriptor = os.memfd_create(
        LOCATOR_NAME,
        getattr(os, "MFD_CLOEXEC", 0x0001) | getattr(os, "MFD_ALLOW_SEALING", 0x0002),
    )
    try:
        payload = _locator_bytes(locator)
        os.write(descriptor, payload)
        os.fchmod(descriptor, 0o400)
        fcntl.fcntl(descriptor, fcntl.F_ADD_SEALS, REQUIRED_SEALS)
        if _read_locator(descriptor) != locator:
            raise AttemptError("the sealed dependency-attempt locator did not verify")
        return descriptor
    except BaseException:
        os.close(descriptor)
        raise


def coordinate(root: Path, command: list[str]) -> int:
    root = _root_directory(root)
    if not command:
        raise AttemptError("the dependency-attempt coordinator has no gate command")
    if _read_locator() is not None:
        raise AttemptError("a dependency-attempt authority is already active")
    attempt = secrets.token_hex(16)
    socket_directory = private_socket_directory()
    try:
        return _coordinate_in(root, command, attempt, socket_directory / SOCKET_NAME)
    finally:
        shutil.rmtree(socket_directory, ignore_errors=True)


def _coordinate_in(root: Path, command: list[str], attempt: str, socket_path: Path) -> int:
    ready_read, ready_write = os.pipe2(os.O_CLOEXEC)
    shutdown_read, shutdown_write = os.pipe2(os.O_CLOEXEC)
    try:
        shutdown_read = descriptor_clear_of_the_locator(shutdown_read)
        shutdown_write = descriptor_clear_of_the_locator(shutdown_write)
        server_command = [
            "/usr/bin/python3",
            "-B",
            "-I",
            os.fspath(root / "scripts/dependency_security_attempt.py"),
            "serve",
            "--root",
            os.fspath(root),
            "--attempt",
            attempt,
            "--socket-path",
            os.fspath(socket_path),
            "--coordinator-pid",
            str(os.getpid()),
            "--ready-fd",
            str(ready_write),
            "--shutdown-fd",
            str(shutdown_read),
        ]
        server = subprocess.Popen(
            server_command,
            cwd="/",
            env=_sanitized_environment(),
            pass_fds=(ready_write, shutdown_read),
        )
    except BaseException:
        os.close(ready_read)
        os.close(ready_write)
        os.close(shutdown_read)
        os.close(shutdown_write)
        raise
    os.close(ready_write)
    os.close(shutdown_read)
    selector = selectors.DefaultSelector()
    try:
        selector.register(ready_read, selectors.EVENT_READ)
        events = selector.select(SERVER_START_TIMEOUT_SECONDS)
        ready = os.read(ready_read, 2) if events else b""
    finally:
        selector.close()
        os.close(ready_read)
    if ready != b"1":
        os.close(shutdown_write)
        server.terminate()
        server.wait()
        raise AttemptError("the dependency-attempt authority did not become ready")
    locator = Locator(attempt, os.fspath(socket_path), server.pid)
    try:
        locator_descriptor = descriptor_clear_of_the_locator(_create_locator(locator))
    except BaseException:
        os.close(shutdown_write)
        server.terminate()
        server.wait()
        raise
    command_status = 1
    server_status = 1
    installed = False
    try:
        os.dup2(locator_descriptor, LOCATOR_FD, inheritable=True)
        installed = True
        environment = os.environ.copy()
        environment[ATTEMPT_REQUIRED_ENVIRONMENT] = "1"
        completed = subprocess.run(
            command,
            cwd=root,
            env=environment,
            pass_fds=(LOCATOR_FD,),
            check=False,
        )
        command_status = completed.returncode
    finally:
        if installed:
            try:
                os.close(LOCATOR_FD)
            except OSError:
                pass
        try:
            os.close(locator_descriptor)
        finally:
            try:
                os.close(shutdown_write)
            finally:
                server_status = server.wait()
    if command_status < 0:
        command_status = 128 + -command_status
    if server_status < 0:
        server_status = 128 + -server_status
    if command_status == 0 and server_status != 0:
        return server_status
    return command_status


def _parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(description=__doc__)
    commands = parser.add_subparsers(dest="command", required=True)
    status = commands.add_parser("status")
    status.add_argument("--root", required=True, type=Path)
    check = commands.add_parser("check")
    check.add_argument("--root", required=True, type=Path)
    check.add_argument("--manifest", required=True, type=Path)
    check.add_argument("--cache-directory", type=Path)
    check.add_argument("--required", action="store_true")
    check.add_argument("--accept-known-advisories", action="store_true")
    check.add_argument("--accept-unreadable-audits", action="store_true")
    check.add_argument("--invoked-as")
    coordinate_parser = commands.add_parser("coordinate")
    coordinate_parser.add_argument("--root", required=True, type=Path)
    coordinate_parser.add_argument("arguments", nargs=argparse.REMAINDER)
    serve_parser = commands.add_parser("serve")
    serve_parser.add_argument("--root", required=True, type=Path)
    serve_parser.add_argument("--attempt", required=True)
    serve_parser.add_argument("--socket-path", required=True)
    serve_parser.add_argument("--coordinator-pid", required=True, type=int)
    serve_parser.add_argument("--ready-fd", required=True, type=int)
    serve_parser.add_argument("--shutdown-fd", required=True, type=int)
    return parser


def main() -> int:
    arguments = _parser().parse_args()
    try:
        if arguments.command == "status":
            _root_directory(arguments.root)
            return 0 if attempt_status() else 3
        if arguments.command == "check":
            return check_or_reuse(
                arguments.root,
                arguments.manifest,
                arguments.cache_directory,
                required=arguments.required,
                accept_known_advisories=arguments.accept_known_advisories,
                invoked_as=arguments.invoked_as,
                accept_unreadable_audits=arguments.accept_unreadable_audits,
            )
        if arguments.command == "coordinate":
            command = arguments.arguments
            if command[:1] == ["--"]:
                command = command[1:]
            return coordinate(arguments.root, command)
        if arguments.command == "serve":
            return serve_from_descriptors(
                arguments.root,
                arguments.attempt,
                arguments.socket_path,
                arguments.coordinator_pid,
                arguments.ready_fd,
                arguments.shutdown_fd,
            )
        raise AssertionError(arguments.command)
    except (AttemptError, OSError, subprocess.SubprocessError) as error:
        print(f"Dependency security attempt failed: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
