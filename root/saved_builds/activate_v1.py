#!/usr/bin/python3 -I
"""Fixed, PolicyKit-authorized activator for one archived SeedDesk root state.

Single-file self-contained helper: all stdlib imports are at top level so
self-replacement of seeddesk-host-install during activation never sees skewed
bytecode or sibling module paths.
"""
from __future__ import annotations

from contextlib import contextmanager
from datetime import datetime, timezone
import errno
import fcntl
import fnmatch
import hashlib
import json
import lzma
import os
from pathlib import Path, PurePosixPath
import pwd
import re
import signal
import stat
import struct
import subprocess
import sys
import tarfile
import tempfile
import threading
import time

INSTALLED_PATH = "/usr/lib/seeddesk/root-state-activate"
ACCOUNT_CONFIG = "/usr/lib/seeddesk/privileged-account-v1.json"
OPERATION_LOCK = "/run/lock/seeddesk-run.lock"
ROOT_STATES = "/var/lib/seeddesk/root-states"
CURRENT_ROOT_STATE_ID = "/var/lib/seeddesk/current-root-state-id"
HEARTBEATS_DIR = "/var/lib/seeddesk/root-state-heartbeats"
HEARTBEATS_LOCK = "heartbeats.lock"
HEARTBEATS_FILE = "heartbeats-v1.json"
MAINTENANCE_ROOT = "/var/lib/seeddesk/maintenance/seeddeskctl"
MAINTENANCE_ACCOUNT = "/var/lib/seeddesk/maintenance/seeddeskctl-account"
MAINTENANCE_ROLE = "/var/lib/seeddesk/maintenance/root-program-v1.json"
SPAWNER = "/usr/lib/seeddesk/spawner/seeddesk-spawner"
USERNS_PROFILE_NAME = "seeddesk-host-userns"
USERNS_PROFILE_PATH = "/etc/apparmor.d/seeddesk-host-userns"
APPARMOR_ENABLED_PARAMETER = "/sys/module/apparmor/parameters/enabled"
APPARMOR_ENABLED_VALUE = "Y"
APPARMOR_PROFILES_PATH = "/sys/kernel/security/apparmor/profiles"
APPARMOR_PARSERS = ("/usr/bin/apparmor_parser", "/usr/sbin/apparmor_parser")

CLAIMS = ("seeddesk-host-install", "seeddesk-host-development")
FORMATS = {"dpkg": ".deb", "pacman": ".pkg.tar.xz", "dnf": ".rpm"}
HEX64 = re.compile(r"[0-9a-f]{64}\Z")
DECIMAL = re.compile(r"[1-9][0-9]*\Z")
PACKAGE_NAME = re.compile(r"[a-z0-9][a-z0-9+.-]*\Z")
PACKAGE_VERSION = re.compile(r"[0-9][a-zA-Z0-9.+:~\-]*\Z")
PACMAN_NAME = re.compile(r"[a-zA-Z0-9_@+][a-zA-Z0-9+._@-]*\Z")
PACMAN_VERSION = re.compile(r"[a-zA-Z0-9][a-zA-Z0-9.+:_~^\-]*\Z")
RPM_NAME = re.compile(r"[A-Za-z0-9_][A-Za-z0-9._+-]*\Z")
RPM_VERSION = re.compile(r"(?:[0-9]+:)?[A-Za-z0-9][A-Za-z0-9._+~^]*(?:-[A-Za-z0-9][A-Za-z0-9._+~^]*)?\Z")
RPM_EVR_FORMAT = "%|EPOCH?{%{EPOCH}:}:{}|%{VERSION}-%{RELEASE}\n"
RPM_LEAD = b"\xed\xab\xee\xdb"
RPM_HEADER = b"\x8e\xad\xe8\x01\x00\x00\x00\x00"
RPM_HEADER_BYTES = 1024 * 1024
RPM_TAGS = {"name": 1000, "payload_format": 1124, "payload_compressor": 1125}

MAX_ARCHIVE_BYTES = 512 * 1024 * 1024
MAX_MAINTENANCE_BYTES = 128 * 1024 * 1024
MAX_METADATA_BYTES = 128 * 1024
MAX_MEMBERS = 8192
MAX_UNPACKED_BYTES = 512 * 1024 * 1024
MAX_HEARTBEAT_STATES = 64
PROBE_TIMEOUT_SECONDS = 60
TOOL_ENV = {"PATH": "/usr/bin:/bin", "LC_ALL": "C", "DEBIAN_FRONTEND": "noninteractive"}
DNF_ALLOWED_HEADINGS = frozenset({"Installing:", "Upgrading:", "Downgrading:", "Reinstalling:"})


class ActivationError(ValueError):
    """Refused or failed root-state activation."""


def _unique_object(pairs):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ActivationError("duplicate JSON field")
        result[key] = value
    return result


def _open_protected_dir(path: Path, *, mode: int = 0o755, owner: int = 0, anchor: Path = Path("/"),
                        create: bool = False, missing_ok: bool = False) -> int:
    path = Path(path)
    anchor = Path(anchor)
    if not path.is_absolute() or ".." in path.parts or not path.is_relative_to(anchor):
        raise ActivationError(f"unsafe system directory path: {path}")
    fd = os.open(anchor, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC)
    try:
        info = os.fstat(fd)
        if info.st_uid != owner or info.st_mode & 0o022:
            raise ActivationError(f"unprotected anchor directory: {anchor}")
        for component in path.relative_to(anchor).parts:
            try:
                child = os.open(component, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC, dir_fd=fd)
            except FileNotFoundError:
                if not create:
                    if missing_ok:
                        return fd
                    raise
                os.mkdir(component, mode, dir_fd=fd)
                child = os.open(component, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC, dir_fd=fd)
                os.fchmod(child, mode)
                if owner == 0:
                    os.fchown(child, 0, 0)
                os.fsync(fd)
            info = os.fstat(child)
            if not stat.S_ISDIR(info.st_mode) or info.st_uid != owner or info.st_mode & 0o022:
                os.close(child)
                raise ActivationError(f"unprotected system directory: {path}")
            os.close(fd)
            fd = child
        return fd
    except BaseException:
        os.close(fd)
        raise


def _write_file_at(parent: int, name: str, data: bytes, mode: int, *, owner: int = 0) -> None:
    temporary = "." + name + "." + os.urandom(16).hex()
    created = False
    try:
        fd = os.open(
            temporary,
            os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW | os.O_CLOEXEC,
            0o600,
            dir_fd=parent,
        )
        created = True
        with os.fdopen(fd, "wb") as output:  # atomic-write: exempt unpublished create-new inode
            os.fchmod(output.fileno(), 0o600)
            if owner == 0:
                os.fchown(output.fileno(), 0, 0)
            output.write(data)
            output.flush()
            os.fchmod(output.fileno(), mode)
            os.fsync(output.fileno())
        os.rename(temporary, name, src_dir_fd=parent, dst_dir_fd=parent)
        created = False
        os.fsync(parent)
    finally:
        if created:
            try:
                os.unlink(temporary, dir_fd=parent)
            except FileNotFoundError:
                pass


def _atomic_write(path: Path, data: bytes, mode: int, *, owner: int = 0, anchor: Path = Path("/")) -> None:
    parent = _open_protected_dir(path.parent, owner=owner, anchor=anchor, create=True)
    try:
        _write_file_at(parent, path.name, data, mode, owner=owner)
    finally:
        os.close(parent)


@contextmanager
def _open_protected_file(
    path: Path,
    *,
    max_bytes: int,
    owner: int = 0,
    anchor: Path = Path("/"),
    exact_mode: int | None = None,
    executable: bool = False,
    nonempty: bool = False,
    label: str = "protected file",
):
    parent = _open_protected_dir(path.parent, owner=owner, anchor=anchor, create=False)
    try:
        fd = os.open(path.name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC, dir_fd=parent)
    finally:
        os.close(parent)
    with os.fdopen(fd, "rb") as source:
        info = os.fstat(source.fileno())
        if (
            not stat.S_ISREG(info.st_mode)
            or info.st_uid != owner
            or info.st_nlink != 1
            or info.st_mode & 0o022
            or (exact_mode is not None and stat.S_IMODE(info.st_mode) != exact_mode)
            or (executable and not (info.st_mode & 0o111))
            or info.st_size > max_bytes
            or (nonempty and info.st_size <= 0)
        ):
            raise ActivationError(f"unsafe {label}: {path}")
        yield source, info


