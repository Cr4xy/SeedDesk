"""Root-owned archive of verified host claim packages and maintenance binaries.

This module runs inside the isolated root setup kit (root/setup/sources.json).
It carries its own fixed path constants and never imports account-side helpers.
"""
from __future__ import annotations

from dataclasses import dataclass
from datetime import datetime, timezone
import errno
import fcntl
import fnmatch
import hashlib
import json
import lzma
import os
from pathlib import Path
import re
import shutil
import stat
import subprocess
import sys
import tarfile

import artifact_transfer
import lock_context
import package_transactions
import publication

ROOT_STATES = Path("/var/lib/seeddesk/root-states")
CURRENT_ROOT_STATE_ID = Path("/var/lib/seeddesk/current-root-state-id")
HEARTBEATS_DIR = Path("/var/lib/seeddesk/root-state-heartbeats")
HEARTBEATS_LOCK = HEARTBEATS_DIR / "heartbeats.lock"
HEARTBEATS_FILE = HEARTBEATS_DIR / "heartbeats-v1.json"
MAINTENANCE_ROOT = Path("/var/lib/seeddesk/maintenance/seeddeskctl")
MAINTENANCE_ACCOUNT = Path("/var/lib/seeddesk/maintenance/seeddeskctl-account")

MAX_CONFIRMED_ROOT_STATES = 10
MAX_ARCHIVE_BYTES = 512 * 1024 * 1024
MAX_MAINTENANCE_BYTES = 128 * 1024 * 1024
MAX_METADATA_BYTES = 128 * 1024
MAX_HEARTBEAT_STATES = 64
PROBE_TIMEOUT_SECONDS = 60
RPM_EVR_FORMAT = "%|EPOCH?{%{EPOCH}:}:{}|%{VERSION}-%{RELEASE}\n"
HEX64 = re.compile(r"[0-9a-f]{64}\Z")
INCOMING_NAME = re.compile(r"\.incoming-([0-9]+)-([0-9]+)-([0-9a-f]+)\Z")
SANITIZED_ENV = {"PATH": "/usr/bin:/bin", "LC_ALL": "C"}


@dataclass(frozen=True)
class MutationState:
    previous_id: str | None
    wrote_pending: bool
    withdrew_to_absent: bool


@dataclass(frozen=True)
class StagedCandidate:
    staging_dir: Path
    root_state_id: str
    wrote_pending: bool
    state: dict


def _host_path(host: Path, absolute: Path) -> Path:
    return host / str(absolute).lstrip("/")


def _run_probe(cmd: list[str]) -> subprocess.CompletedProcess[str]:
    return subprocess.run(
        cmd,
        stdin=subprocess.DEVNULL,
        capture_output=True,
        text=True,
        env=SANITIZED_ENV,
        cwd="/",
        close_fds=True,
        timeout=PROBE_TIMEOUT_SECONDS,
        check=False,
    )


def _write_current_state_id(payload: bytes, *, host: Path = Path("/"), owner: int = 0) -> None:
    current_path = _host_path(host, CURRENT_ROOT_STATE_ID)
    parent = publication.directory(current_path.parent, mode=0o711, owner=owner, anchor=host)
    os.close(parent)
    publication.write(current_path, payload, 0o644, owner=owner, anchor=host)


def _read_json_at(
    dir_fd: int,
    name: str,
    *,
    owner: int = 0,
    private: bool = False,
    max_bytes: int = MAX_METADATA_BYTES,
    label: str = "metadata",
) -> object:
    fd = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC, dir_fd=dir_fd)
    with os.fdopen(fd, "rb") as source:
        info = os.fstat(source.fileno())
        mode_mask = 0o077 if private else 0o022
        if (
            not stat.S_ISREG(info.st_mode)
            or info.st_uid != owner
            or info.st_nlink != 1
            or info.st_mode & mode_mask
            or info.st_size > max_bytes
            or (not private and info.st_size <= 0)
        ):
            raise ValueError(f"unsafe {label} metadata")
        raw = source.read(max_bytes + 1)
    if len(raw) > max_bytes:
        raise ValueError(f"oversized {label}")
    return json.loads(raw, object_pairs_hook=lambda pairs: artifact_transfer.unique_object(pairs, label="JSON field"))


def _self_start_ticks() -> int:
    text = Path("/proc/self/stat").read_text(encoding="ascii")
    return int(text.rsplit(") ", 1)[1].split()[19])


def _process_alive(pid: int, expected_ticks: int, *, owner: int = 0) -> bool:
    if pid < 2 or expected_ticks < 1:
        return False
    try:
        proc_fd = os.open(f"/proc/{pid}", os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC)
    except OSError:
        return False
    try:
        info = os.fstat(proc_fd)
        if not stat.S_ISDIR(info.st_mode) or info.st_uid != owner:
            return False
        stat_fd = os.open("stat", os.O_RDONLY | os.O_NOFOLLOW | os.O_CLOEXEC, dir_fd=proc_fd)
        with os.fdopen(stat_fd, "rb") as source:
            raw = source.read(4096)
    except OSError:
        return False
    finally:
        os.close(proc_fd)
    _, separator, tail = raw.rpartition(b") ")
    if not separator:
        return False
    fields = tail.split()
    if len(fields) <= 19 or fields[0] in (b"Z", b"X", b"x"):
        return False
    try:
        return int(fields[19]) == expected_ticks
    except ValueError:
        return False


