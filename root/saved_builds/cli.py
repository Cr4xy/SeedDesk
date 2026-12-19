#!/usr/bin/python3 -I
"""Independent saved-build listing and loading CLI for SeedDesk.

Installed by seeddesk-host-install at /usr/lib/seeddesk/seeddesk-saved-build so it
remains usable from another desktop (e.g. Cinnamon) or a bare TTY even when the
active account runtime cannot boot. Single-file stdlib-only with all imports at
top level so replacing seeddesk-host-install mid-load cannot cause lazy-import
skew.
"""
from __future__ import annotations

import argparse
from contextlib import contextmanager
import errno
import fcntl
import hashlib
import json
import os
from pathlib import Path
import pwd
import re
import signal
import socket
import stat
import struct
import subprocess
import sys
import time

ACTIVATE_PATH = "/usr/lib/seeddesk/root-state-activate"
ROOT_STATES = "/var/lib/seeddesk/root-states"
CURRENT_ROOT_STATE_ID = "/var/lib/seeddesk/current-root-state-id"
LOGIN_SESSION_RECORD = "/run/seeddesk/login-session"
SPAWNER_RUNNING_RECORD = "/run/seeddesk/running-v1"
PKEXEC_PATH = "/usr/bin/pkexec"
SYSTEMCTL_PATH = "/usr/bin/systemctl"
RUNTIME_RELATIVE = Path(".local/share/seeddesk/runtime")
INSTALLATIONS_DIR_NAME = "installations"
INSTALLATIONS_LOCK_NAME = "installations.lock"
LOAD_LOCK_NAME = ".load.lock"
INSTALL_LOCK_NAME = "install.lock"
SAVED_BUILD_META_NAME = ".saved-build-meta.json"
ARTIFACT_NONCE_NAME = ".installation-nonce-v1"
LOADED_BUILD_NAME = "loaded-build.json"
SUPPRESS_READY_NAME = "suppress-ready-record.json"
LOGIN_NOTICE_NAME = "login-build-notice-v1"
SPLIT_BRAIN_PREFIX = "SeedDesk root state changed while switching saved builds:"

HEX64 = re.compile(r"[0-9a-f]{64}\Z")
HEX32 = re.compile(r"[0-9a-f]{32}\Z")
MAX_METADATA_BYTES = 128 * 1024
SUPERVISOR_SOCKET_NAME = "session-supervisor-v1"
SUPERVISOR_STATE_OPCODE = 1
SUPERVISOR_LOGIN_CONTRACT_OPCODE = 4
SUPERVISOR_STATE_STRUCT = struct.Struct("<BQIBIQ")
SUPERVISOR_CONTRACT_STRUCT = struct.Struct("<BI")
SUPERVISOR_TIMEOUT_SECONDS = 2.0
WORKER_UNIT = "seeddesk-load-saved-build.service"
WORKER_WAIT_SECONDS = 75.0
EXCLUDED_ARTIFACT_TOP_LEVEL = frozenset({
    ".installation-nonce-v1",
    ".rollback-predecessor",
    ".saved-build-meta.json",
    "active-applications",
    "generation-snapshots",
})
EXPECTED_LIVE_RESTART_SIGNALS = frozenset({-signal.SIGTERM, -signal.SIGHUP, -signal.SIGKILL})
SANITIZED_ENV_BASE = {"PATH": "/usr/bin:/bin", "LC_ALL": "C"}


class SavedBuildCliError(ValueError):
    """Actionable user-facing failure in seeddesk-saved-build."""