def _read_protected_file(path: Path, *, max_bytes: int, owner: int = 0, anchor: Path = Path("/"),
                         exact_mode: int | None = None, executable: bool = False) -> bytes:
    with _open_protected_file(
        path, max_bytes=max_bytes, owner=owner, anchor=anchor, exact_mode=exact_mode, executable=executable
    ) as (source, _info):
        data = source.read(max_bytes + 1)
    if len(data) > max_bytes:
        raise ActivationError(f"protected file exceeds size bound: {path}")
    return data


def _file_digest_and_size(path: Path, *, max_bytes: int, owner: int = 0, anchor: Path = Path("/"),
                          executable: bool = False) -> tuple[str, int]:
    with _open_protected_file(
        path,
        max_bytes=max_bytes,
        owner=owner,
        anchor=anchor,
        executable=executable,
        nonempty=True,
        label="root-state file",
    ) as (source, info):
        digest = hashlib.sha256()
        total = 0
        while block := source.read(65536):
            total += len(block)
            if total > max_bytes:
                raise ActivationError(f"root-state file exceeds bound: {path}")
            digest.update(block)
        if total != info.st_size:
            raise ActivationError(f"root-state file changed while hashing: {path}")
        return digest.hexdigest(), total


def _run_tool(
    cmd: list[str],
    *,
    cwd: str | Path = "/",
    env: dict[str, str] | None = None,
    timeout: int = PROBE_TIMEOUT_SECONDS,
    umask: int | None = None,
) -> subprocess.CompletedProcess[str]:
    kwargs: dict[str, object] = dict(
        stdin=subprocess.DEVNULL,
        capture_output=True,
        text=True,
        env=TOOL_ENV if env is None else env,
        cwd=cwd,
        close_fds=True,
        timeout=timeout,
        check=False,
    )
    if umask is not None:
        kwargs["umask"] = umask
    return subprocess.run(cmd, **kwargs)


def _check_protected_regular(path: Path, message: str, *, host: Path = Path("/"), owner: int = 0) -> None:
    parent = _open_protected_dir(path.parent, owner=owner, anchor=host, create=False)
    os.close(parent)
    info = os.lstat(path)
    if not stat.S_ISREG(info.st_mode) or info.st_uid != owner or info.st_mode & 0o022:
        raise ActivationError(message)


def _read_pkginfo(path: Path) -> list[str]:
    try:
        with tarfile.open(path, "r:xz") as package:
            metadata = package.extractfile(".PKGINFO")
            if metadata is None:
                raise ActivationError(f"pacman archive lacks .PKGINFO: {path.name}")
            raw = metadata.read(65537)
            if len(raw) > 65536:
                raise ActivationError(f"pacman .PKGINFO exceeds bound: {path.name}")
    except (tarfile.TarError, lzma.LZMAError, EOFError) as error:
        raise ActivationError(f"corrupt pacman archive {path.name}: {error}") from error
    return raw.decode("utf-8").splitlines()


def read_installed_account(*, host: Path = Path("/"), owner: int = 0) -> tuple[str, int]:
    config_path = host / ACCOUNT_CONFIG.lstrip("/")
    raw = _read_protected_file(config_path, max_bytes=4096, owner=owner, anchor=host)
    record = json.loads(raw, object_pairs_hook=_unique_object)
    if (
        not isinstance(record, dict)
        or set(record) != {"version", "user", "uid"}
        or type(record["version"]) is not int
        or record["version"] != 1
        or not isinstance(record["user"], str)
        or not record["user"]
        or type(record["uid"]) is not int
        or not 0 < record["uid"] < (1 << 32) - 1
    ):
        raise ActivationError("installed desktop account configuration is invalid")
    try:
        by_name = pwd.getpwnam(record["user"])
        by_uid = pwd.getpwuid(record["uid"])
    except KeyError as error:
        raise ActivationError("installed desktop account is missing from NSS") from error
    if by_name.pw_uid != record["uid"] or by_uid.pw_name != record["user"]:
        raise ActivationError("installed desktop account disagrees with NSS")
    return record["user"], record["uid"]


def authorize_caller(*, host: Path = Path("/"), owner: int = 0, check_path: bool = True) -> int:
    if owner == 0 and (os.getuid() != 0 or os.geteuid() != 0):
        raise ActivationError("Administrator authorization is required to activate a root state.")
    if check_path:
        if __file__ != INSTALLED_PATH or sys.argv[0] != INSTALLED_PATH:
            raise ActivationError("Root-state activation must run from its installed system path.")
        installed = host / INSTALLED_PATH.lstrip("/")
        parent = _open_protected_dir(installed.parent, owner=owner, anchor=host, create=False)
        try:
            fd = os.open(installed.name, os.O_RDONLY | os.O_NOFOLLOW | os.O_CLOEXEC, dir_fd=parent)
            try:
                info = os.fstat(fd)
                if (
                    not stat.S_ISREG(info.st_mode)
                    or info.st_uid != owner
                    or info.st_nlink != 1
                    or stat.S_IMODE(info.st_mode) != 0o755
                ):
                    raise ActivationError("The installed root-state activator is unprotected.")
            finally:
                os.close(fd)
        finally:
            os.close(parent)
    os.umask(0o077)
    os.chdir("/")
    _, installed_uid = read_installed_account(host=host, owner=owner)
    pkexec_uid = os.environ.get("PKEXEC_UID")
    sudo_uid = os.environ.get("SUDO_UID")
    if pkexec_uid is not None and sudo_uid is not None:
        raise ActivationError("Refusing simultaneous PKEXEC_UID and SUDO_UID.")
    for label, value in (("PKEXEC_UID", pkexec_uid), ("SUDO_UID", sudo_uid)):
        if value is not None:
            if not DECIMAL.fullmatch(value) or int(value) != installed_uid:
                raise ActivationError(f"Unauthorized caller {label} for this SeedDesk host.")
    return installed_uid


def parse_arguments(arguments: list[str]) -> str:
    if len(arguments) != 2 or arguments[0] != "v1" or HEX64.fullmatch(arguments[1]) is None:
        raise ActivationError("Usage: /usr/lib/seeddesk/root-state-activate v1 <64-hex-root-state-id>")
    return arguments[1]


def _publish_lock_context(fd: int) -> None:
    try:
        pid = os.getpid()
        proc_dir = Path("/proc") / str(pid)
        proc_meta = proc_dir.stat()
        exe_meta = (proc_dir / "exe").stat()
        text = (proc_dir / "stat").read_text(encoding="ascii")
        start_ticks = int(text.rsplit(") ", 1)[1].split()[19])
        payload = (
            json.dumps(
                {
                    "schema": 1,
                    "purpose": "launcher_launch",
                    "mode": "exclusive",
                    "provenance": "exclusive_acquisition",
                    "acquired_unix_ms": time.time_ns() // 1_000_000,
                    "nonce": os.urandom(16).hex(),
                    "uid": proc_meta.st_uid,
                    "pid": pid,
                    "tid": threading.get_native_id(),
                    "start_ticks": start_ticks,
                    "executable_device": exe_meta.st_dev,
                    "executable_inode": exe_meta.st_ino,
                },
                sort_keys=True,
                separators=(",", ":"),
            )
            + "\n"
        ).encode("utf-8")
        os.ftruncate(fd, 0)
        os.pwrite(fd, payload, 0)
    except OSError:
        pass


@contextmanager
def hold_operation_lock(installed_uid: int, *, lock_path: Path = Path(OPERATION_LOCK), owner: int = 0):
    parent = os.open(lock_path.parent, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC)
    try:
        info = os.fstat(parent)
        if not stat.S_ISDIR(info.st_mode) or info.st_uid != owner:
            raise ActivationError("SeedDesk's operation lock directory is not root-owned.")
        flags = os.O_RDWR | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC
        try:
            fd = os.open(lock_path.name, flags, dir_fd=parent)
        except FileNotFoundError:
            try:
                fd = os.open(lock_path.name, flags | os.O_CREAT | os.O_EXCL, 0o600, dir_fd=parent)
            except FileExistsError:
                fd = os.open(lock_path.name, flags, dir_fd=parent)
        locked = False
        try:
            info = os.fstat(fd)
            if not stat.S_ISREG(info.st_mode) or info.st_nlink != 1:
                raise ActivationError("SeedDesk's operation lock is not a singly-linked regular file.")
            if info.st_uid not in (owner, installed_uid):
                raise ActivationError(f"SeedDesk's operation lock belongs to another account (UID {info.st_uid}).")
            if owner == 0 and info.st_uid != installed_uid:
                os.fchown(fd, installed_uid, -1)
            if stat.S_IMODE(info.st_mode) != 0o600:
                os.fchmod(fd, 0o600)
            info = os.fstat(fd)
            expected_owner = installed_uid if owner == 0 else owner
            if info.st_uid != expected_owner or stat.S_IMODE(info.st_mode) != 0o600:
                raise ActivationError("SeedDesk's operation lock could not be secured.")
            fcntl.flock(fd, fcntl.LOCK_EX)
            locked = True
            _publish_lock_context(fd)
            yield fd
        finally:
            try:
                if locked:
                    fcntl.flock(fd, fcntl.LOCK_UN)
            finally:
                os.close(fd)
    finally:
        os.close(parent)