def read_current_state_id(*, host: Path = Path("/"), owner: int = 0) -> tuple[str, str | None]:
    """Read /var/lib/seeddesk/current-root-state-id into a 4-state tuple."""
    path = _host_path(host, CURRENT_ROOT_STATE_ID)
    try:
        parent = publication.directory(path.parent, owner=owner, anchor=host, create=False)
    except FileNotFoundError:
        return ("absent", None)
    except (OSError, ValueError) as error:
        return ("unverified", str(error))
    try:
        fd = os.open(
            path.name,
            os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC,
            dir_fd=parent,
        )
    except FileNotFoundError:
        return ("absent", None)
    except OSError as error:
        return ("unverified", str(error))
    finally:
        os.close(parent)
    try:
        with os.fdopen(fd, "rb") as source:
            info = os.fstat(source.fileno())
            if (
                not stat.S_ISREG(info.st_mode)
                or info.st_uid != owner
                or info.st_nlink != 1
                or stat.S_IMODE(info.st_mode) != 0o644
                or info.st_size > 128
            ):
                return ("unverified", "unsafe current-root-state-id metadata")
            raw = source.read(129)
    except OSError as error:
        return ("unverified", str(error))
    if raw == b"pending\n":
        return ("pending", None)
    if len(raw) == 65 and raw.endswith(b"\n"):
        try:
            text = raw[:64].decode("ascii")
        except UnicodeDecodeError:
            return ("unverified", "non-ASCII current-root-state-id")
        if HEX64.fullmatch(text) is not None:
            return ("valid", text)
    return ("unverified", "malformed current-root-state-id")


def _stream_verified_file(
    source_path: Path,
    *,
    max_bytes: int,
    owner: int = 0,
    anchor: Path = Path("/"),
    executable: bool = False,
    dest: tuple[int, str, int] | None = None,
) -> tuple[str, int]:
    parent = publication.directory(source_path.parent, owner=owner, anchor=anchor, create=False)
    try:
        src_fd = os.open(
            source_path.name,
            os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC,
            dir_fd=parent,
        )
    finally:
        os.close(parent)
    with os.fdopen(src_fd, "rb") as source:
        info = os.fstat(source.fileno())
        if (
            not stat.S_ISREG(info.st_mode)
            or info.st_uid != owner
            or info.st_nlink != 1
            or info.st_mode & 0o022
            or not 0 < info.st_size <= max_bytes
            or (executable and not (info.st_mode & 0o111))
        ):
            raise ValueError(f"unsafe root-state file: {source_path}")
        digest = hashlib.sha256()
        total = 0
        if dest is None:
            while block := source.read(65536):
                total += len(block)
                if total > max_bytes:
                    raise ValueError(f"root-state file exceeds bound: {source_path}")
                digest.update(block)
            if total != info.st_size:
                raise ValueError(f"root-state file changed while hashing: {source_path}")
            return digest.hexdigest(), total
        dest_dir_fd, dest_name, mode = dest
        dst_fd = os.open(
            dest_name,
            os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW | os.O_CLOEXEC,
            0o600,
            dir_fd=dest_dir_fd,
        )
        with os.fdopen(dst_fd, "wb") as target:  # atomic-write: exempt unpublished create-new inode
            if owner == 0:
                os.fchown(target.fileno(), 0, 0)
            while block := source.read(65536):
                total += len(block)
                if total > max_bytes:
                    raise ValueError(f"source file grew past bound: {source_path}")
                digest.update(block)
                target.write(block)
            if total != info.st_size:
                raise ValueError(f"source file changed while staging: {source_path}")
            target.flush()
            os.fchmod(target.fileno(), mode)
            os.fsync(target.fileno())
        return digest.hexdigest(), total


def file_digest_and_size(
    path: Path,
    *,
    max_bytes: int,
    owner: int = 0,
    anchor: Path = Path("/"),
    executable: bool = False,
) -> tuple[str, int]:
    return _stream_verified_file(path, max_bytes=max_bytes, owner=owner, anchor=anchor, executable=executable)


def compute_root_state_id(
    backend: str,
    archives: dict[str, dict[str, object]],
    maintenance: dict[str, dict[str, object]],
) -> str:
    canonical = json.dumps(
        {"backend": backend, "archives": archives, "maintenance": maintenance},
        sort_keys=True,
        separators=(",", ":"),
        ensure_ascii=True,
    ).encode("ascii")
    return hashlib.sha256(b"seeddesk-root-state-v1\0" + canonical).hexdigest()