def _unique_object(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError("duplicate JSON field")
        result[key] = value
    return result


def resolve_account_runtime(*, uid: int | None = None, home: Path | None = None) -> tuple[int, Path, Path]:
    resolved_uid = os.geteuid() if uid is None else uid
    if resolved_uid <= 0:
        raise SavedBuildCliError("Run seeddesk-saved-build as your desktop account, not as root.")
    if home is None:
        try:
            entry = pwd.getpwuid(resolved_uid)
        except KeyError as error:
            raise SavedBuildCliError(f"Desktop account UID {resolved_uid} was not found in NSS.") from error
        resolved_home = Path(entry.pw_dir)
    else:
        resolved_home = Path(home)
    if not resolved_home.is_absolute() or resolved_home == Path("/") or ".." in resolved_home.parts:
        raise SavedBuildCliError("Invalid desktop account home directory.")
    for ancestor in [*reversed(resolved_home.parents), resolved_home]:
        info = ancestor.lstat()
        if not stat.S_ISDIR(info.st_mode):
            raise SavedBuildCliError("Account home ancestry must contain only real directories.")
    home_info = resolved_home.lstat()
    if home_info.st_uid != resolved_uid or (home_info.st_mode & 0o300) != 0o300:
        raise SavedBuildCliError("Account home directory is not owned and writable by this account.")
    return resolved_uid, resolved_home, resolved_home / RUNTIME_RELATIVE


def _open_protected_dir(path: Path, *, owner: int, anchor: Path = Path("/"), strict_mode_mask: int = 0o022) -> int:
    if not path.is_absolute() or ".." in path.parts or not path.is_relative_to(anchor):
        raise ValueError(f"unsafe directory path: {path}")
    flags = os.O_PATH | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC
    fd = os.open(anchor, flags)
    try:
        info = os.fstat(fd)
        if not stat.S_ISDIR(info.st_mode) or info.st_uid != owner or info.st_mode & strict_mode_mask:
            raise ValueError(f"unprotected anchor directory: {anchor}")
        for component in path.relative_to(anchor).parts:
            child = os.open(component, flags, dir_fd=fd)
            os.close(fd)
            fd = child
            info = os.fstat(fd)
            if not stat.S_ISDIR(info.st_mode) or info.st_uid != owner or info.st_mode & strict_mode_mask:
                raise ValueError(f"unprotected directory: {path}")
        return fd
    except BaseException:
        os.close(fd)
        raise


def _read_protected_root_record(
    path: Path,
    *,
    max_bytes: int,
    host: Path = Path("/"),
    root_owner: int = 0,
    exact_mode: int | None = None,
) -> bytes | None:
    target = host / str(path).lstrip("/")
    try:
        parent = _open_protected_dir(target.parent, owner=root_owner, anchor=host)
    except FileNotFoundError:
        return None
    try:
        fd = os.open(target.name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC, dir_fd=parent)
    except FileNotFoundError:
        return None
    finally:
        os.close(parent)
    with os.fdopen(fd, "rb") as source:
        info = os.fstat(source.fileno())
        if (
            not stat.S_ISREG(info.st_mode)
            or info.st_uid != root_owner
            or info.st_nlink != 1
            or info.st_mode & 0o022
            or (exact_mode is not None and stat.S_IMODE(info.st_mode) != exact_mode)
            or info.st_size > max_bytes
        ):
            raise ValueError(f"untrusted root record: {path}")
        data = source.read(max_bytes + 1)
    if len(data) > max_bytes:
        raise ValueError(f"oversized root record: {path}")
    return data


def read_current_root_state(*, host: Path = Path("/"), root_owner: int = 0) -> tuple[str, str]:
    """Return ('absent',''), ('pending',''), ('valid',hex64), or ('unverified', reason)."""
    try:
        raw = _read_protected_root_record(
            Path(CURRENT_ROOT_STATE_ID), max_bytes=128, host=host, root_owner=root_owner, exact_mode=0o644
        )
    except (OSError, ValueError) as error:
        return ("unverified", str(error))
    if raw is None:
        return ("absent", "")
    if raw == b"pending\n":
        return ("pending", "")
    if len(raw) == 65 and raw.endswith(b"\n"):
        try:
            text = raw[:64].decode("ascii")
        except UnicodeDecodeError:
            return ("unverified", "non-ASCII current-root-state-id")
        if HEX64.fullmatch(text) is not None:
            return ("valid", text)
    return ("unverified", "malformed current-root-state-id")


def root_state_archive_exists(root_state_id: str, *, host: Path = Path("/"), root_owner: int = 0) -> bool:
    if HEX64.fullmatch(root_state_id) is None:
        return False
    state_json = Path(ROOT_STATES) / root_state_id / "state.json"
    try:
        return _read_protected_root_record(
            state_json, max_bytes=MAX_METADATA_BYTES, host=host, root_owner=root_owner
        ) is not None
    except (OSError, ValueError):
        return False


def _unified_group(text: str) -> str | None:
    for line in text.splitlines():
        if line.startswith("0::/"):
            return line[3:].strip()
    return None


def _below(path: str, group: str) -> bool:
    return path == group or path.startswith(group + "/")


def _query_supervisor(sock_path: Path, uid: int, expected_group: str, opcode: int, *, host: Path = Path("/")) -> bytes | None:
    try:
        info = os.lstat(sock_path)
    except OSError:
        return None
    if not stat.S_ISSOCK(info.st_mode) or info.st_uid != uid:
        return None
    sock = socket.socket(socket.AF_UNIX, socket.SOCK_STREAM)
    try:
        sock.settimeout(SUPERVISOR_TIMEOUT_SECONDS)
        sock.connect(os.fspath(sock_path))
        peer_pid, peer_uid, _ = struct.unpack("iII", sock.getsockopt(socket.SOL_SOCKET, socket.SO_PEERCRED, 12))
        if peer_uid != uid or peer_pid <= 1:
            return None
        peer_cgroup = _unified_group((host / f"proc/{peer_pid}/cgroup").read_text(encoding="ascii", errors="replace"))
        if peer_cgroup != expected_group:
            return None
        sock.sendall(bytes([opcode]))
        reply = bytearray()
        while len(reply) < 8192:
            chunk = sock.recv(4096)
            if not chunk:
                break
            reply.extend(chunk)
        return bytes(reply)
    except OSError:
        return None
    finally:
        sock.close()


def detect_live_session(
    uid: int,
    *,
    host: Path = Path("/"),
    root_owner: int = 0,
    runtime_dir: Path | None = None,
) -> tuple[bool, int | None]:
    """Detect whether this process is inside a live ready SeedDesk login and query its login contract."""
    try:
        scope_raw = _read_protected_root_record(
            Path(LOGIN_SESSION_RECORD), max_bytes=4096, host=host, root_owner=root_owner
        )
    except (OSError, ValueError):
        return (False, None)
    if scope_raw is None:
        return (False, None)
    scope = scope_raw.decode("utf-8", errors="replace").strip()
    pattern = rf"/sys/fs/cgroup/user\.slice/user-{uid}\.slice/session-[A-Za-z0-9]+\.scope"
    if re.fullmatch(pattern, scope) is None:
        return (False, None)
    try:
        scope_fd = os.open(
            host / scope.lstrip("/"),
            os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC,
        )
        os.close(scope_fd)
    except OSError:
        return (False, None)
    scope_rel = scope.removeprefix("/sys/fs/cgroup")
    try:
        self_cgroup = _unified_group((host / "proc/self/cgroup").read_text(encoding="ascii", errors="replace"))
    except OSError:
        return (False, None)
    if self_cgroup is None or not _below(self_cgroup, scope_rel):
        return (False, None)
    try:
        running_raw = _read_protected_root_record(
            Path(SPAWNER_RUNNING_RECORD), max_bytes=1024, host=host, root_owner=root_owner
        )
    except (OSError, ValueError):
        return (False, None)
    if running_raw is None:
        return (False, None)
    fields = running_raw.splitlines()
    if len(fields) != 5 or fields[0] != b"1" or fields[4].decode("ascii", "replace") != scope:
        return (False, None)
    try:
        spawner_pid = int(fields[2])
        expected_ticks = int(fields[3])
        if spawner_pid < 2 or expected_ticks < 1:
            return (False, None)
        proc_stat = (host / f"proc/{spawner_pid}/stat").read_text(encoding="ascii", errors="replace")
        actual_ticks = int(proc_stat.rsplit(") ", 1)[1].split()[19])
        if actual_ticks != expected_ticks:
            return (False, None)
    except (OSError, ValueError, IndexError):
        return (False, None)
    sock_parent = (host / f"run/user/{uid}/seeddesk") if runtime_dir is None else runtime_dir
    sock_path = sock_parent / SUPERVISOR_SOCKET_NAME
    expected_group = scope_rel + "/seeddesk/supervisor"
    state_reply = _query_supervisor(sock_path, uid, expected_group, SUPERVISOR_STATE_OPCODE, host=host)
    if state_reply is None or len(state_reply) != SUPERVISOR_STATE_STRUCT.size:
        return (False, None)
    status_byte, token, _pid, ready, restart_pid, _restart_nonce = SUPERVISOR_STATE_STRUCT.unpack(state_reply)
    if status_byte != 0 or token == 0 or ready != 1 or restart_pid != 0:
        return (False, None)
    contract_reply = _query_supervisor(sock_path, uid, expected_group, SUPERVISOR_LOGIN_CONTRACT_OPCODE, host=host)
    if contract_reply is None or len(contract_reply) != SUPERVISOR_CONTRACT_STRUCT.size:
        return (True, None)
    c_status, version = SUPERVISOR_CONTRACT_STRUCT.unpack(contract_reply)
    if c_status != 0 or version == 0:
        return (True, None)
    return (True, version)


def _read_account_json(path: Path | str, uid: int, *, dir_fd: int | None = None) -> dict | None:
    try:
        fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC, dir_fd=dir_fd)
    except FileNotFoundError:
        return None
    except OSError:
        return None
    with os.fdopen(fd, "rb") as source:
        info = os.fstat(source.fileno())
        if (
            not stat.S_ISREG(info.st_mode)
            or info.st_uid != uid
            or info.st_nlink != 1
            or info.st_mode & 0o077
            or info.st_size > MAX_METADATA_BYTES
        ):
            return None
        raw = source.read(MAX_METADATA_BYTES + 1)
    if len(raw) > MAX_METADATA_BYTES:
        return None
    try:
        document = json.loads(raw, object_pairs_hook=_unique_object)
    except ValueError:
        return None
    return document if isinstance(document, dict) else None