def _compute_root_state_id(backend: str, archives: dict, maintenance: dict) -> str:
    canonical = json.dumps(
        {"backend": backend, "archives": archives, "maintenance": maintenance},
        sort_keys=True,
        separators=(",", ":"),
        ensure_ascii=True,
    ).encode("ascii")
    return hashlib.sha256(b"seeddesk-root-state-v1\0" + canonical).hexdigest()


class _BoundedReader:
    def __init__(self, source):
        self.source = source
        self.remaining = MAX_UNPACKED_BYTES + MAX_MEMBERS * 1024

    def read(self, count=-1):
        if count < 0:
            count = self.remaining + 1
        block = self.source.read(min(count, self.remaining + 1))
        self.remaining -= len(block)
        if self.remaining < 0:
            raise ActivationError("native archive exceeds decompression bound")
        return block


def _check_members(source, *, allow_empty: bool = False) -> set[str]:
    names = set()
    unpacked = 0
    for member in source:
        name = member.name.removeprefix("./").rstrip("/")
        if name == "." and member.isdir():
            continue
        path = PurePosixPath(name)
        if (
            not name
            or path.is_absolute()
            or ".." in path.parts
            or "\\" in name
            or any(part in ("", ".") for part in name.split("/"))
            or name in names
            or len(names) >= MAX_MEMBERS
            or not (member.isfile() or member.isdir())
            or member.uid != 0
            or member.gid != 0
            or member.mode & 0o7022
        ):
            raise ActivationError("native archive contains an unsafe entry")
        names.add(name)
        if member.isfile():
            unpacked += member.size
            if member.size < 0 or unpacked > MAX_UNPACKED_BYTES:
                raise ActivationError("native archive exceeds unpacked bound")
            contents = source.extractfile(member)
            if contents is None:
                raise ActivationError("native archive lacks file bytes")
            with contents:
                remaining = member.size
                while remaining:
                    block = contents.read(min(remaining, 1024 * 1024))
                    if not block:
                        raise ActivationError("native archive has truncated file bytes")
                    remaining -= len(block)
    if not names and not allow_empty:
        raise ActivationError("native archive has no entries")
    return names


def _check_debian_archive(path: Path) -> set[str]:
    members = {}
    with open(path, "rb") as archive:
        if archive.read(8) != b"!<arch>\n":
            raise ActivationError("invalid Debian archive header")
        while header := archive.read(60):
            if len(header) != 60 or header[58:] != b"`\n":
                raise ActivationError("invalid Debian member header")
            name = header[:16].decode("ascii").strip().removesuffix("/")
            size = int(header[48:58])
            if (
                name not in ("debian-binary", "control.tar.gz", "data.tar.gz", "control.tar.xz", "data.tar.xz", "control.tar.zst", "data.tar.zst")
                or name in members
                or not 0 < size <= MAX_ARCHIVE_BYTES
            ):
                raise ActivationError("unsupported Debian archive member")
            data = archive.read(size)
            if len(data) != size or (size % 2 and archive.read(1) != b"\n"):
                raise ActivationError("incomplete Debian archive member")
            members[name] = data
    controls = [name for name in members if name.startswith("control.tar.")]
    payloads = [name for name in members if name.startswith("data.tar.")]
    if members.get("debian-binary") != b"2.0\n" or len(controls) != 1 or len(payloads) != 1 or len(members) != 3:
        raise ActivationError("incomplete Debian archive")
    expected = path.name.removesuffix(".deb")
    metadata = _run_tool(["/usr/bin/dpkg-deb", "--field", os.fspath(path), "Package"])
    if metadata.returncode or metadata.stdout.strip() != expected or expected not in CLAIMS:
        raise ActivationError("Debian archive does not name its SeedDesk claim")
    result = set()
    for name in (*controls, *payloads):
        option = "--ctrl-tarfile" if name in controls else "--fsys-tarfile"
        decoder = subprocess.Popen(
            ["/usr/bin/dpkg-deb", option, os.fspath(path)],
            stdin=subprocess.DEVNULL,
            stdout=subprocess.PIPE,
            close_fds=True,
            env=TOOL_ENV,
            cwd="/",
            start_new_session=True,
        )
        try:
            bounded = _BoundedReader(decoder.stdout)
            try:
                with tarfile.open(fileobj=bounded, mode="r|") as source:
                    names = _check_members(source)
            except (tarfile.TarError, lzma.LZMAError, EOFError) as error:
                raise ActivationError(f"corrupt Debian archive {path.name}: {error}") from error
            while bounded.read(65536):
                pass
            if name in controls and "control" not in names:
                raise ActivationError("Debian archive lacks control metadata")
            if name in payloads:
                result = names
            if decoder.wait(timeout=PROBE_TIMEOUT_SECONDS):
                raise ActivationError("Debian archive decoding failed")
        finally:
            decoder.stdout.close()
            if decoder.poll() is None:
                try:
                    os.killpg(decoder.pid, signal.SIGKILL)
                except ProcessLookupError:
                    pass
                decoder.wait()
    return result


def _check_pacman_archive(path: Path) -> set[str]:
    try:
        with lzma.LZMAFile(path, "rb") as compressed:
            with tarfile.open(fileobj=_BoundedReader(compressed), mode="r|") as source:
                names = _check_members(source)
    except (tarfile.TarError, lzma.LZMAError, EOFError) as error:
        raise ActivationError(f"corrupt pacman archive {path.name}: {error}") from error
    if ".PKGINFO" not in names:
        raise ActivationError("pacman archive lacks .PKGINFO")
    expected = path.name.removesuffix(".pkg.tar.xz")
    declared = [line.removeprefix("pkgname = ") for line in _read_pkginfo(path) if line.startswith("pkgname = ")]
    if declared != [expected] or expected not in CLAIMS:
        raise ActivationError("pacman archive does not name its SeedDesk claim")
    return names


def _rpm_header(source):
    if source.read(8) != RPM_HEADER:
        raise ActivationError("rpm archive lacks header")
    counts = source.read(8)
    if len(counts) != 8:
        raise ActivationError("rpm archive header is truncated")
    entries, length = struct.unpack(">II", counts)
    if not 0 < entries <= MAX_MEMBERS or not 0 < length <= RPM_HEADER_BYTES:
        raise ActivationError("rpm archive header exceeds bound")
    index = source.read(16 * entries)
    data = source.read(length)
    if len(index) != 16 * entries or len(data) != length:
        raise ActivationError("rpm archive header is incomplete")
    tags = {}
    for offset in range(0, len(index), 16):
        tag, kind, position, count = struct.unpack(">IIiI", index[offset:offset + 16])
        tags[tag] = (kind, position, count)
    return tags, data, 16 + 16 * entries + length


def _rpm_string(tags, data, tag) -> str:
    kind, position, _count = tags.get(tag, (None, -1, 0))
    if kind != 6 or not 0 <= position < len(data):
        raise ActivationError("rpm archive lacks metadata string")
    end = data.find(b"\0", position)
    if end < 0:
        raise ActivationError("rpm archive metadata string is unterminated")
    return data[position:end].decode("utf-8")


class _CpioMember:
    def __init__(self, name, mode, uid, gid, size):
        self.name, self.uid, self.gid, self.size = name, uid, gid, size
        self.kind = stat.S_IFMT(mode)
        self.mode = mode & 0o7777

    def isfile(self):
        return self.kind == stat.S_IFREG

    def isdir(self):
        return self.kind == stat.S_IFDIR