def archive_version(backend: str, archive: Path) -> str:
    """Extract exact package version directly from a staged archive's metadata."""
    native = package_transactions.BACKENDS[backend]
    if backend == "dpkg":
        result = _run_probe(["/usr/bin/dpkg-deb", "--field", os.fspath(archive), "Version"])
        if result.returncode != 0:
            raise ValueError(f"dpkg-deb could not read archive version: {result.stderr.strip()}")
        version = result.stdout.strip()
    elif backend == "pacman":
        try:
            pkginfo = artifact_transfer.read_pacman_pkginfo(archive, max_bytes=65536)
        except (tarfile.TarError, lzma.LZMAError, EOFError) as error:
            raise ValueError(f"corrupt pacman archive {archive.name}: {error}") from error
        versions = [line.removeprefix("pkgver = ") for line in pkginfo.splitlines() if line.startswith("pkgver = ")]
        if len(versions) != 1:
            raise ValueError("pacman archive has ambiguous or missing pkgver")
        version = versions[0].strip()
    elif backend == "dnf":
        result = _run_probe(["/usr/bin/rpm", "-qp", f"--queryformat={RPM_EVR_FORMAT}", os.fspath(archive)])
        if result.returncode != 0:
            raise ValueError(f"rpm could not read archive version: {result.stderr.strip()}")
        version = result.stdout.strip()
    else:
        raise ValueError(f"unsupported backend: {backend}")
    if not version or not native.valid_version(version):
        raise ValueError(f"invalid archive version for {archive.name}: {version!r}")
    return version


def live_claim_version(backend: str, claim: str) -> str | None:
    """Query the host package manager for one claim's currently installed version."""
    native = package_transactions.BACKENDS[backend]
    if backend == "dpkg":
        result = _run_probe(["/usr/bin/dpkg-query", "-W", "-f=${db:Status-Abbrev}\t${Version}\n", claim])
        if result.returncode != 0:
            if "no packages found matching" in (result.stderr or "").lower():
                return None
            raise ValueError(f"dpkg-query failed for {claim}: {result.stderr.strip()}")
        lines = [line for line in result.stdout.splitlines() if line]
        if len(lines) != 1:
            raise ValueError(f"dpkg-query returned unexpected rows for {claim}")
        status, sep, version = lines[0].partition("\t")
        if not sep or len(status) != 3:
            raise ValueError(f"dpkg-query returned malformed status for {claim}")
        if status[1:] != "i ":
            return None
        if not native.valid_version(version):
            raise ValueError(f"dpkg-query returned invalid version for {claim}")
        return version
    if backend == "pacman":
        result = native.probe([native.query_tool, "-Q", "--", claim], absent_ok=True)
        found = native.query_result(result, [claim], False)
        return found.get(claim)
    if backend == "dnf":
        result = _run_probe(["/usr/bin/rpm", "-q", f"--queryformat={RPM_EVR_FORMAT}", claim])
        if result.returncode == 1 and result.stdout.strip() == f"package {claim} is not installed" and not result.stderr.strip():
            return None
        if result.returncode != 0:
            raise ValueError(f"rpm could not query {claim}: {result.stderr.strip()}")
        lines = [line for line in result.stdout.splitlines() if line]
        if len(lines) != 1 or not native.valid_version(lines[0]):
            raise ValueError(f"rpm returned invalid version for {claim}")
        return lines[0]
    raise ValueError(f"unsupported backend: {backend}")


def _dnf_hold_patterns(versionlock: str, main_config: str) -> list[str]:
    patterns: list[str] = []
    for line in versionlock.splitlines():
        if line.startswith("Package name: "):
            pattern = line.removeprefix("Package name: ").split(" # ")[0].strip()
            if not pattern or any(ch.isspace() for ch in pattern):
                raise ValueError("dnf returned an unrecognized versionlock entry")
            patterns.append(pattern)
    for line in main_config.splitlines():
        key, sep, value = line.partition("=")
        if sep and key.strip() in ("excludepkgs", "exclude"):
            patterns.extend(token for token in re.split(r"[,\s]+", value) if token)
    return patterns


def is_claim_held(backend: str, claim: str) -> bool:
    """Detect native package holds across dpkg, pacman, and dnf."""
    if backend == "dpkg":
        result = _run_probe(["/usr/bin/dpkg-query", "-W", "-f=${db:Status-Want}\t${db:Status-Status}\n", claim])
        if result.returncode != 0:
            if "no packages found matching" in (result.stderr or "").lower():
                return False
            raise ValueError(f"dpkg-query hold check failed for {claim}: {result.stderr.strip()}")
        want, sep, status = result.stdout.strip().partition("\t")
        if not sep:
            raise ValueError(f"dpkg-query hold check returned malformed output for {claim}")
        return want == "hold" and status not in ("not-installed", "config-files")
    if backend == "pacman":
        return bool(package_transactions.BACKENDS["pacman"].ignored_packages([claim], include_hold=True))
    if backend == "dnf":
        vlock = _run_probe(["/usr/bin/dnf", "--quiet", "versionlock", "list"])
        if vlock.returncode != 0:
            raise ValueError(f"dnf versionlock list failed: {vlock.stderr.strip()}")
        dump = _run_probe(["/usr/bin/dnf", "--dump-main-config"])
        if dump.returncode != 0:
            raise ValueError(f"dnf --dump-main-config failed: {dump.stderr.strip()}")
        patterns = _dnf_hold_patterns(vlock.stdout, dump.stdout)
        return any(fnmatch.fnmatchcase(claim, pattern) for pattern in patterns)
    raise ValueError(f"unsupported backend: {backend}")