def _validate_saved_build_document(saved_build_id: str, doc: dict | None) -> dict | None:
    if not isinstance(doc, dict):
        return None
    required = {
        "version",
        "saved_build_id",
        "user_runtime_hash",
        "root_state_id",
        "first_ran_at",
        "last_ran_at",
        "build_id",
        "commit_subject",
        "acceptance",
        "spoken_login_contracts",
    }
    if set(doc) != required or type(doc["version"]) is not int or doc["version"] != 1:
        return None
    if doc["saved_build_id"] != saved_build_id or HEX64.fullmatch(saved_build_id) is None:
        return None
    if not isinstance(doc["user_runtime_hash"], str) or HEX64.fullmatch(doc["user_runtime_hash"]) is None:
        return None
    root_id = doc["root_state_id"]
    if not isinstance(root_id, str) or (root_id != "" and HEX64.fullmatch(root_id) is None):
        return None
    expected_saved_build_id = hashlib.sha256(
        b"seeddesk-saved-build-v1\0"
        + doc["user_runtime_hash"].encode("ascii")
        + b"\0"
        + root_id.encode("ascii")
    ).hexdigest()
    if saved_build_id != expected_saved_build_id:
        return None
    for key in ("first_ran_at", "last_ran_at", "build_id"):
        if not isinstance(doc[key], str) or not doc[key]:
            return None
    if not isinstance(doc["commit_subject"], str):
        return None
    if doc["acceptance"] not in ("gated", "ungated", "dirty", "unknown"):
        return None
    contracts = doc["spoken_login_contracts"]
    if (
        not isinstance(contracts, list)
        or not contracts
        or any(type(v) is not int or v <= 0 for v in contracts)
        or contracts != sorted(set(contracts))
    ):
        return None
    return doc


def _read_active_meta(runtime_root: Path, uid: int) -> tuple[str | None, str | None, str | None]:
    meta = _read_account_json(runtime_root / "artifact" / SAVED_BUILD_META_NAME, uid)
    user_hash = None
    if (
        isinstance(meta, dict)
        and type(meta.get("version")) is int
        and meta.get("version") == 1
        and isinstance(meta.get("user_runtime_hash"), str)
    ):
        if HEX64.fullmatch(meta["user_runtime_hash"]) is not None:
            user_hash = meta["user_runtime_hash"]
    loaded = _read_account_json(runtime_root / LOADED_BUILD_NAME, uid)
    loaded_build_id = None
    loaded_root_id = None
    if isinstance(loaded, dict) and type(loaded.get("version")) is int and loaded.get("version") == 1:
        if (
            isinstance(loaded.get("saved_build_id"), str)
            and HEX64.fullmatch(loaded["saved_build_id"]) is not None
            and isinstance(loaded.get("user_runtime_hash"), str)
            and loaded["user_runtime_hash"] == user_hash
            and isinstance(loaded.get("root_state_id"), str)
        ):
            loaded_build_id = loaded["saved_build_id"]
            loaded_root_id = loaded["root_state_id"]
    return user_hash, loaded_build_id, loaded_root_id


def _verify_saved_build_controller(saved_build_dir_fd: int, uid: int) -> bool:
    try:
        artifact_fd = os.open(
            "artifact",
            os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC,
            dir_fd=saved_build_dir_fd,
        )
    except OSError:
        return False
    try:
        a_info = os.fstat(artifact_fd)
        if not stat.S_ISDIR(a_info.st_mode) or a_info.st_uid != uid or a_info.st_mode & 0o077:
            return False
        c_info = os.stat("seeddeskctl", dir_fd=artifact_fd, follow_symlinks=False)
        return (
            stat.S_ISREG(c_info.st_mode)
            and c_info.st_uid == uid
            and c_info.st_nlink == 1
            and bool(c_info.st_mode & 0o100)
            and (c_info.st_mode & 0o022) == 0
        )
    except OSError:
        return False
    finally:
        os.close(artifact_fd)


def _load_valid_saved_builds_unlocked(inst_dir_fd: int | None, uid: int) -> list[dict]:
    if inst_dir_fd is None:
        return []
    saved_builds = []
    for name in sorted(os.listdir(inst_dir_fd)):
        if HEX64.fullmatch(name) is None:
            continue
        try:
            saved_build_fd = os.open(
                name,
                os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC,
                dir_fd=inst_dir_fd,
            )
        except OSError:
            continue
        try:
            e_info = os.fstat(saved_build_fd)
            if not stat.S_ISDIR(e_info.st_mode) or e_info.st_uid != uid or e_info.st_mode & 0o077:
                continue
            doc = _validate_saved_build_document(name, _read_account_json("saved-build.json", uid, dir_fd=saved_build_fd))
            if doc is None:
                continue
            if not _verify_saved_build_controller(saved_build_fd, uid):
                continue
            saved_builds.append(doc)
        finally:
            os.close(saved_build_fd)
    saved_builds.sort(key=lambda item: (item["first_ran_at"], item["saved_build_id"]), reverse=True)
    return saved_builds