class _CpioArchive:
    def __init__(self, source):
        self.source = source
        self.pending = 0

    def _read(self, count):
        block = self.source.read(count)
        if len(block) != count:
            raise ActivationError("rpm cpio payload is truncated")
        return block

    def _skip(self):
        while self.pending:
            self.pending -= len(self._read(min(self.pending, 1024 * 1024)))

    def __iter__(self):
        while True:
            self._skip()
            header = self._read(110)
            if header[:6] != b"070701":
                raise ActivationError("rpm payload is not newc cpio")
            fields = [int(header[6 + 8 * idx:14 + 8 * idx], 16) for idx in range(13)]
            mode, uid, gid, size, name_size = fields[1], fields[2], fields[3], fields[6], fields[11]
            if not 0 < name_size <= 4096:
                raise ActivationError("rpm cpio name length is invalid")
            name = self._read(name_size)
            self._read((-(110 + name_size)) % 4)
            if not name.endswith(b"\0"):
                raise ActivationError("rpm cpio name is unterminated")
            decoded = name[:-1].decode("utf-8")
            if decoded == "TRAILER!!!":
                return
            self.pending = size + (-size) % 4
            yield _CpioMember(decoded, mode, uid, gid, size)

    def extractfile(self, member):
        archive = self

        class Contents:
            remaining = member.size

            def read(self, count):
                block = archive._read(min(count, self.remaining))
                self.remaining -= len(block)
                archive.pending -= len(block)
                return block

            def __enter__(self):
                return self

            def __exit__(self, *_):
                return False

        return Contents()


def _check_rpm_archive(path: Path) -> set[str]:
    expected = path.name.removesuffix(".rpm")
    with open(path, "rb") as package:
        lead = package.read(96)
        if len(lead) != 96 or lead[:4] != RPM_LEAD or lead[4] != 3 or lead[6:8] != b"\0\0" or lead[78:80] != b"\0\5":
            raise ActivationError("invalid rpm binary lead")
        _tags, _data, size = _rpm_header(package)
        if package.read((-size) % 8).strip(b"\0"):
            raise ActivationError("invalid rpm signature padding")
        tags, data, _size = _rpm_header(package)
        if (
            _rpm_string(tags, data, RPM_TAGS["name"]) != expected
            or expected not in CLAIMS
            or _rpm_string(tags, data, RPM_TAGS["payload_format"]) != "cpio"
            or _rpm_string(tags, data, RPM_TAGS["payload_compressor"]) != "xz"
        ):
            raise ActivationError("rpm archive does not name its SeedDesk claim")
        try:
            with lzma.LZMAFile(package, "rb", format=lzma.FORMAT_XZ) as payload:
                return _check_members(_CpioArchive(_BoundedReader(payload)), allow_empty=True)
        except (tarfile.TarError, lzma.LZMAError, EOFError) as error:
            raise ActivationError(f"corrupt rpm archive {path.name}: {error}") from error


def check_archive(backend: str, archive: Path) -> set[str]:
    return {"dpkg": _check_debian_archive, "pacman": _check_pacman_archive, "dnf": _check_rpm_archive}[backend](archive)


def detect_host_backend() -> str:
    present = []
    for backend, tool in (("dpkg", "/usr/bin/dpkg-query"), ("pacman", "/usr/bin/pacman"), ("dnf", "/usr/bin/dnf")):
        if os.path.lexists(tool):
            present.append(backend)
    if len(present) == 1:
        return present[0]
    # Prefer the backend whose database owns seeddesk-host-install when multiple tools exist.
    matched = []
    for backend in present:
        try:
            if claim_present_for_activation(backend, "seeddesk-host-install"):
                matched.append(backend)
        except (OSError, ActivationError, subprocess.SubprocessError):
            continue
    if len(matched) == 1:
        return matched[0]
    raise ActivationError("Could not uniquely identify this host's native package backend.")


def _dpkg_claim_status(claim: str) -> tuple[str, str] | None:
    result = _run_tool(["/usr/bin/dpkg-query", "-W", "-f=${db:Status-Abbrev}\t${Version}\n", claim])
    if result.returncode != 0:
        if "no packages found matching" in (result.stderr or "").lower():
            return None
        raise ActivationError(f"dpkg-query failed for {claim}: {result.stderr.strip()}")
    lines = [line for line in result.stdout.splitlines() if line]
    if len(lines) != 1:
        raise ActivationError(f"dpkg-query returned unexpected rows for {claim}")
    status, sep, version = lines[0].partition("\t")
    if not sep or len(status) != 3:
        raise ActivationError(f"dpkg-query returned malformed status for {claim}")
    return status, version


def live_claim_version(backend: str, claim: str) -> str | None:
    if backend == "dpkg":
        found = _dpkg_claim_status(claim)
        if found is None or found[0][1:] != "i ":
            return None
        if PACKAGE_VERSION.fullmatch(found[1]) is None:
            raise ActivationError(f"invalid dpkg version for {claim}")
        return found[1]
    if backend == "pacman":
        result = _run_tool(["/usr/bin/pacman", "-Q", "--", claim])
        if result.returncode == 1:
            missing_line = f"error: package '{claim}' was not found"
            err_lines = [line.strip() for line in (result.stderr or "").splitlines() if line.strip()]
            if err_lines and all(line == missing_line or line.startswith("warning:") for line in err_lines) and missing_line in err_lines:
                return None
            raise ActivationError(f"pacman -Q failed for {claim}: {result.stderr.strip()}")
        if result.returncode != 0:
            raise ActivationError(f"pacman -Q failed for {claim}: {result.stderr.strip()}")
        fields = result.stdout.strip().split()
        if len(fields) != 2 or fields[0] != claim or PACMAN_VERSION.fullmatch(fields[1]) is None:
            raise ActivationError(f"malformed pacman -Q output for {claim}")
        return fields[1]
    if backend == "dnf":
        result = _run_tool(["/usr/bin/rpm", "-q", f"--queryformat={RPM_EVR_FORMAT}", claim])
        if result.returncode == 1 and result.stdout.strip() == f"package {claim} is not installed" and not result.stderr.strip():
            return None
        if result.returncode != 0:
            raise ActivationError(f"rpm -q failed for {claim}: {result.stderr.strip()}")
        lines = [line for line in result.stdout.splitlines() if line]
        if len(lines) != 1 or RPM_VERSION.fullmatch(lines[0]) is None:
            raise ActivationError(f"malformed rpm -q output for {claim}")
        return lines[0]
    raise ActivationError(f"unsupported backend: {backend}")


def archive_evr_rpm(archive_name: str, state_dir: Path) -> str:
    result = _run_tool(["/usr/bin/rpm", "-qp", f"--queryformat={RPM_EVR_FORMAT}", "./" + archive_name],
                       cwd=state_dir, umask=0o022)
    if result.returncode != 0:
        raise ActivationError(f"rpm -qp failed for {archive_name}: {result.stderr.strip()}")
    evr = result.stdout.strip()
    if not evr or RPM_VERSION.fullmatch(evr) is None:
        raise ActivationError(f"invalid rpm archive EVR for {archive_name}")
    return evr


def archive_claim_version(backend: str, archive: Path) -> str:
    if backend == "dpkg":
        result = _run_tool(["/usr/bin/dpkg-deb", "--field", os.fspath(archive), "Version"])
        if result.returncode != 0:
            raise ActivationError(f"dpkg-deb could not read archive version: {result.stderr.strip()}")
        version = result.stdout.strip()
        if not version or PACKAGE_VERSION.fullmatch(version) is None:
            raise ActivationError(f"invalid dpkg archive version for {archive.name}")
        return version
    if backend == "pacman":
        versions = [line.removeprefix("pkgver = ") for line in _read_pkginfo(archive) if line.startswith("pkgver = ")]
        if len(versions) != 1 or PACMAN_VERSION.fullmatch(versions[0].strip()) is None:
            raise ActivationError(f"invalid pacman archive version for {archive.name}")
        return versions[0].strip()
    if backend == "dnf":
        return archive_evr_rpm(archive.name, archive.parent)
    raise ActivationError(f"unsupported backend: {backend}")


def _dnf_hold_patterns(versionlock: str, main_config: str) -> list[str]:
    patterns: list[str] = []
    for line in versionlock.splitlines():
        if line.startswith("Package name: "):
            pattern = line.removeprefix("Package name: ").split(" # ")[0].strip()
            if not pattern or any(ch.isspace() for ch in pattern):
                raise ActivationError("dnf returned an unrecognized versionlock entry")
            patterns.append(pattern)
    for line in main_config.splitlines():
        key, sep, value = line.partition("=")
        if sep and key.strip() in ("excludepkgs", "exclude"):
            patterns.extend(token for token in re.split(r"[,\s]+", value) if token)
    return patterns