def _verify_state_files(
    state_dir: Path,
    entries: dict,
    *,
    max_bytes: int,
    label: str,
    owner: int,
    anchor: Path,
    executable: bool = False,
) -> None:
    for filename, meta in entries.items():
        if (
            not isinstance(meta, dict)
            or set(meta) != {"sha256", "bytes"}
            or not isinstance(meta["sha256"], str)
            or HEX64.fullmatch(meta["sha256"]) is None
            or type(meta["bytes"]) is not int
            or not 0 < meta["bytes"] <= max_bytes
        ):
            raise ValueError(f"malformed {label} entry in state.json")
        digest, size = file_digest_and_size(
            state_dir / filename,
            max_bytes=max_bytes,
            owner=owner,
            anchor=anchor,
            executable=executable,
        )
        if digest != meta["sha256"] or size != meta["bytes"]:
            raise ValueError(f"archived {filename} digest or size mismatch")


def verify_archived_state(
    state_id: str,
    *,
    host: Path = Path("/"),
    owner: int = 0,
) -> dict:
    """Strictly verify one archived /var/lib/seeddesk/root-states/<state_id> directory."""
    if HEX64.fullmatch(state_id) is None:
        raise ValueError("invalid root_state_id")
    state_dir = _host_path(host, ROOT_STATES) / state_id
    dir_fd = publication.directory(state_dir, owner=owner, anchor=host, create=False)
    try:
        document = _read_json_at(dir_fd, "state.json", owner=owner, label="state.json")
    finally:
        os.close(dir_fd)
    expected_keys = {
        "version",
        "root_state_id",
        "backend",
        "installed_at",
        "claim_versions",
        "archives",
        "maintenance",
    }
    if (
        not isinstance(document, dict)
        or set(document) != expected_keys
        or type(document["version"]) is not int
        or document["version"] != 1
        or document["root_state_id"] != state_id
        or document["backend"] not in artifact_transfer.FORMATS
        or not isinstance(document["installed_at"], str)
        or not document["installed_at"]
        or not isinstance(document["claim_versions"], dict)
        or not isinstance(document["archives"], dict)
        or not isinstance(document["maintenance"], dict)
    ):
        raise ValueError("malformed state.json")
    backend = document["backend"]
    ext = artifact_transfer.FORMATS[backend]
    allowed_archives = {claim + ext: claim for claim in artifact_transfer.CLAIMS}
    base_archive = "seeddesk-host-install" + ext
    if base_archive not in document["archives"] or "seeddesk-host-install" not in document["claim_versions"]:
        raise ValueError("root state lacks base install claim")
    if set(document["archives"]) - set(allowed_archives):
        raise ValueError("root state lists unexpected archive filename")
    expected_claims = {allowed_archives[name] for name in document["archives"]}
    if set(document["claim_versions"]) != expected_claims:
        raise ValueError("claim_versions disagrees with archives")
    _verify_state_files(
        state_dir, document["archives"], max_bytes=MAX_ARCHIVE_BYTES, label="archive", owner=owner, anchor=host
    )
    for filename in document["archives"]:
        claim = allowed_archives[filename]
        if document["claim_versions"][claim] != archive_version(backend, state_dir / filename):
            raise ValueError(f"archived {filename} version mismatch")
    if set(document["maintenance"]) != {"seeddeskctl-root", "seeddeskctl-account"}:
        raise ValueError("root state maintenance map is incomplete")
    _verify_state_files(
        state_dir,
        document["maintenance"],
        max_bytes=MAX_MAINTENANCE_BYTES,
        label="maintenance",
        owner=owner,
        anchor=host,
        executable=True,
    )
    if compute_root_state_id(backend, document["archives"], document["maintenance"]) != state_id:
        raise ValueError("root_state_id digest mismatch")
    return document


def _live_maintenance_matches(
    expected: dict[str, dict[str, object]],
    *,
    host: Path = Path("/"),
    owner: int = 0,
) -> bool:
    pairs = (
        ("seeddeskctl-root", _host_path(host, MAINTENANCE_ROOT)),
        ("seeddeskctl-account", _host_path(host, MAINTENANCE_ACCOUNT)),
    )
    for name, path in pairs:
        meta = expected.get(name)
        if not isinstance(meta, dict):
            return False
        try:
            digest, size = file_digest_and_size(
                path,
                max_bytes=MAX_MAINTENANCE_BYTES,
                owner=owner,
                anchor=host,
                executable=True,
            )
        except (OSError, ValueError):
            return False
        if digest != meta.get("sha256") or size != meta.get("bytes"):
            return False
    return True