def compute_clean_artifact_hash(artifact_dir: Path, uid: int) -> str | None:
    """Canonical seeddesk-user-runtime-v1 hash over active artifact/ for fallback verification."""
    try:
        root_info = artifact_dir.lstat()
        if not stat.S_ISDIR(root_info.st_mode) or root_info.st_uid != uid:
            return None
        files: list[tuple[str, Path]] = []
        for current_root, dirs, filenames in os.walk(artifact_dir, followlinks=False):
            current = Path(current_root)
            rel_dir = current.relative_to(artifact_dir)
            if rel_dir == Path("."):
                dirs[:] = sorted(d for d in dirs if d not in EXCLUDED_ARTIFACT_TOP_LEVEL)
            else:
                dirs.sort()
            for d in list(dirs):
                if (current / d).is_symlink():
                    return None
            for fname in sorted(filenames):
                full = current / fname
                rel = full.relative_to(artifact_dir).as_posix()
                if rel in EXCLUDED_ARTIFACT_TOP_LEVEL or rel == "session/seeddesk-session":
                    continue
                if full.is_symlink():
                    return None
                files.append((rel, full))
        if not files:
            return None
        files.sort(key=lambda item: item[0].encode("utf-8"))
        digest = hashlib.sha256()
        digest.update(b"seeddesk-user-runtime-v1\0")
        for rel, full in files:
            fd = os.open(full, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC)
            with os.fdopen(fd, "rb") as source:
                info = os.fstat(source.fileno())
                if not stat.S_ISREG(info.st_mode) or info.st_uid != uid:
                    return None
                digest.update(rel.encode("utf-8"))
                digest.update(b"\0")
                digest.update(struct.pack("<Q", info.st_size))
                digest.update(b"\x01" if (info.st_mode & 0o111) else b"\x00")
                total = 0
                while block := source.read(65536):
                    total += len(block)
                    digest.update(block)
                if total != info.st_size:
                    return None
        return digest.hexdigest()
    except OSError:
        return None


def _read_active_nonce(runtime_root: Path, uid: int) -> str | None:
    path = runtime_root / "artifact" / ARTIFACT_NONCE_NAME
    try:
        fd = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC)
    except OSError:
        return None
    with os.fdopen(fd, "rb") as source:
        info = os.fstat(source.fileno())
        if not stat.S_ISREG(info.st_mode) or info.st_uid != uid or info.st_size > 128:
            return None
        raw = source.read(129).decode("ascii", errors="replace").strip()
    return raw if HEX32.fullmatch(raw) is not None else None


@contextmanager
def _shared_installations_lock(installations_dir: Path, uid: int):
    if not installations_dir.exists() or installations_dir.is_symlink() or not installations_dir.is_dir():
        yield None
        return
    dir_fd = os.open(installations_dir, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC)
    try:
        info = os.fstat(dir_fd)
        if not stat.S_ISDIR(info.st_mode) or info.st_uid != uid or info.st_mode & 0o077:
            raise SavedBuildCliError("Saved builds directory has unsafe ownership or permissions.")
        try:
            lock_fd = os.open(
                INSTALLATIONS_LOCK_NAME,
                os.O_RDWR | os.O_NOFOLLOW | os.O_CLOEXEC,
                dir_fd=dir_fd,
            )
        except FileNotFoundError:
            lock_fd = os.open(
                INSTALLATIONS_LOCK_NAME,
                os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW | os.O_CLOEXEC,
                0o600,
                dir_fd=dir_fd,
            )
        locked = False
        try:
            l_info = os.fstat(lock_fd)
            if not stat.S_ISREG(l_info.st_mode) or l_info.st_uid != uid or l_info.st_nlink != 1:
                raise SavedBuildCliError("Saved builds lock file is unsafe.")
            if stat.S_IMODE(l_info.st_mode) != 0o600:
                os.fchmod(lock_fd, 0o600)
            fcntl.flock(lock_fd, fcntl.LOCK_SH)
            locked = True
            yield dir_fd
        finally:
            try:
                if locked:
                    fcntl.flock(lock_fd, fcntl.LOCK_UN)
            finally:
                os.close(lock_fd)
    finally:
        os.close(dir_fd)


def list_payload(
    *,
    uid: int | None = None,
    home: Path | None = None,
    host: Path = Path("/"),
    root_owner: int = 0,
    runtime_dir: Path | None = None,
) -> dict:
    resolved_uid, _, runtime_root = resolve_account_runtime(uid=uid, home=home)
    installations_dir = runtime_root / INSTALLATIONS_DIR_NAME
    root_kind, root_value = read_current_root_state(host=host, root_owner=root_owner)
    root_pending = root_kind in ("pending", "unverified")
    root_unverified = root_kind == "unverified"
    in_live_session, running_contract = detect_live_session(
        resolved_uid, host=host, root_owner=root_owner, runtime_dir=runtime_dir
    )
    active_user_hash, loaded_build_id, loaded_root_id = _read_active_meta(runtime_root, resolved_uid)
    with _shared_installations_lock(installations_dir, resolved_uid) as inst_dir_fd:
        raw_saved_builds = _load_valid_saved_builds_unlocked(inst_dir_fd, resolved_uid)
    results = []
    for doc in raw_saved_builds:
        saved_build_root_id = doc["root_state_id"]
        if root_kind == "valid":
            active_root_matches = saved_build_root_id == root_value
        elif root_kind == "absent":
            active_root_matches = saved_build_root_id == ""
        else:
            active_root_matches = False
        is_active = bool(active_user_hash is not None and doc["user_runtime_hash"] == active_user_hash and active_root_matches)
        is_pinned_loaded = bool(
            is_active
            and loaded_build_id == doc["saved_build_id"]
            and loaded_root_id == saved_build_root_id
        )
        if saved_build_root_id == "":
            requires_root_switch = False
            root_state_available = root_kind == "absent"
        else:
            requires_root_switch = root_kind != "valid" or saved_build_root_id != root_value
            root_state_available = (not root_unverified) and root_state_archive_exists(
                saved_build_root_id, host=host, root_owner=root_owner
            )
        live_restart_supported = bool(
            in_live_session
            and running_contract is not None
            and running_contract in doc["spoken_login_contracts"]
        )
        results.append({
            "saved_build_id": doc["saved_build_id"],
            "root_state_id": saved_build_root_id,
            "first_ran_at": doc["first_ran_at"],
            "last_ran_at": doc["last_ran_at"],
            "build_id": doc["build_id"],
            "commit_subject": doc["commit_subject"],
            "acceptance": doc["acceptance"],
            "is_active": is_active,
            "is_pinned_loaded": is_pinned_loaded,
            "requires_root_switch": requires_root_switch,
            "root_state_available": root_state_available,
            "root_state_pending": root_pending,
            "root_state_unverified": root_unverified,
            "in_live_session": in_live_session,
            "live_restart_supported": live_restart_supported,
            "spoken_login_contracts": doc["spoken_login_contracts"],
        })
    return {
        "version": 1,
        "root_state_pending": root_pending,
        "root_state_unverified": root_unverified,
        "in_live_session": in_live_session,
        "saved_builds": results,
    }