def claim_present_for_activation(backend: str, claim: str) -> bool:
    """Return True if claim is present in the package DB (including dpkg half-configured/unpacked recovery)."""
    if backend == "dpkg":
        found = _dpkg_claim_status(claim)
        return found is not None and found[0][1] not in ("n", "c")
    return live_claim_version(backend, claim) is not None


def is_claim_held(backend: str, claim: str) -> bool:
    if backend == "dpkg":
        result = _run_tool(["/usr/bin/dpkg-query", "-W", "-f=${db:Status-Want}\t${db:Status-Status}\n", claim])
        if result.returncode != 0:
            if "no packages found matching" in (result.stderr or "").lower():
                return False
            raise ActivationError(f"dpkg-query hold check failed for {claim}: {result.stderr.strip()}")
        want, sep, status = result.stdout.strip().partition("\t")
        if not sep:
            raise ActivationError(f"dpkg-query hold check returned malformed output for {claim}")
        return want == "hold" and status not in ("not-installed", "config-files")
    if backend == "pacman":
        patterns = []
        for directive in ("IgnorePkg", "HoldPkg"):
            res = _run_tool(["/usr/bin/pacman-conf", directive])
            if res.returncode != 0:
                raise ActivationError(f"pacman-conf {directive} failed: {res.stderr.strip()}")
            patterns.extend(res.stdout.split())
        if any(fnmatch.fnmatchcase(claim, pattern) for pattern in patterns):
            return True
        groups_res = _run_tool(["/usr/bin/pacman-conf", "IgnoreGroup"])
        if groups_res.returncode != 0:
            raise ActivationError(f"pacman-conf IgnoreGroup failed: {groups_res.stderr.strip()}")
        groups = groups_res.stdout.split()
        if groups:
            qg = _run_tool(["/usr/bin/pacman", "-Qg"])
            if qg.returncode == 1 and not qg.stdout.strip() and not qg.stderr.strip():
                return False
            if qg.returncode != 0:
                raise ActivationError(f"pacman -Qg failed: {qg.stderr.strip()}")
            for line in qg.stdout.splitlines():
                fields = line.split()
                if len(fields) == 2 and fields[1] == claim and any(fnmatch.fnmatchcase(fields[0], pat) for pat in groups):
                    return True
        return False
    if backend == "dnf":
        vlock = _run_tool(["/usr/bin/dnf", "--quiet", "versionlock", "list"], umask=0o022)
        if vlock.returncode != 0:
            raise ActivationError(f"dnf versionlock list failed: {vlock.stderr.strip()}")
        dump = _run_tool(["/usr/bin/dnf", "--dump-main-config"], umask=0o022)
        if dump.returncode != 0:
            raise ActivationError(f"dnf --dump-main-config failed: {dump.stderr.strip()}")
        patterns = _dnf_hold_patterns(vlock.stdout, dump.stdout)
        return any(fnmatch.fnmatchcase(claim, pattern) for pattern in patterns)
    raise ActivationError(f"unsupported backend: {backend}")


def verify_owned_payload(backend: str, archive: Path, *, host: Path = Path("/"), owner: int = 0) -> None:
    names = check_archive(backend, archive)
    claim = archive.name.removesuffix(FORMATS[backend])
    for relative in sorted(names, key=lambda value: (len(Path(value).parts), value)):
        if relative.startswith("."):
            continue
        if relative.split("/")[0] not in ("usr", "etc"):
            raise ActivationError("The archived package payload leaves fixed system directories.")
        path = host / relative
        parent = _open_protected_dir(path.parent, owner=owner, anchor=host, create=False, missing_ok=True)
        os.close(parent)
        if not os.path.lexists(path):
            continue
        info = os.lstat(path)
        if stat.S_ISDIR(info.st_mode):
            d_fd = _open_protected_dir(path, owner=owner, anchor=host, create=False)
            os.close(d_fd)
            continue
        if not stat.S_ISREG(info.st_mode):
            raise ActivationError(f"Refusing to replace {path}: it is not a regular file.")
        if backend == "dpkg":
            cmd = ["/usr/bin/dpkg-query", "-S", "/" + relative]
        elif backend == "pacman":
            cmd = ["/usr/bin/pacman", "-Qqo", "--", "/" + relative]
        else:
            cmd = ["/usr/bin/rpm", "-qf", "--queryformat=%{NAME}\n", "/" + relative]
        res = _run_tool(cmd)
        if backend == "dpkg":
            owners = {
                line.partition(": ")[0].partition(":")[0]
                for line in res.stdout.splitlines()
                if line.partition(": ")[2] == "/" + relative
            }
        else:
            owners = set(res.stdout.splitlines())
        if res.returncode != 0 or owners != {claim}:
            raise ActivationError(f"Refusing to replace /{relative}: package owner is not {claim}.")


def parse_dpkg_simulation(stdout: str, target_claims: set[str]) -> None:
    planned = set()
    for line in stdout.splitlines():
        if line.startswith(("Remv ", "Purg ")):
            raise ActivationError(f"Refusing offline dpkg transaction with package removal: {line}")
        if line.startswith(("Inst ", "Conf ")):
            parts = line.split()
            if len(parts) < 2:
                raise ActivationError(f"Malformed apt-get simulation line: {line}")
            name = parts[1].partition(":")[0]
            if name not in target_claims:
                raise ActivationError(f"Refusing offline dpkg transaction affecting extra package: {name}")
            planned.add(name)
    if planned != target_claims:
        missing = sorted(target_claims - planned)
        raise ActivationError(f"Offline dpkg dry-run did not schedule all target claims: {', '.join(missing)}")


def parse_dnf_test_output(stdout: str, expected_claims: set[str]) -> None:
    section: str | None = None
    planned = set()
    for raw_line in stdout.splitlines():
        stripped = raw_line.strip()
        if not stripped:
            continue
        if stripped.startswith("Transaction Summary:"):
            break
        if stripped.startswith("Package ") and "Arch" in stripped and "Version" in stripped:
            continue
        if not raw_line[0].isspace() and stripped.endswith(":"):
            if stripped not in DNF_ALLOWED_HEADINGS:
                raise ActivationError(f"Refusing offline dnf transaction with unexpected section: {stripped}")
            section = stripped
            continue
        if section is None:
            if raw_line[0].isspace():
                raise ActivationError(f"Refusing offline dnf transaction with unexpected indented row: {stripped}")
            continue
        if raw_line[0].isspace() and stripped.startswith("replacing "):
            parts = stripped.split()
            if len(parts) < 2 or parts[1] not in expected_claims:
                raise ActivationError(f"Refusing offline dnf transaction replacing unexpected package: {stripped}")
            continue
        parts = stripped.split()
        if not parts:
            continue
        pkg = parts[0]
        if RPM_NAME.fullmatch(pkg) is None or pkg not in expected_claims:
            raise ActivationError(f"Refusing offline dnf transaction affecting extra package: {pkg}")
        planned.add(pkg)
    if planned != expected_claims:
        missing = sorted(expected_claims - planned)
        raise ActivationError(f"Offline dnf dry-run did not schedule exact target claims: {', '.join(missing)}")


class _PackageTransaction:
    interrupted: bool = False

    def interrupt(self, _signal, _frame):
        self.interrupted = True

    def run(self, command, **kwargs):
        if self.interrupted:
            raise KeyboardInterrupt
        try:
            kwargs.setdefault("env", TOOL_ENV)
            kwargs.setdefault("cwd", "/")
            kwargs["close_fds"] = True
            return subprocess.run(command, **kwargs)
        finally:
            if self.interrupted:
                raise KeyboardInterrupt


@contextmanager
def _package_transaction():
    """Let the native package manager handle Ctrl-C cleanly without Python SIGKILLing it."""
    transaction = _PackageTransaction()
    previous = signal.signal(signal.SIGINT, transaction.interrupt)
    try:
        yield transaction
    finally:
        signal.signal(signal.SIGINT, previous)