def needs_archive_repair(*, host: Path = Path("/"), owner: int = 0) -> bool:
    """Return True iff current-root-state-id is pending, damaged, or drifted from the host."""
    kind, current_id = read_current_state_id(host=host, owner=owner)
    if kind == "absent":
        return False
    if kind != "valid" or current_id is None:
        return True
    try:
        state = verify_archived_state(current_id, host=host, owner=owner)
        backend = state["backend"]
        for claim, expected_version in state["claim_versions"].items():
            if live_claim_version(backend, claim) != expected_version:
                return True
        if not _live_maintenance_matches(state["maintenance"], host=host, owner=owner):
            return True
    except (OSError, ValueError, KeyError, subprocess.SubprocessError):
        return True
    return False


def find_carry_forward_archive(
    backend: str,
    claim: str,
    installed_version: str,
    preferred_state_id: str | None,
    *,
    host: Path = Path("/"),
    owner: int = 0,
) -> Path | None:
    """Locate a verified archived claim matching the host's currently installed version."""
    root_states_dir = _host_path(host, ROOT_STATES)
    try:
        dir_fd = publication.directory(root_states_dir, owner=owner, anchor=host, create=False)
    except (FileNotFoundError, OSError, ValueError):
        return None
    try:
        entries = sorted(os.listdir(dir_fd))
    finally:
        os.close(dir_fd)
    candidates: list[str] = []
    if preferred_state_id and HEX64.fullmatch(preferred_state_id) is not None and preferred_state_id in entries:
        candidates.append(preferred_state_id)
    for name in entries:
        if name != preferred_state_id and HEX64.fullmatch(name) is not None:
            candidates.append(name)
    filename = claim + artifact_transfer.FORMATS[backend]
    for state_id in candidates:
        state_dir = root_states_dir / state_id
        try:
            state_fd = publication.directory(state_dir, owner=owner, anchor=host, create=False)
            try:
                document = _read_json_at(state_fd, "state.json", owner=owner, label="state.json")
            finally:
                os.close(state_fd)
            if (
                not isinstance(document, dict)
                or document.get("version") != 1
                or document.get("backend") != backend
                or not isinstance(document.get("claim_versions"), dict)
                or document["claim_versions"].get(claim) != installed_version
                or not isinstance(document.get("archives"), dict)
                or filename not in document["archives"]
            ):
                continue
            meta = document["archives"][filename]
            if not isinstance(meta, dict):
                continue
            archive_path = state_dir / filename
            digest, size = file_digest_and_size(
                archive_path, max_bytes=MAX_ARCHIVE_BYTES, owner=owner, anchor=host
            )
            if digest != meta.get("sha256") or size != meta.get("bytes"):
                continue
            if archive_version(backend, archive_path) != installed_version:
                continue
            return archive_path
        except (OSError, ValueError, KeyError, subprocess.SubprocessError):
            continue
    return None


def begin_setup_mutation(
    backend: str,
    stage: Path,
    received_paths,
    *,
    package_due: bool,
    maintenance_error: str,
    host: Path = Path("/"),
    owner: int = 0,
) -> MutationState:
    """Lock phase A: withdraw current-root-state-id to pending (or Absent for held base)."""
    prev_kind, prev_id = read_current_state_id(host=host, owner=owner)
    if not package_due and maintenance_error:
        return MutationState(previous_id=prev_id, wrote_pending=False, withdrew_to_absent=False)
    base_name = "seeddesk-host-install" + artifact_transfer.FORMATS[backend]
    received_names = {Path(path).name for path in received_paths}
    has_new_base = base_name in received_names
    carry_base = None
    if not has_new_base:
        try:
            installed_base = live_claim_version(backend, "seeddesk-host-install")
        except (OSError, ValueError, subprocess.SubprocessError):
            installed_base = None
        if installed_base is not None:
            carry_base = find_carry_forward_archive(
                backend, "seeddesk-host-install", installed_base, prev_id, host=host, owner=owner
            )
    base_held = False
    if not has_new_base and carry_base is None:
        try:
            base_held = is_claim_held(backend, "seeddesk-host-install")
        except (OSError, ValueError, subprocess.SubprocessError):
            base_held = False
    current_path = _host_path(host, CURRENT_ROOT_STATE_ID)
    if not has_new_base and carry_base is None and base_held:
        if prev_kind != "absent":
            publication.remove(current_path, owner=owner, anchor=host)
        print(
            "SeedDesk warning: seeddesk-host-install is held with no archived carry-forward copy; "
            "skipping root-state archiving for this run.",
            file=sys.stderr,
        )
        return MutationState(previous_id=prev_id, wrote_pending=False, withdrew_to_absent=True)
    if has_new_base or carry_base is not None or (prev_kind == "valid" and not base_held):
        _write_current_state_id(b"pending\n", host=host, owner=owner)
        return MutationState(previous_id=prev_id, wrote_pending=True, withdrew_to_absent=False)
    return MutationState(previous_id=prev_id, wrote_pending=False, withdrew_to_absent=False)