def list_saved_builds(
    *,
    uid: int | None = None,
    home: Path | None = None,
    host: Path = Path("/"),
    root_owner: int = 0,
    runtime_dir: Path | None = None,
) -> list[dict]:
    return list_payload(
        uid=uid,
        home=home,
        host=host,
        root_owner=root_owner,
        runtime_dir=runtime_dir,
    )["saved_builds"]


def _pin_target_saved_build(installations_dir: Path, selector: str, uid: int) -> tuple[str, dict, int, int]:
    """Resolve index/ID inside installations.lock (Shared) and pin <saved_build_id>/.load.lock (LOCK_SH)."""
    if not installations_dir.exists() or installations_dir.is_symlink() or not installations_dir.is_dir():
        raise SavedBuildCliError("No saved SeedDesk builds exist yet.")
    with _shared_installations_lock(installations_dir, uid) as inst_dir_fd:
        if inst_dir_fd is None:
            raise SavedBuildCliError("No saved SeedDesk builds exist yet.")
        saved_builds = _load_valid_saved_builds_unlocked(inst_dir_fd, uid)
        if not saved_builds:
            raise SavedBuildCliError("No saved SeedDesk builds exist yet.")
        target_doc = None
        if HEX64.fullmatch(selector) is not None:
            for item in saved_builds:
                if item["saved_build_id"] == selector:
                    target_doc = item
                    break
            if target_doc is None:
                raise SavedBuildCliError(f"Saved build {selector} was not found.")
        elif re.fullmatch(r"[1-9][0-9]?", selector) is not None and int(selector) <= max(10, len(saved_builds)):
            index = int(selector)
            if 1 <= index <= len(saved_builds):
                target_doc = saved_builds[index - 1]
            else:
                raise SavedBuildCliError(f"Saved build index {index} is out of range (1..{len(saved_builds)}).")
        else:
            if not selector or re.fullmatch(r"[0-9a-f]+", selector) is None:
                raise SavedBuildCliError(f"Saved build {selector!r} was not found.")
            matches = [item for item in saved_builds if item["saved_build_id"].startswith(selector)]
            if len(matches) == 1:
                target_doc = matches[0]
            elif len(matches) > 1:
                raise SavedBuildCliError(f"Saved build prefix {selector!r} is ambiguous.")
            else:
                raise SavedBuildCliError(f"Saved build {selector!r} was not found.")
        saved_build_id = target_doc["saved_build_id"]
        saved_build_dir_fd = os.open(saved_build_id, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC, dir_fd=inst_dir_fd)
        try:
            d_info = os.fstat(saved_build_dir_fd)
            if not stat.S_ISDIR(d_info.st_mode) or d_info.st_uid != uid or d_info.st_mode & 0o077:
                raise SavedBuildCliError("Selected saved build directory has unsafe ownership or permissions.")
            try:
                load_lock_fd = os.open(
                    LOAD_LOCK_NAME,
                    os.O_RDWR | os.O_NOFOLLOW | os.O_CLOEXEC,
                    dir_fd=saved_build_dir_fd,
                )
            except FileNotFoundError:
                load_lock_fd = os.open(
                    LOAD_LOCK_NAME,
                    os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW | os.O_CLOEXEC,
                    0o600,
                    dir_fd=saved_build_dir_fd,
                )
            try:
                l_info = os.fstat(load_lock_fd)
                if not stat.S_ISREG(l_info.st_mode) or l_info.st_uid != uid or l_info.st_nlink != 1:
                    raise SavedBuildCliError("Selected saved build .load.lock is unsafe.")
                if stat.S_IMODE(l_info.st_mode) != 0o600:
                    os.fchmod(load_lock_fd, 0o600)
                fcntl.flock(load_lock_fd, fcntl.LOCK_SH)
                # Re-verify directory and lock file inodes match what we locked.
                cur_dir = os.stat(saved_build_id, dir_fd=inst_dir_fd, follow_symlinks=False)
                cur_lock = os.stat(LOAD_LOCK_NAME, dir_fd=saved_build_dir_fd, follow_symlinks=False)
                if (cur_dir.st_dev, cur_dir.st_ino) != (d_info.st_dev, d_info.st_ino) or (
                    cur_lock.st_dev, cur_lock.st_ino
                ) != (l_info.st_dev, l_info.st_ino):
                    raise SavedBuildCliError("Selected saved build changed while pinning; retry.")
                return saved_build_id, target_doc, saved_build_dir_fd, load_lock_fd
            except BaseException:
                try:
                    fcntl.flock(load_lock_fd, fcntl.LOCK_UN)
                except OSError:
                    pass
                os.close(load_lock_fd)
                raise
        except BaseException:
            os.close(saved_build_dir_fd)
            raise


def _recovery_command(previous_root_kind: str, previous_root_id: str) -> str:
    if previous_root_kind == "valid" and HEX64.fullmatch(previous_root_id) is not None:
        return f"sudo {ACTIVATE_PATH} v1 {previous_root_id}"
    return "sudo make run-fast"


def _atomic_write_account_file(parent_dir: Path, filename: str, data: bytes, uid: int) -> None:
    parent_fd = os.open(parent_dir, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC)
    try:
        info = os.fstat(parent_fd)
        if not stat.S_ISDIR(info.st_mode) or info.st_uid != uid:
            raise OSError("unsafe runtime directory")
        staged = "." + filename + "." + os.urandom(12).hex()
        fd = os.open(
            staged,
            os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW | os.O_CLOEXEC,
            0o600,
            dir_fd=parent_fd,
        )
        try:
            with os.fdopen(fd, "wb") as output:  # atomic-write: exempt unpublished create-new inode
                os.fchmod(output.fileno(), 0o600)
                output.write(data)
                output.flush()
                os.fsync(output.fileno())
            os.rename(staged, filename, src_dir_fd=parent_fd, dst_dir_fd=parent_fd)
            os.fsync(parent_fd)
        finally:
            try:
                os.unlink(staged, dir_fd=parent_fd)
            except FileNotFoundError:
                pass
    finally:
        os.close(parent_fd)