def _pacman_installed_reasons() -> dict[str, bool]:
    reasons = {}
    for option, explicit in (("-Qqe", True), ("-Qqd", False)):
        res = _run_tool(["/usr/bin/pacman", option])
        if res.returncode == 1 and not res.stdout.strip() and not res.stderr.strip():
            continue
        if res.returncode != 0:
            raise ActivationError(f"pacman {option} failed: {res.stderr.strip()}")
        for name in res.stdout.splitlines():
            if PACMAN_NAME.fullmatch(name) is None or name in reasons:
                raise ActivationError("pacman returned malformed install reasons")
            reasons[name] = explicit
    return reasons


def _pacman_restore_reasons(before: dict[str, bool], after: dict[str, bool], transaction: _PackageTransaction | None = None) -> None:
    runner = subprocess.run if transaction is None else transaction.run
    for explicit, option in ((False, "--asdeps"), (True, "--asexplicit")):
        changed = [
            name for name, was_explicit in before.items()
            if was_explicit == explicit and name in after and after[name] != explicit
        ]
        for offset in range(0, len(changed), 128):
            runner(
                ["/usr/bin/pacman", "-D", option, "--", *changed[offset:offset + 128]],
                stdin=subprocess.DEVNULL, env=TOOL_ENV, cwd="/", close_fds=True,
                check=True, umask=0o022,
            )


def _ensure_secure_run(*, host: Path = Path("/"), owner: int = 0) -> Path:
    run_dir = host / "run"
    fd = _open_protected_dir(run_dir, owner=owner, anchor=host, create=False)
    os.close(fd)
    return run_dir


def _ensure_traversable_state(state_dir: Path, archive_names: list[str], *, host: Path = Path("/"), owner: int = 0) -> None:
    for path, mode in (
        (host / "var/lib/seeddesk", 0o711),
        (host / "var/lib/seeddesk/root-states", 0o755),
        (state_dir, 0o755),
    ):
        fd = _open_protected_dir(path, owner=owner, anchor=host, create=False)
        try:
            if stat.S_IMODE(os.fstat(fd).st_mode) != mode:
                os.fchmod(fd, mode)
        finally:
            os.close(fd)
    state_fd = _open_protected_dir(state_dir, owner=owner, anchor=host, create=False)
    try:
        for name in archive_names:
            fd = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_CLOEXEC, dir_fd=state_fd)
            try:
                info = os.fstat(fd)
                if not stat.S_ISREG(info.st_mode) or info.st_uid != owner or info.st_nlink != 1:
                    raise ActivationError(f"unsafe archive file: {name}")
                if stat.S_IMODE(info.st_mode) != 0o644:
                    os.fchmod(fd, 0o644)
            finally:
                os.close(fd)
    finally:
        os.close(state_fd)


def _offline_precheck_and_install(
    backend: str,
    state_dir: Path,
    selected_claims: list[str],
    archive_names: list[str],
    write_pending,
    *,
    host: Path = Path("/"),
    owner: int = 0,
) -> None:
    target_set = set(selected_claims)
    rel_archives = ["./" + name for name in archive_names]
    if backend == "dpkg":
        run_dir = _ensure_secure_run(host=host, owner=owner)
        with tempfile.TemporaryDirectory(prefix="seeddesk-root-activate-", dir=os.fspath(run_dir)) as temp:
            temp_dir = Path(temp)
            os.chmod(temp_dir, 0o755)
            empty_sources = temp_dir / "sources.list"
            empty_parts = temp_dir / "sources.list.d"
            empty_parts.mkdir(mode=0o755)
            os.chmod(empty_parts, 0o755)
            empty_sources.write_bytes(b"")  # atomic-write: exempt temporary empty apt config in private /run dir
            os.chmod(empty_sources, 0o644)
            apt_opts = [
                "-o", f"Dir::Etc::sourcelist={empty_sources}",
                "-o", f"Dir::Etc::sourceparts={empty_parts}",
            ]
            sim = _run_tool(
                [
                    "/usr/bin/apt-get", *apt_opts, "--simulate", "install",
                    "--yes", "--no-download", "--no-remove", "--allow-downgrades", "--reinstall",
                    *rel_archives,
                ],
                cwd=state_dir,
                umask=0o022,
            )
            if sim.returncode != 0:
                raise ActivationError(f"Offline apt-get dry-run failed: {(sim.stderr or sim.stdout).strip()}")
            parse_dpkg_simulation(sim.stdout, target_set)
            write_pending()
            with _package_transaction() as transaction:
                res = transaction.run(
                    [
                        "/usr/bin/apt-get", "-o", "DPkg::Lock::Timeout=600", *apt_opts, "install",
                        "--yes", "--no-download", "--no-remove", "--allow-downgrades", "--reinstall",
                        *rel_archives,
                    ],
                    stdin=subprocess.DEVNULL, env=TOOL_ENV, cwd=state_dir,
                    close_fds=True, check=False, umask=0o022,
                )
            if res.returncode != 0:
                raise ActivationError(f"Offline apt-get install failed with exit code {res.returncode}.")
        return

    if backend == "pacman":
        dependencies = []
        seen = set()
        for name in archive_names:
            for line in _read_pkginfo(state_dir / name):
                if line.startswith("depend = "):
                    spec = line.removeprefix("depend = ").strip()
                    if not spec or spec in target_set or spec in seen:
                        continue
                    seen.add(spec)
                    dependencies.append(spec)
        if dependencies:
            check = _run_tool(["/usr/bin/pacman", "-T", "--", *dependencies], cwd=state_dir, umask=0o022)
            if check.returncode != 0:
                missing = ", ".join(check.stdout.splitlines()) or check.stderr.strip()
                raise ActivationError(f"Archived pacman dependencies are not satisfied on this host: {missing}")
        before = _pacman_installed_reasons()
        write_pending()
        failure: BaseException | None = None
        try:
            with _package_transaction() as transaction:
                res = transaction.run(
                    ["/usr/bin/pacman", "-U", "--noconfirm", "--", *rel_archives],
                    stdin=subprocess.DEVNULL, env=TOOL_ENV, cwd=state_dir,
                    close_fds=True, check=False, umask=0o022,
                )
            if res.returncode != 0:
                raise ActivationError(f"Offline pacman -U failed with exit code {res.returncode}.")
        except BaseException as error:
            failure = error
            raise
        finally:
            try:
                with _package_transaction() as restore_tx:
                    _pacman_restore_reasons(before, _pacman_installed_reasons(), restore_tx)
            except BaseException as restore_error:
                print(
                    f"SeedDesk warning: package reasons could not be restored: {restore_error}",
                    file=sys.stderr,
                )
                if failure is not None:
                    failure.add_note(f"Package reasons could not be restored: {restore_error}")
                else:
                    raise
        return

    if backend == "dnf":
        run_dir = _ensure_secure_run(host=host, owner=owner)
        changed_claims: list[str] = []
        changed_archives: list[str] = []
        same_claims: list[str] = []
        same_archives: list[str] = []
        for claim, filename in zip(selected_claims, archive_names):
            installed_evr = live_claim_version("dnf", claim)
            target_evr = archive_evr_rpm(filename, state_dir)
            if installed_evr is not None and installed_evr == target_evr:
                same_claims.append(claim)
                same_archives.append("./" + filename)
            else:
                changed_claims.append(claim)
                changed_archives.append("./" + filename)
        with tempfile.TemporaryDirectory(prefix="seeddesk-root-activate-", dir=os.fspath(run_dir)) as temp:
            temp_dir = Path(temp)
            os.chmod(temp_dir, 0o755)
            empty_conf = temp_dir / "dnf.conf"
            empty_repos = temp_dir / "repos.d"
            empty_repos.mkdir(mode=0o755)
            os.chmod(empty_repos, 0o755)
            empty_conf.write_bytes(b"[main]\n")  # atomic-write: exempt temporary empty dnf config in private /run dir
            os.chmod(empty_conf, 0o644)
            base_cmd = [
                "/usr/bin/dnf",
                f"--config={empty_conf}",
                f"--setopt=reposdir={empty_repos}",
                "--cacheonly",
            ]
            steps = []
            if changed_archives:
                steps.append((set(changed_claims), ["install", "--assumeyes", "--allow-downgrade", *changed_archives]))
            if same_archives:
                steps.append((set(same_claims), ["reinstall", "--assumeyes", *same_archives]))
            for expected_set, args in steps:
                dry = _run_tool(
                    [*base_cmd, "--setopt=tsflags=test", *args],
                    cwd=state_dir,
                    env={**TOOL_ENV, "DNF5_FORCE_COLUMNS": "512"},
                    umask=0o022,
                )
                if dry.returncode != 0:
                    raise ActivationError(f"Offline dnf dry-run failed: {(dry.stderr or dry.stdout).strip()}")
                parse_dnf_test_output(dry.stdout, expected_set)
            write_pending()
            with _package_transaction() as transaction:
                for _, args in steps:
                    res = transaction.run(
                        [*base_cmd, *args],
                        stdin=subprocess.DEVNULL, env=TOOL_ENV, cwd=state_dir,
                        close_fds=True, check=False, umask=0o022,
                    )
                    if res.returncode != 0:
                        raise ActivationError(f"Offline dnf transaction failed with exit code {res.returncode}.")
        return

    raise ActivationError(f"Unsupported backend: {backend}")