def reconcile_phase_b(
    mutation_state: MutationState,
    published_maintenance: dict[str, dict[str, object]] | None,
    *,
    maintenance_error: str,
    republish_maintenance,
    host: Path = Path("/"),
    owner: int = 0,
) -> None:
    """Lock phase B: re-verify maintenance and pending marker the first lock hold left."""
    if not maintenance_error and published_maintenance is not None:
        if not _live_maintenance_matches(published_maintenance, host=host, owner=owner):
            republish_maintenance()
    current_path = _host_path(host, CURRENT_ROOT_STATE_ID)
    kind, _ = read_current_state_id(host=host, owner=owner)
    if mutation_state.wrote_pending:
        if kind != "pending":
            _write_current_state_id(b"pending\n", host=host, owner=owner)
    elif mutation_state.withdrew_to_absent and kind != "absent":
        publication.remove(current_path, owner=owner, anchor=host)


def _copy_verified_file(
    source_path: Path,
    dest_dir_fd: int,
    dest_name: str,
    mode: int,
    *,
    max_bytes: int,
    owner: int = 0,
    anchor: Path = Path("/"),
    executable: bool = False,
) -> tuple[str, int]:
    return _stream_verified_file(
        source_path,
        max_bytes=max_bytes,
        owner=owner,
        anchor=anchor,
        executable=executable,
        dest=(dest_dir_fd, dest_name, mode),
    )


def stage_candidate(
    backend: str,
    stage: Path,
    received_paths,
    published_maintenance: dict[str, dict[str, object]] | None,
    mutation_state: MutationState,
    *,
    host: Path = Path("/"),
    owner: int = 0,
    stage_anchor: Path | None = None,
) -> StagedCandidate | None:
    """Stage a complete root-state candidate under /var/lib/seeddesk/root-states/.incoming-*."""
    private_root = _host_path(host, Path("/var/lib/seeddesk"))
    parent_fd = publication.directory(private_root, mode=0o711, owner=owner, anchor=host)
    os.close(parent_fd)
    root_states_dir = _host_path(host, ROOT_STATES)
    states_fd = publication.directory(root_states_dir, mode=0o755, owner=owner, anchor=host)
    staging_name = f".incoming-{os.getpid()}-{_self_start_ticks()}-{os.urandom(8).hex()}"
    staging_dir = root_states_dir / staging_name
    try:
        os.mkdir(staging_name, 0o755, dir_fd=states_fd)
        staging_fd = os.open(
            staging_name,
            os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC,
            dir_fd=states_fd,
        )
        try:
            os.fchmod(staging_fd, 0o755)
            if owner == 0:
                os.fchown(staging_fd, 0, 0)
            ext = artifact_transfer.FORMATS[backend]
            received_by_name = {Path(path).name: Path(path) for path in received_paths}
            archives: dict[str, dict[str, object]] = {}
            claim_versions: dict[str, str] = {}
            source_anchor = stage.parent if stage_anchor is None else stage_anchor
            for claim in artifact_transfer.CLAIMS:
                filename = claim + ext
                expected_version: str | None = None
                if filename in received_by_name:
                    src, anchor = received_by_name[filename], source_anchor
                else:
                    installed = live_claim_version(backend, claim)
                    if installed is None:
                        continue
                    carried = find_carry_forward_archive(
                        backend, claim, installed, mutation_state.previous_id, host=host, owner=owner
                    )
                    if carried is None:
                        continue
                    src, anchor, expected_version = carried, host, installed
                digest, size = _copy_verified_file(
                    src, staging_fd, filename, 0o644, max_bytes=MAX_ARCHIVE_BYTES, owner=owner, anchor=anchor
                )
                version = archive_version(backend, staging_dir / filename)
                if expected_version is not None and version != expected_version:
                    raise ValueError(f"carried {filename} version drifted from live host")
                archives[filename] = {"sha256": digest, "bytes": size}
                claim_versions[claim] = version
            if ("seeddesk-host-install" + ext) not in archives:
                shutil.rmtree(staging_dir, ignore_errors=True)
                return None
            maintenance: dict[str, dict[str, object]] = {}
            for dest_name, live_path in (
                ("seeddeskctl-root", _host_path(host, MAINTENANCE_ROOT)),
                ("seeddeskctl-account", _host_path(host, MAINTENANCE_ACCOUNT)),
            ):
                digest, size = _copy_verified_file(
                    live_path,
                    staging_fd,
                    dest_name,
                    0o555,
                    max_bytes=MAX_MAINTENANCE_BYTES,
                    owner=owner,
                    anchor=host,
                    executable=True,
                )
                if published_maintenance is not None:
                    expected = published_maintenance[dest_name]
                    if digest != expected["sha256"] or size != expected["bytes"]:
                        raise ValueError(f"live {dest_name} changed before root-state staging")
                maintenance[dest_name] = {"sha256": digest, "bytes": size}
            root_state_id = compute_root_state_id(backend, archives, maintenance)
            state_doc = {
                "version": 1,
                "root_state_id": root_state_id,
                "backend": backend,
                "installed_at": datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ"),
                "claim_versions": claim_versions,
                "archives": archives,
                "maintenance": maintenance,
            }
            state_bytes = (
                json.dumps(state_doc, sort_keys=True, separators=(",", ":")) + "\n"
            ).encode("utf-8")
            publication.write_at(staging_fd, "state.json", state_bytes, 0o644, owner=owner)
            return StagedCandidate(
                staging_dir=staging_dir,
                root_state_id=root_state_id,
                wrote_pending=mutation_state.wrote_pending,
                state=state_doc,
            )
        except BaseException:
            shutil.rmtree(staging_dir, ignore_errors=True)
            raise
        finally:
            os.close(staging_fd)
    finally:
        os.close(states_fd)