def _wait_detached_worker_finished(uid: int) -> None:
    env = {
        **SANITIZED_ENV_BASE,
        "XDG_RUNTIME_DIR": f"/run/user/{uid}",
        "DBUS_SESSION_BUS_ADDRESS": f"unix:path=/run/user/{uid}/bus",
    }
    deadline = time.monotonic() + WORKER_WAIT_SECONDS
    while time.monotonic() < deadline:
        try:
            probe = subprocess.run(
                [SYSTEMCTL_PATH, "--user", "show", "-p", "ActiveState", "--value", WORKER_UNIT],
                stdin=subprocess.DEVNULL,
                capture_output=True,
                text=True,
                env=env,
                cwd="/",
                close_fds=True,
                timeout=5,
                check=False,
            )
            state = probe.stdout.strip()
            if probe.returncode != 0 or state in ("", "inactive", "failed"):
                return
        except (OSError, subprocess.SubprocessError):
            return
        # sleep: exempt bounded fallback wait for detached systemd user worker completion
        time.sleep(0.2)


def _has_matching_suppress_marker(
    rt_dir_fd: int,
    uid: int,
    predecessor_user_hash: str,
    target_root_id: str,
    previous_root_value: str,
) -> bool:
    doc = _read_account_json(SUPPRESS_READY_NAME, uid, dir_fd=rt_dir_fd)
    return (
        isinstance(doc, dict)
        and set(doc) == {"version", "user_runtime_hash", "root_state_id", "previous_root_state_id"}
        and type(doc.get("version")) is int
        and doc.get("version") == 1
        and doc.get("user_runtime_hash") == predecessor_user_hash
        and doc.get("root_state_id") == target_root_id
        and doc.get("previous_root_state_id") == previous_root_value
    )


def _has_matching_split_brain_notice(rt_dir_fd: int, uid: int, recovery_cmd: str) -> bool:
    try:
        fd = os.open(
            LOGIN_NOTICE_NAME,
            os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC,
            dir_fd=rt_dir_fd,
        )
    except OSError:
        return False
    try:
        with os.fdopen(fd, "rb") as source:
            info = os.fstat(source.fileno())
            if (
                not stat.S_ISREG(info.st_mode)
                or info.st_uid != uid
                or info.st_nlink != 1
                or stat.S_IMODE(info.st_mode) != 0o600
                or not 0 < info.st_size <= 4096
            ):
                return False
            raw = source.read(4097)
        if not 0 < len(raw) <= 4096:
            return False
        text = raw.decode("utf-8")
    except (OSError, UnicodeDecodeError):
        return False
    return text.startswith(SPLIT_BRAIN_PREFIX) and recovery_cmd in text


def _write_fallback_recovery_markers(
    runtime_root: Path,
    uid: int,
    *,
    previous_root_kind: str,
    previous_root_id: str,
    target_root_id: str,
    target_user_hash: str,
    predecessor_nonce: str | None,
    predecessor_user_hash: str,
    live_restart_attempted: bool,
    only_if_missing: bool = False,
    host: Path = Path("/"),
    root_owner: int = 0,
) -> bool:
    """Write fallback split-brain recovery markers; return True if swap already reached target_user_hash."""
    if live_restart_attempted:
        _wait_detached_worker_finished(uid)
    try:
        rt_dir_fd = os.open(runtime_root, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC)
    except OSError:
        return False
    try:
        rt_info = os.fstat(rt_dir_fd)
        if not stat.S_ISDIR(rt_info.st_mode) or rt_info.st_uid != uid:
            return False
        try:
            lock_fd = os.open(
                INSTALL_LOCK_NAME,
                os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW | os.O_CLOEXEC,
                0o600,
                dir_fd=rt_dir_fd,
            )
        except OSError:
            return False
        locked = False
        try:
            info = os.fstat(lock_fd)
            if not stat.S_ISREG(info.st_mode) or info.st_uid != uid or info.st_nlink != 1:
                return False
            if stat.S_IMODE(info.st_mode) != 0o600:
                os.fchmod(lock_fd, 0o600)
            fcntl.flock(lock_fd, fcntl.LOCK_EX)
            locked = True
            # Verify active artifact has not switched to target_user_hash.
            # If the predecessor nonce changed (for example, a rollback regenerated it),
            # fall through to verify active_hash before deciding whether to skip.
            nonce_matches = predecessor_nonce is not None and _read_active_nonce(runtime_root, uid) == predecessor_nonce
            if not nonce_matches:
                active_hash, _, _ = _read_active_meta(runtime_root, uid)
                if active_hash is None:
                    active_hash = compute_clean_artifact_hash(runtime_root / "artifact", uid)
                if active_hash == target_user_hash:
                    return True
                if predecessor_user_hash and active_hash is not None and active_hash != predecessor_user_hash:
                    return False
            recovery_cmd = _recovery_command(previous_root_kind, previous_root_id)
            notice = (
                f"{SPLIT_BRAIN_PREFIX} the system package state switched to {target_root_id[:12]}, "
                f"but the user desktop swap did not complete. Run `{recovery_cmd}` to restore consistency."
            )
            live_kind, live_root_id = read_current_root_state(host=host, root_owner=root_owner)
            if (
                live_kind == "valid"
                and live_root_id == target_root_id
                and predecessor_user_hash
                and HEX64.fullmatch(predecessor_user_hash) is not None
                and predecessor_user_hash != target_user_hash
            ):
                prev_value = previous_root_id if previous_root_kind == "valid" else ("pending" if previous_root_kind == "pending" else "")
                if not (
                    only_if_missing
                    and _has_matching_suppress_marker(
                        rt_dir_fd, uid, predecessor_user_hash, target_root_id, prev_value
                    )
                ):
                    marker = {
                        "version": 1,
                        "user_runtime_hash": predecessor_user_hash,
                        "root_state_id": target_root_id,
                        "previous_root_state_id": prev_value,
                    }
                    _atomic_write_account_file(
                        runtime_root,
                        SUPPRESS_READY_NAME,
                        (json.dumps(marker, sort_keys=True, separators=(",", ":")) + "\n").encode("utf-8"),
                        uid,
                    )
            if not (
                only_if_missing
                and _has_matching_split_brain_notice(rt_dir_fd, uid, recovery_cmd)
            ):
                _atomic_write_account_file(runtime_root, LOGIN_NOTICE_NAME, notice.encode("utf-8"), uid)
            return False
        except OSError:
            return False
        finally:
            try:
                if locked:
                    fcntl.flock(lock_fd, fcntl.LOCK_UN)
            except OSError:
                pass
            os.close(lock_fd)
    finally:
        os.close(rt_dir_fd)