def _userns_profile_loaded(host: Path) -> bool:
    profiles_path = host / APPARMOR_PROFILES_PATH.lstrip("/")
    try:
        return any(
            line.startswith(USERNS_PROFILE_NAME + " (")
            for line in profiles_path.read_text(encoding="utf-8", errors="replace").splitlines()
        )
    except OSError:
        return False


def ensure_userns_profile(*, host: Path = Path("/"), owner: int = 0) -> None:
    enabled_path = host / APPARMOR_ENABLED_PARAMETER.lstrip("/")
    try:
        if enabled_path.read_text(encoding="utf-8", errors="replace").strip() != APPARMOR_ENABLED_VALUE:
            return
    except FileNotFoundError:
        return
    if _userns_profile_loaded(host):
        return
    profile = host / USERNS_PROFILE_PATH.lstrip("/")
    _check_protected_regular(
        profile, f"SeedDesk AppArmor profile {USERNS_PROFILE_PATH} is missing or unprotected.", host=host, owner=owner
    )
    parser = next((str(host / c.lstrip("/")) for c in APPARMOR_PARSERS if os.path.lexists(host / c.lstrip("/"))), None)
    if parser is None:
        raise ActivationError("AppArmor parser is missing; cannot reload seeddesk-host-userns.")
    _check_protected_regular(Path(parser), "AppArmor parser is unprotected.", host=host, owner=owner)
    res = _run_tool([parser, "--replace", "--skip-cache", str(profile)], timeout=300, umask=0o022)
    if res.returncode != 0 or not _userns_profile_loaded(host):
        detail = res.stderr.strip() if res.stderr else "profile not loaded after parser exit"
        raise ActivationError(f"Could not load SeedDesk AppArmor profile: {detail}")


def _run_fixed_spawner(arguments: list[str], *, uid: int | None = None, check: bool = True, host: Path = Path("/"), owner: int = 0):
    spawner = host / SPAWNER.lstrip("/")
    _check_protected_regular(spawner, "Installed seeddesk-spawner is missing or unprotected.", host=host, owner=owner)
    env = {"PATH": "/usr/bin:/bin", "LC_ALL": "C"}
    if uid is not None:
        env["SUDO_UID"] = str(uid)
    return subprocess.run(
        [str(spawner), *arguments],
        stdin=subprocess.DEVNULL, env=env, cwd="/", close_fds=True, check=check, timeout=300, umask=0o022,
    )


def _refresh_existing_heartbeat(root_state_id: str, *, host: Path = Path("/"), owner: int = 0) -> None:
    hb_dir = host / HEARTBEATS_DIR.lstrip("/")
    dir_fd = _open_protected_dir(hb_dir, mode=0o700, owner=owner, anchor=host, create=True)
    try:
        if os.fstat(dir_fd).st_mode & 0o077:
            os.fchmod(dir_fd, 0o700)
        lock_fd = os.open(
            HEARTBEATS_LOCK,
            os.O_RDWR | os.O_CREAT | os.O_NOFOLLOW | os.O_CLOEXEC,
            0o600,
            dir_fd=dir_fd,
        )
        locked = False
        try:
            info = os.fstat(lock_fd)
            if not stat.S_ISREG(info.st_mode) or info.st_uid != owner or info.st_nlink != 1:
                raise ActivationError("unsafe heartbeats.lock")
            if stat.S_IMODE(info.st_mode) != 0o600:
                os.fchmod(lock_fd, 0o600)
            if owner == 0:
                os.fchown(lock_fd, 0, 0)
            fcntl.flock(lock_fd, fcntl.LOCK_EX)
            locked = True
            try:
                hb_fd = os.open(
                    HEARTBEATS_FILE,
                    os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC,
                    dir_fd=dir_fd,
                )
            except FileNotFoundError:
                return
            with os.fdopen(hb_fd, "rb") as source:
                hb_info = os.fstat(source.fileno())
                if (
                    not stat.S_ISREG(hb_info.st_mode)
                    or hb_info.st_uid != owner
                    or hb_info.st_nlink != 1
                    or hb_info.st_mode & 0o077
                    or hb_info.st_size > MAX_METADATA_BYTES
                ):
                    raise ActivationError("unsafe heartbeats-v1.json")
                raw = source.read(MAX_METADATA_BYTES + 1)
            if len(raw) > MAX_METADATA_BYTES:
                raise ActivationError("oversized heartbeats-v1.json")
            document = json.loads(raw, object_pairs_hook=_unique_object)
            if (
                not isinstance(document, dict)
                or set(document) != {"version", "states"}
                or type(document["version"]) is not int
                or document["version"] != 1
                or not isinstance(document["states"], dict)
                or len(document["states"]) > MAX_HEARTBEAT_STATES
            ):
                raise ActivationError("malformed heartbeats-v1.json")
            existing = document["states"].get(root_state_id)
            if (
                not isinstance(existing, dict)
                or not isinstance(existing.get("first_ran_at"), str)
                or not existing["first_ran_at"]
            ):
                # Never promote an unconfirmed root state on switch alone.
                return
            now = datetime.now(timezone.utc).strftime("%Y-%m-%dT%H:%M:%SZ")
            document["states"][root_state_id] = {
                "first_ran_at": existing["first_ran_at"],
                "last_ran_at": now,
            }
            payload = (json.dumps(document, sort_keys=True, separators=(",", ":")) + "\n").encode("utf-8")
            _write_file_at(dir_fd, HEARTBEATS_FILE, payload, 0o600, owner=owner)
        finally:
            try:
                if locked:
                    fcntl.flock(lock_fd, fcntl.LOCK_UN)
            finally:
                os.close(lock_fd)
    finally:
        os.close(dir_fd)