def discard_staged(candidate: StagedCandidate | None) -> None:
    if candidate is None:
        return
    try:
        if candidate.staging_dir.exists():
            shutil.rmtree(candidate.staging_dir, ignore_errors=True)
    except OSError:
        pass


def _ensure_heartbeats_dir(*, host: Path = Path("/"), owner: int = 0) -> int:
    hb_dir = _host_path(host, HEARTBEATS_DIR)
    fd = publication.directory(hb_dir, mode=0o700, owner=owner, anchor=host, create=True)
    try:
        info = os.fstat(fd)
        if info.st_mode & 0o077:
            os.fchmod(fd, 0o700)
        return fd
    except BaseException:
        os.close(fd)
        raise


def _read_heartbeats(dir_fd: int, *, owner: int = 0) -> dict[str, dict[str, str]]:
    try:
        document = _read_json_at(dir_fd, HEARTBEATS_FILE.name, owner=owner, private=True, label="heartbeats-v1.json")
    except FileNotFoundError:
        return {}
    if (
        not isinstance(document, dict)
        or set(document) != {"version", "states"}
        or type(document["version"]) is not int
        or document["version"] != 1
        or not isinstance(document["states"], dict)
        or len(document["states"]) > MAX_HEARTBEAT_STATES
    ):
        raise ValueError("malformed heartbeats-v1.json")
    states: dict[str, dict[str, str]] = {}
    for key, entry in document["states"].items():
        if (
            not isinstance(key, str)
            or HEX64.fullmatch(key) is None
            or not isinstance(entry, dict)
            or set(entry) != {"first_ran_at", "last_ran_at"}
            or not isinstance(entry["first_ran_at"], str)
            or not isinstance(entry["last_ran_at"], str)
            or not entry["first_ran_at"]
            or not entry["last_ran_at"]
        ):
            raise ValueError("malformed heartbeat entry in heartbeats-v1.json")
        states[key] = {
            "first_ran_at": entry["first_ran_at"],
            "last_ran_at": entry["last_ran_at"],
        }
    return states


def _write_heartbeats(dir_fd: int, states: dict[str, dict[str, str]], *, owner: int = 0) -> None:
    payload = (
        json.dumps({"version": 1, "states": states}, sort_keys=True, separators=(",", ":")) + "\n"
    ).encode("utf-8")
    publication.write_at(dir_fd, HEARTBEATS_FILE.name, payload, 0o600, owner=owner)


def _remove_entry(path: Path) -> None:
    try:
        if path.is_symlink() or not path.is_dir():
            os.unlink(path)
        else:
            shutil.rmtree(path, ignore_errors=True)
    except OSError:
        pass


def _sweep_and_gc(
    current_id: str,
    hb_dir_fd: int,
    *,
    host: Path = Path("/"),
    owner: int = 0,
) -> None:
    root_states_dir = _host_path(host, ROOT_STATES)
    states_fd = publication.directory(root_states_dir, owner=owner, anchor=host, create=False)
    try:
        entries = sorted(os.listdir(states_fd))
    finally:
        os.close(states_fd)
    live_ids: list[str] = []
    for name in entries:
        entry_path = root_states_dir / name
        match = INCOMING_NAME.fullmatch(name)
        if match is not None:
            if not _process_alive(int(match.group(1)), int(match.group(2)), owner=owner):
                _remove_entry(entry_path)
            continue
        if name.startswith(".evicting-"):
            _remove_entry(entry_path)
            continue
        if HEX64.fullmatch(name) is not None and entry_path.is_dir() and not entry_path.is_symlink():
            live_ids.append(name)
    try:
        heartbeats = _read_heartbeats(hb_dir_fd, owner=owner)
    except (OSError, ValueError) as error:
        # Never treat a damaged or unreadable heartbeat log as "all states unconfirmed":
        # abort GC and preserve all archived rollback root states.
        print(
            f"SeedDesk warning: could not read root-state heartbeats ({error}); "
            "skipping root-state garbage collection to preserve saved rollback states.",
            file=sys.stderr,
        )
        return
    confirmed = [
        (heartbeats[state_id]["last_ran_at"], state_id)
        for state_id in live_ids
        if state_id in heartbeats and state_id != current_id
    ]
    confirmed.sort(key=lambda item: (item[0], item[1]), reverse=True)
    keep_confirmed = {state_id for _, state_id in confirmed[:MAX_CONFIRMED_ROOT_STATES]}
    keep = {current_id} | keep_confirmed
    # Remove unconfirmed intermediate states first, then any confirmed state beyond the 10 most recent.
    unconfirmed = [state_id for state_id in live_ids if state_id not in heartbeats and state_id != current_id]
    excess_confirmed = [state_id for _, state_id in confirmed[MAX_CONFIRMED_ROOT_STATES:]]
    removed = set()
    for victim in (*unconfirmed, *excess_confirmed):
        if victim in keep:
            continue
        victim_path = root_states_dir / victim
        evicting_path = root_states_dir / f".evicting-{os.urandom(8).hex()}"
        try:
            os.rename(victim_path, evicting_path)
            _remove_entry(evicting_path)
            removed.add(victim)
        except OSError:
            pass
    remaining_ids = (set(live_ids) - removed) | {current_id}
    pruned = {key: value for key, value in heartbeats.items() if key in remaining_ids}
    if pruned != heartbeats:
        _write_heartbeats(hb_dir_fd, pruned, owner=owner)