def _run_with_deferred_sigint(command: list[str], *, env: dict[str, str]):
    interrupted = {"flag": False}

    def handle_sigint(_sig, _frame):
        interrupted["flag"] = True

    previous = signal.signal(signal.SIGINT, handle_sigint)
    try:
        result = subprocess.run(command, env=env, cwd="/", close_fds=True, check=False)
    finally:
        signal.signal(signal.SIGINT, previous)
    return result, interrupted["flag"]


def load_saved_build(
    selector: str,
    *,
    non_interactive: bool = False,
    uid: int | None = None,
    home: Path | None = None,
    host: Path = Path("/"),
    root_owner: int = 0,
    runtime_dir: Path | None = None,
) -> int:
    resolved_uid, resolved_home, runtime_root = resolve_account_runtime(uid=uid, home=home)
    installations_dir = runtime_root / INSTALLATIONS_DIR_NAME
    saved_build_id, target_doc, saved_build_dir_fd, load_lock_fd = _pin_target_saved_build(installations_dir, selector, resolved_uid)
    try:
        if not _verify_saved_build_controller(saved_build_dir_fd, resolved_uid):
            raise SavedBuildCliError("Saved build controller binary is missing or invalid.")
        controller = installations_dir / saved_build_id / "artifact" / "seeddeskctl"
        root_kind, root_value = read_current_root_state(host=host, root_owner=root_owner)
        if root_kind == "unverified":
            raise SavedBuildCliError(
                "SeedDesk's /var/lib/seeddesk/current-root-state-id is damaged or untrusted. "
                "Inspect it or run sudo make run-fast before loading a saved build."
            )
        target_root_id = target_doc["root_state_id"]
        if target_root_id == "":
            if root_kind != "absent":
                raise SavedBuildCliError(
                    "This pre-feature saved build has no archived root state and cannot be loaded "
                    "onto a host with an active or pending root state."
                )
        else:
            if not root_state_archive_exists(target_root_id, host=host, root_owner=root_owner):
                raise SavedBuildCliError(
                    f"Required archived root state {target_root_id[:12]} is not available under {ROOT_STATES}."
                )

        # Step 2: run all user-space pre-checks before touching root.
        child_env = {
            **SANITIZED_ENV_BASE,
            "HOME": os.fspath(resolved_home),
            "XDG_RUNTIME_DIR": os.fspath(runtime_dir.parent) if runtime_dir is not None else f"/run/user/{resolved_uid}",
        }
        try:
            verify = subprocess.run(
                [os.fspath(controller), "--saved-build-controller-v1", "verify-saved-build", "--saved-build", saved_build_id],
                stdin=subprocess.DEVNULL,
                capture_output=True,
                text=True,
                env=child_env,
                cwd="/",
                close_fds=True,
                timeout=120,
                check=False,
            )
        except subprocess.SubprocessError as error:
            raise SavedBuildCliError(f"Saved build verification failed: {error}") from error
        if verify.returncode != 0:
            detail = (verify.stderr or verify.stdout).strip() or "saved build verification failed"
            raise SavedBuildCliError(detail)
        try:
            summary = json.loads(verify.stdout.splitlines()[-1])
        except (ValueError, IndexError) as error:
            raise SavedBuildCliError("Saved build controller returned malformed verification output.") from error
        if not isinstance(summary, dict):
            raise SavedBuildCliError("Saved build controller returned non-object verification output.")
        predecessor_nonce = summary.get("predecessor_artifact_nonce")
        if not isinstance(predecessor_nonce, str) or HEX32.fullmatch(predecessor_nonce) is None:
            predecessor_nonce = None
        predecessor_user_hash = summary.get("predecessor_user_runtime_hash")
        if not isinstance(predecessor_user_hash, str):
            predecessor_user_hash = ""

        # Step 3: re-read current root state and switch root if needed.
        prev_kind, prev_root_id = read_current_root_state(host=host, root_owner=root_owner)
        if prev_kind == "unverified":
            raise SavedBuildCliError(
                "SeedDesk's /var/lib/seeddesk/current-root-state-id became damaged or untrusted; "
                "run sudo make run-fast."
            )
        if target_root_id == "" and prev_kind != "absent":
            raise SavedBuildCliError(
                "This pre-feature saved build has no archived root state and cannot be loaded "
                "onto a host with an active or pending root state."
            )
        root_switched = False
        if target_root_id and (prev_kind != "valid" or target_root_id != prev_root_id):
            if not root_state_archive_exists(target_root_id, host=host, root_owner=root_owner):
                raise SavedBuildCliError(f"Archived root state {target_root_id[:12]} is no longer available.")
            pkexec_cmd = [PKEXEC_PATH]
            if non_interactive or not sys.stdin.isatty():
                pkexec_cmd.append("--disable-internal-agent")
            pkexec_cmd.extend([ACTIVATE_PATH, "v1", target_root_id])
            pkexec_env = dict(os.environ)
            pkexec_env["PATH"] = "/usr/bin:/bin"
            try:
                auth, auth_interrupted = _run_with_deferred_sigint(pkexec_cmd, env=pkexec_env)
                auth_rc = auth.returncode
            except OSError as error:
                print(
                    f"Could not launch {PKEXEC_PATH}: {error}\n"
                    f"From a terminal or TTY, run:\n"
                    f"  sudo {ACTIVATE_PATH} v1 {target_root_id}\n"
                    f"  /usr/lib/seeddesk/seeddesk-saved-build load {saved_build_id}",
                    file=sys.stderr,
                )
                return 1
            if auth_rc != 0 or auth_interrupted:
                after_kind, after_id = read_current_root_state(host=host, root_owner=root_owner)
                if after_kind == "valid" and after_id == target_root_id:
                    recovery = _recovery_command(prev_kind, prev_root_id)
                    _write_fallback_recovery_markers(
                        runtime_root,
                        resolved_uid,
                        previous_root_kind=prev_kind,
                        previous_root_id=prev_root_id,
                        target_root_id=target_root_id,
                        target_user_hash=target_doc["user_runtime_hash"],
                        predecessor_nonce=predecessor_nonce,
                        predecessor_user_hash=predecessor_user_hash,
                        live_restart_attempted=False,
                        host=host,
                        root_owner=root_owner,
                    )
                    print(
                        "SeedDesk switched the host root state, but loading the saved build stopped before "
                        "the user-space swap.\n"
                        f"To finish switching to this saved_build, run:\n"
                        f"  /usr/lib/seeddesk/seeddesk-saved-build load {saved_build_id}\n"
                        f"Or to restore the previous host root state, run:\n"
                        f"  {recovery}",
                        file=sys.stderr,
                    )
                elif after_kind == "unverified":
                    print(
                        "SeedDesk's /var/lib/seeddesk/current-root-state-id is damaged or untrusted; "
                        "user-space installation was not modified.\n"
                        "Inspect it or repair the host root state with:\n"
                        "  sudo make run-fast",
                        file=sys.stderr,
                    )
                elif auth_rc in (126, 127) and after_kind != "pending":
                    print(
                        "Root-state authorization did not complete; user-space installation was not modified.\n"
                        f"From a terminal or TTY, run:\n"
                        f"  sudo {ACTIVATE_PATH} v1 {target_root_id}\n"
                        f"  /usr/lib/seeddesk/seeddesk-saved-build load {saved_build_id}",
                        file=sys.stderr,
                    )
                elif after_kind == "pending":
                    print(
                        "Root-state activation stopped mid-change; user-space installation was not modified.\n"
                        f"To finish or recover from a terminal or TTY, run:\n"
                        f"  sudo {ACTIVATE_PATH} v1 {target_root_id}\n"
                        "or repair the current host root state with:\n"
                        "  sudo make run-fast",
                        file=sys.stderr,
                    )
                else:
                    print(
                        "Root-state activation failed; user-space installation was not modified.\n"
                        f"You can retry from a terminal or TTY with:\n"
                        f"  sudo {ACTIVATE_PATH} v1 {target_root_id}\n"
                        f"  /usr/lib/seeddesk/seeddesk-saved-build load {saved_build_id}",
                        file=sys.stderr,
                    )
                return 130 if auth_interrupted else (auth_rc if auth_rc > 0 else 1)
            root_switched = True

        # Step 4: delegate user-space swap to target saved build's frozen controller.
        in_live_session, running_contract = detect_live_session(
            resolved_uid, host=host, root_owner=root_owner, runtime_dir=runtime_dir
        )
        live_restart_expected = bool(
            in_live_session
            and running_contract is not None
            and running_contract in target_doc["spoken_login_contracts"]
        )
        prev_arg = prev_root_id if prev_kind == "valid" else ("pending" if prev_kind == "pending" else "")
        load_cmd = [
            os.fspath(controller),
            "--saved-build-controller-v1",
            "load-saved-build",
            "--saved-build",
            saved_build_id,
            "--previous-root-state-id",
            prev_arg,
            "--expected-root-state-id",
            target_root_id,
        ]
        try:
            result, sigint_seen = _run_with_deferred_sigint(load_cmd, env=child_env)
            returncode = result.returncode
            spawn_failed = False
        except OSError as error:
            print(f"seeddesk-saved-build: could not start saved build controller: {error}", file=sys.stderr)
            returncode = 1
            sigint_seen = False
            spawn_failed = True

        if returncode == 0:
            return 0
        if live_restart_expected and returncode in EXPECTED_LIVE_RESTART_SIGNALS and not spawn_failed:
            return 0

        if root_switched:
            recovery = _recovery_command(prev_kind, prev_root_id)
            switched_to_target = _write_fallback_recovery_markers(
                runtime_root,
                resolved_uid,
                previous_root_kind=prev_kind,
                previous_root_id=prev_root_id,
                target_root_id=target_root_id,
                target_user_hash=target_doc["user_runtime_hash"],
                predecessor_nonce=predecessor_nonce,
                predecessor_user_hash=predecessor_user_hash,
                live_restart_attempted=live_restart_expected,
                only_if_missing=not (spawn_failed or returncode < 0 or sigint_seen),
                host=host,
                root_owner=root_owner,
            )
            if switched_to_target:
                print(
                    "SeedDesk completed switching to the selected saved build.",
                    file=sys.stderr,
                )
                return 0
            print(
                "SeedDesk switched the host root state, but the user-space saved build swap did not finish.\n"
                f"To restore consistency, run:\n  {recovery}",
                file=sys.stderr,
            )
        return 130 if sigint_seen else (returncode if returncode > 0 else 1)
    finally:
        try:
            fcntl.flock(load_lock_fd, fcntl.LOCK_UN)
        except OSError:
            pass
        os.close(load_lock_fd)
        os.close(saved_build_dir_fd)