def _verify_manifest_entries(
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
            raise ActivationError(f"Malformed {label} metadata for {filename}.")
        digest, size = _file_digest_and_size(
            state_dir / filename, max_bytes=max_bytes, owner=owner, anchor=anchor, executable=executable
        )
        if digest != meta["sha256"] or size != meta["bytes"]:
            raise ActivationError(f"Archived {filename} failed integrity verification.")


def verify_state_directory(root_state_id: str, *, host: Path = Path("/"), owner: int = 0) -> tuple[Path, dict]:
    state_dir = host / ROOT_STATES.lstrip("/") / root_state_id
    dir_fd = _open_protected_dir(state_dir, owner=owner, anchor=host, create=False)
    os.close(dir_fd)
    raw = _read_protected_file(state_dir / "state.json", max_bytes=MAX_METADATA_BYTES, owner=owner, anchor=host)
    state = json.loads(raw, object_pairs_hook=_unique_object)
    expected_keys = {"version", "root_state_id", "backend", "installed_at", "claim_versions", "archives", "maintenance"}
    if (
        not isinstance(state, dict)
        or set(state) != expected_keys
        or type(state["version"]) is not int
        or state["version"] != 1
        or state["root_state_id"] != root_state_id
        or state["backend"] not in FORMATS
        or not isinstance(state["installed_at"], str)
        or not state["installed_at"]
        or not isinstance(state["claim_versions"], dict)
        or not isinstance(state["archives"], dict)
        or not isinstance(state["maintenance"], dict)
    ):
        raise ActivationError("Archived root state metadata is malformed.")
    backend = state["backend"]
    ext = FORMATS[backend]
    allowed_archives = {claim + ext: claim for claim in CLAIMS}
    if ("seeddesk-host-install" + ext) not in state["archives"] or set(state["archives"]) - set(allowed_archives):
        raise ActivationError("Archived root state archive list is invalid.")
    expected_claims = {allowed_archives[name] for name in state["archives"]}
    if set(state["claim_versions"]) != expected_claims or not all(
        isinstance(version, str) and bool(version) for version in state["claim_versions"].values()
    ):
        raise ActivationError("Archived root state claim_versions disagrees with archives.")
    _verify_manifest_entries(
        state_dir, state["archives"], max_bytes=MAX_ARCHIVE_BYTES, label="archive", owner=owner, anchor=host
    )
    for filename in state["archives"]:
        claim = allowed_archives[filename]
        if state["claim_versions"][claim] != archive_claim_version(backend, state_dir / filename):
            raise ActivationError(f"Archived {filename} version disagrees with state.json.")
    if set(state["maintenance"]) != {"seeddeskctl-root", "seeddeskctl-account"}:
        raise ActivationError("Archived maintenance metadata is incomplete.")
    _verify_manifest_entries(
        state_dir,
        state["maintenance"],
        max_bytes=MAX_MAINTENANCE_BYTES,
        label="maintenance",
        owner=owner,
        anchor=host,
        executable=True,
    )
    if _compute_root_state_id(backend, state["archives"], state["maintenance"]) != root_state_id:
        raise ActivationError("Archived root_state_id does not match its verified contents.")
    return state_dir, state


def _live_maintenance_matches(expected: dict, *, host: Path = Path("/"), owner: int = 0) -> bool:
    for name, path in (
        ("seeddeskctl-root", host / MAINTENANCE_ROOT.lstrip("/")),
        ("seeddeskctl-account", host / MAINTENANCE_ACCOUNT.lstrip("/")),
    ):
        try:
            digest, size = _file_digest_and_size(
                path, max_bytes=MAX_MAINTENANCE_BYTES, owner=owner, anchor=host, executable=True
            )
        except (OSError, ActivationError):
            return False
        if digest != expected[name]["sha256"] or size != expected[name]["bytes"]:
            return False
    return True


def _publish_archived_maintenance(state_dir: Path, expected: dict, *, host: Path = Path("/"), owner: int = 0) -> None:
    maint_dir = host / "var/lib/seeddesk/maintenance"
    m_fd = _open_protected_dir(maint_dir, mode=0o711, owner=owner, anchor=host, create=True)
    try:
        if stat.S_IMODE(os.fstat(m_fd).st_mode) != 0o711:
            os.fchmod(m_fd, 0o711)
    finally:
        os.close(m_fd)
    for src_name, dst_path in (
        ("seeddeskctl-account", host / MAINTENANCE_ACCOUNT.lstrip("/")),
        ("seeddeskctl-root", host / MAINTENANCE_ROOT.lstrip("/")),
    ):
        data = _read_protected_file(
            state_dir / src_name,
            max_bytes=MAX_MAINTENANCE_BYTES,
            owner=owner,
            anchor=host,
            executable=True,
        )
        if not data.startswith(b"\x7fELF"):
            raise ActivationError(f"Archived {src_name} is not an ELF executable.")
        if hashlib.sha256(data).hexdigest() != expected[src_name]["sha256"] or len(data) != expected[src_name]["bytes"]:
            raise ActivationError(f"Archived {src_name} changed during publication.")
        _atomic_write(dst_path, data, 0o555, owner=owner, anchor=host)
    role_data = (json.dumps({"version": 1, "sha256": expected["seeddeskctl-root"]["sha256"]}) + "\n").encode("ascii")
    _atomic_write(host / MAINTENANCE_ROLE.lstrip("/"), role_data, 0o600, owner=owner, anchor=host)


def _refresh_existing_heartbeat_best_effort(root_state_id: str, *, host: Path = Path("/"), owner: int = 0) -> None:
    try:
        _refresh_existing_heartbeat(root_state_id, host=host, owner=owner)
    except (ActivationError, ValueError, OSError) as error:
        print(
            f"SeedDesk warning: root state {root_state_id[:12]} is active, "
            f"but its heartbeat timestamp could not be refreshed: {error}",
            file=sys.stderr,
            flush=True,
        )


def activate(root_state_id: str, installed_uid: int, *, host: Path = Path("/"), owner: int = 0,
             lock_path: Path | None = None) -> None:
    resolved_lock = Path(OPERATION_LOCK) if lock_path is None else lock_path
    with hold_operation_lock(installed_uid, lock_path=resolved_lock, owner=owner):
        state_dir, state = verify_state_directory(root_state_id, host=host, owner=owner)
        backend = state["backend"]
        host_backend = detect_host_backend()
        if host_backend != backend:
            raise ActivationError(f"Archived root state backend {backend!r} disagrees with host backend {host_backend!r}.")
        ext = FORMATS[backend]
        selected_claims = ["seeddesk-host-install"]
        archive_names = ["seeddesk-host-install" + ext]
        dev_archive = "seeddesk-host-development" + ext
        if dev_archive in state["archives"] and claim_present_for_activation(backend, "seeddesk-host-development"):
            selected_claims.append("seeddesk-host-development")
            archive_names.append(dev_archive)

        # Read and verify current-root-state-id consistently: refuse any damaged or
        # untrusted record (including symlinks, wrong owner/mode, or malformed content)
        # before modifying packages; allow absent (pre-feature), pending (recovery), or valid 64-hex.
        current_path = host / CURRENT_ROOT_STATE_ID.lstrip("/")
        try:
            current_raw = _read_protected_file(current_path, max_bytes=128, owner=owner, anchor=host, exact_mode=0o644)
        except FileNotFoundError:
            current_raw = None
        except OSError as error:
            raise ActivationError(
                f"SeedDesk's {CURRENT_ROOT_STATE_ID} is damaged or untrusted ({error}); "
                "inspect it or run sudo make run-fast."
            ) from error
        if current_raw is not None and current_raw != b"pending\n":
            if (
                len(current_raw) != 65
                or not current_raw.endswith(b"\n")
                or HEX64.fullmatch(current_raw[:64].decode("ascii", "ignore")) is None
            ):
                raise ActivationError(
                    f"SeedDesk's {CURRENT_ROOT_STATE_ID} is malformed; inspect it or run sudo make run-fast."
                )
        if current_raw == (root_state_id + "\n").encode("ascii"):
            if (
                all(live_claim_version(backend, claim) == state["claim_versions"].get(claim) for claim in selected_claims)
                and _live_maintenance_matches(state["maintenance"], host=host, owner=owner)
            ):
                _refresh_existing_heartbeat_best_effort(root_state_id, host=host, owner=owner)
                return

        for claim in selected_claims:
            if is_claim_held(backend, claim):
                raise ActivationError(f"Refusing root-state activation: package {claim} is held.")

        for name in archive_names:
            verify_owned_payload(backend, state_dir / name, host=host, owner=owner)

        _ensure_traversable_state(state_dir, archive_names, host=host, owner=owner)

        def write_current_state(payload: bytes) -> None:
            parent = _open_protected_dir(current_path.parent, mode=0o711, owner=owner, anchor=host, create=True)
            os.close(parent)
            _atomic_write(current_path, payload, 0o644, owner=owner, anchor=host)

        _offline_precheck_and_install(
            backend,
            state_dir,
            selected_claims,
            archive_names,
            lambda: write_current_state(b"pending\n"),
            host=host,
            owner=owner,
        )
        _publish_archived_maintenance(state_dir, state["maintenance"], host=host, owner=owner)
        ensure_userns_profile(host=host, owner=owner)
        _run_fixed_spawner(["--publish-unlock-policy"], uid=installed_uid, check=True, host=host, owner=owner)
        reconciled = _run_fixed_spawner(["--reconcile-background-work"], check=False, host=host, owner=owner)
        if reconciled.returncode != 0:
            print(
                "SeedDesk warning: background work keeps its earlier limits until it next starts.",
                file=sys.stderr,
                flush=True,
            )
        write_current_state((root_state_id + "\n").encode("ascii"))
        _refresh_existing_heartbeat_best_effort(root_state_id, host=host, owner=owner)


def main(arguments: list[str] | None = None) -> int:
    try:
        installed_uid = authorize_caller()
        root_state_id = parse_arguments(sys.argv[1:] if arguments is None else arguments)
        activate(root_state_id, installed_uid)
        return 0
    except (ActivationError, ValueError, OSError, subprocess.SubprocessError, tarfile.TarError, lzma.LZMAError, EOFError) as error:
        print(f"seeddesk root-state-activate: {error}", file=sys.stderr)
        return 1


if __name__ == "__main__":
    raise SystemExit(main())