def commit_staged(
    candidate: StagedCandidate,
    account,
    *,
    operation_lock_fn,
    host: Path = Path("/"),
    owner: int = 0,
) -> bool:
    """Commit staged root state after all setup steps finish, under seeddesk-run.lock -> heartbeats.lock."""
    try:
        with operation_lock_fn(account) as lock, lock_context.held_flock(
            lock,
            lock_context.LockMode.EXCLUSIVE,
            purpose=lock_context.LockPurpose.LAUNCHER_LAUNCH,
        ):
            lock_context.publish_exclusive_context(lock.fileno(), lock_context.LockPurpose.LAUNCHER_LAUNCH)
            # Concurrent-change re-verification.
            def abort(message: str) -> bool:
                discard_staged(candidate)
                print(message, file=sys.stderr)
                return False

            if candidate.wrote_pending and read_current_state_id(host=host, owner=owner)[0] != "pending":
                return abort("SeedDesk warning: host root state changed concurrently during setup; "
                             "leaving current-root-state-id untouched.")
            backend = candidate.state["backend"]
            if any(live_claim_version(backend, claim) != expected_version
                   for claim, expected_version in candidate.state["claim_versions"].items()):
                return abort("SeedDesk warning: installed host packages changed concurrently during setup; "
                             "skipping root-state publication.")
            if not _live_maintenance_matches(candidate.state["maintenance"], host=host, owner=owner):
                return abort("SeedDesk warning: installed maintenance binaries changed concurrently during setup; "
                             "skipping root-state publication.")
            hb_dir_fd = _ensure_heartbeats_dir(host=host, owner=owner)
            try:
                hb_lock_fd = os.open(
                    HEARTBEATS_LOCK.name,
                    os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW | os.O_CLOEXEC,
                    0o600,
                    dir_fd=hb_dir_fd,
                )
                locked = False
                try:
                    info = os.fstat(hb_lock_fd)
                    if not stat.S_ISREG(info.st_mode) or info.st_uid != owner or info.st_nlink != 1:
                        raise ValueError("unsafe heartbeats.lock")
                    if stat.S_IMODE(info.st_mode) != 0o600:
                        os.fchmod(hb_lock_fd, 0o600)
                    if owner == 0:
                        os.fchown(hb_lock_fd, 0, 0)
                    fcntl.flock(hb_lock_fd, fcntl.LOCK_EX)
                    locked = True
                    root_states_dir = _host_path(host, ROOT_STATES)
                    target_dir = root_states_dir / candidate.root_state_id
                    if target_dir.exists() or target_dir.is_symlink():
                        try:
                            verify_archived_state(candidate.root_state_id, host=host, owner=owner)
                            discard_staged(candidate)
                        except (OSError, ValueError, KeyError, subprocess.SubprocessError):
                            evicting = root_states_dir / f".evicting-{os.urandom(8).hex()}"
                            os.rename(target_dir, evicting)
                            os.rename(candidate.staging_dir, target_dir)
                            _remove_entry(evicting)
                    else:
                        os.rename(candidate.staging_dir, target_dir)
                    states_fd = publication.directory(root_states_dir, owner=owner, anchor=host, create=False)
                    try:
                        os.fsync(states_fd)
                    finally:
                        os.close(states_fd)
                    _write_current_state_id(
                        (candidate.root_state_id + "\n").encode("ascii"), host=host, owner=owner
                    )
                    _sweep_and_gc(candidate.root_state_id, hb_dir_fd, host=host, owner=owner)
                finally:
                    try:
                        if locked:
                            fcntl.flock(hb_lock_fd, fcntl.LOCK_UN)
                    finally:
                        os.close(hb_lock_fd)
            finally:
                os.close(hb_dir_fd)
        return True
    except BaseException:
        discard_staged(candidate)
        raise