def format_list_text(saved_builds: list[dict]) -> str:
    if not saved_builds:
        return "No saved SeedDesk builds found."
    lines = []
    for index, item in enumerate(saved_builds, 1):
        tags = []
        if item["is_active"]:
            tags.append("active")
        if item["is_pinned_loaded"]:
            tags.append("loaded")
        tags.append(item["acceptance"])
        if item["requires_root_switch"]:
            tags.append("root-switch")
        if not item["root_state_available"]:
            tags.append("root-unavailable")
        tag_str = ", ".join(tags)
        subject = f"  {item['commit_subject']}" if item["commit_subject"] else ""
        lines.append(
            f"{index:2d}. {item['saved_build_id'][:12]}  first={item['first_ran_at']}  last={item['last_ran_at']}  "
            f"build={item['build_id'][:12]}  [{tag_str}]{subject}"
        )
    return "\n".join(lines)


def main(argv: list[str] | None = None) -> int:
    parser = argparse.ArgumentParser(prog="seeddesk-saved-build", description=__doc__)
    subparsers = parser.add_subparsers(dest="command", required=True)
    list_parser = subparsers.add_parser("list", help="List saved SeedDesk builds")
    list_parser.add_argument("--json", action="store_true", help="Emit machine-readable JSON")
    load_parser = subparsers.add_parser("load", help="Load a saved SeedDesk build")
    load_parser.add_argument("target", help="1-based saved build index, full saved_build_id, or unambiguous prefix")
    load_parser.add_argument(
        "--non-interactive",
        action="store_true",
        help="Pass --disable-internal-agent to pkexec (for Settings UI or non-TTY callers)",
    )
    arguments = parser.parse_args(argv)
    try:
        if arguments.command == "list":
            payload = list_payload()
            if arguments.json:
                print(json.dumps(payload, separators=(",", ":")))
            else:
                print(format_list_text(payload["saved_builds"]))
            return 0
        return load_saved_build(arguments.target, non_interactive=arguments.non_interactive)
    except (SavedBuildCliError, ValueError, OSError, subprocess.SubprocessError) as error:
        print(f"seeddesk-saved-build: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
