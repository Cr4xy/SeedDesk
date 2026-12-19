"""Bounded byte handoff. Only the account opens a source artifact pathname.

The root receiver creates fresh private staging and gives native tools only
its own verified files. Names are the fixed recipe's labels, never paths.
"""
from __future__ import annotations

import hashlib
import json
import lzma
import os
from pathlib import Path, PurePosixPath
import re
import stat
import signal
import struct
import subprocess
import tarfile
import tempfile

MAX_FILES = 4
MAX_FILE_BYTES = 512 * 1024 * 1024
MAX_HEADER_BYTES = 1024
MAX_MEMBERS = 8192
MAX_UNPACKED_BYTES = 512 * 1024 * 1024
CLAIMS = ("seeddesk-host-install", "seeddesk-host-development")
FORMATS = {"dpkg": ".deb", "pacman": ".pkg.tar.xz", "dnf": ".rpm"}
RPM_LEAD = b"\xed\xab\xee\xdb"
RPM_HEADER = b"\x8e\xad\xe8\x01\x00\x00\x00\x00"
RPM_HEADER_BYTES = 1024 * 1024
RPM_TAGS = {"name": 1000, "payload_format": 1124, "payload_compressor": 1125}


def archive_names(backend):
    return tuple(name + FORMATS[backend] for name in CLAIMS)


def unique_object(pairs, *, label="transfer field"):
    result = {}
    for key, value in pairs:
        if key in result:
            raise ValueError(f"duplicate {label}")
        result[key] = value
    return result


def _header(source):
    raw = source.readline(MAX_HEADER_BYTES + 1)
    if not raw.endswith(b"\n") or len(raw) > MAX_HEADER_BYTES:
        raise ValueError("incomplete or oversized artifact header")
    record = json.loads(raw, object_pairs_hook=unique_object)
    if not isinstance(record, dict):
        raise ValueError("artifact header must be an object")
    return record


def send_file(path, name, output):
    descriptor = os.open(path, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC)
    with os.fdopen(descriptor, "rb") as source:
        before = os.fstat(source.fileno())
        if not stat.S_ISREG(before.st_mode) or before.st_nlink != 1 or not 0 < before.st_size <= MAX_FILE_BYTES:
            raise ValueError("the prepared artifact must be one bounded regular file")
        # Read this opened inode once. A second pathname lookup could substitute
        # bytes after the digest check, including while the package manager waits.
        with tempfile.TemporaryFile() as pinned:
            digest = hashlib.sha256()
            remaining = before.st_size
            while remaining:
                block = source.read(min(remaining, 1024 * 1024))
                if not block:
                    raise ValueError("prepared artifact changed while being opened")
                digest.update(block)
                pinned.write(block)
                remaining -= len(block)
            after = os.fstat(source.fileno())
            if source.read(1) or (before.st_size, before.st_mtime_ns, before.st_ctime_ns) != (
                    after.st_size, after.st_mtime_ns, after.st_ctime_ns):
                raise ValueError("prepared artifact changed while being opened")
            output.write(json.dumps({"version": 1, "name": name, "size": before.st_size,
                "sha256": digest.hexdigest()}, separators=(",", ":")).encode() + b"\n")
            pinned.seek(0)
            while block := pinned.read(1024 * 1024):
                output.write(block)


def finish(output):
    output.write(b'{"version":1,"end":true}\n')
    output.flush()


def receive(source, directory, allowed, *, owner=0, max_files=MAX_FILES, max_bytes=MAX_FILES * MAX_FILE_BYTES):
    """Receive into an already-opened recipe's private staging directory.

    The only pathname assembled from a header is an exact fixed allowed label.
    Production supplies root-owned staging; scratch tests supply their own UID.
    No account pathname, executable or archive is opened by the receiver.
    """
    directory = Path(directory)
    metadata = directory.lstat()
    if not stat.S_ISDIR(metadata.st_mode) or metadata.st_uid != owner or metadata.st_mode & 0o077:
        raise ValueError("artifact staging must be a private owned directory")
    descriptor = os.open(directory, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC)
    paths = []
    try:
        held = os.fstat(descriptor)
        if (held.st_dev, held.st_ino) != (metadata.st_dev, metadata.st_ino):
            raise ValueError("artifact staging changed")
        seen = set()
        total = 0
        while True:
            header = _header(source)
            if header == {"version": 1, "end": True}:
                if type(header["version"]) is not int or type(header["end"]) is not bool:
                    raise ValueError("invalid artifact terminator")
                break
            if (set(header) != {"version", "name", "size", "sha256"}
                    or type(header["version"]) is not int or header["version"] != 1
                    or not isinstance(header["name"], str)
                    or header["name"] not in allowed or header["name"] in seen
                    or type(header["size"]) is not int or not 0 < header["size"] <= MAX_FILE_BYTES
                    or not isinstance(header["sha256"], str)
                    or re.fullmatch(r"[0-9a-f]{64}", header["sha256"]) is None
                    or len(seen) >= max_files):
                raise ValueError("invalid artifact transfer")
            total += header["size"]
            if total > max_bytes:
                raise ValueError("artifact transfer exceeds its total bound")
            name = header["name"]
            if not isinstance(name, str) or Path(name).name != name or name in ("", ".", ".."):
                raise ValueError("artifact labels cannot be paths")
            temporary = "." + name + ".incoming"
            output = os.open(temporary, os.O_WRONLY | os.O_CREAT | os.O_EXCL | os.O_NOFOLLOW | os.O_CLOEXEC,
                             0o600, dir_fd=descriptor)
            try:
                digest = hashlib.sha256()
                with os.fdopen(output, "wb") as target:  # atomic-write: exempt unpublished create-new inode
                    os.fchmod(target.fileno(), 0o600)
                    if owner == 0:
                        os.fchown(target.fileno(), 0, 0)
                    remaining = header["size"]
                    while remaining:
                        block = source.read(min(remaining, 1024 * 1024))
                        if not block:
                            raise ValueError("incomplete artifact bytes")
                        target.write(block)
                        digest.update(block)
                        remaining -= len(block)
                    if digest.hexdigest() != header["sha256"]:
                        raise ValueError("artifact bytes did not match their digest")
                    target.flush()
                    os.fsync(target.fileno())
                # Every accepted output is a new regular inode. Publish only
                # after hashing all bytes, with permissions independent of umask.
                os.link(temporary, name, src_dir_fd=descriptor, dst_dir_fd=descriptor,
                        follow_symlinks=False)
                paths.append(directory / name)
                os.unlink(temporary, dir_fd=descriptor)
                os.fsync(descriptor)
                seen.add(name)
            finally:
                try:
                    os.unlink(temporary, dir_fd=descriptor)
                except FileNotFoundError:
                    pass
        return tuple(paths)
    except BaseException:
        for path in paths:
            os.unlink(path.name, dir_fd=descriptor)
        raise
    finally:
        os.close(descriptor)


def check_members(source, *, allow_empty=False):
    """Validate an opened native payload without extracting a pathname.

    Native archives contain only root-owned regular files and directories.
    Links, special files, duplicate paths, writeable privileged files, set-ID
    modes, parent traversal and decompression beyond the fixed bounds refuse.
    """
    names = set()
    unpacked = 0
    for member in source:
        name = member.name.removeprefix("./").rstrip("/")
        if name == "." and member.isdir():
            continue
        path = PurePosixPath(name)
        if (not name or path.is_absolute() or ".." in path.parts or "\\" in name
                or any(part in ("", ".") for part in name.split("/"))
                or name in names or len(names) >= MAX_MEMBERS
                or not (member.isfile() or member.isdir())
                or member.uid != 0 or member.gid != 0
                or member.mode & 0o7022):
            raise ValueError("native package contains an unsafe entry")
        names.add(name)
        if member.isfile():
            unpacked += member.size
            if member.size < 0 or unpacked > MAX_UNPACKED_BYTES:
                raise ValueError("native package exceeds its unpacked bound")
            # Consume each member so compressed readers cannot postpone an
            # archive corruption until the root package transaction has begun.
            contents = source.extractfile(member)
            if contents is None:
                raise ValueError("native package lacks its declared file bytes")
            with contents:
                remaining = member.size
                while remaining:
                    block = contents.read(min(remaining, 1024 * 1024))
                    if not block:
                        raise ValueError("native package has truncated file bytes")
                    remaining -= len(block)
    if not names and not allow_empty:
        raise ValueError("native package has no entries")
    return names


def read_pacman_pkginfo(path, *, max_bytes=MAX_HEADER_BYTES * 64):
    with tarfile.open(path, "r:xz") as archive:
        metadata = archive.extractfile(".PKGINFO")
        if metadata is None:
            raise ValueError("native package lacks its metadata")
        raw = metadata.read(max_bytes + 1)
        if len(raw) > max_bytes:
            raise ValueError("the native package metadata exceeds its bound")
        return raw.decode("utf-8")


def check_pacman(path):
    with lzma.LZMAFile(path, "rb") as compressed:
        with tarfile.open(fileobj=BoundedReader(compressed), mode="r|") as source:
            names = check_members(source)
    if ".PKGINFO" not in names:
        raise ValueError("native package lacks its metadata")
    expected = Path(path).name.removesuffix(FORMATS["pacman"])
    declared = [line.removeprefix("pkgname = ") for line in read_pacman_pkginfo(path).splitlines()
                if line.startswith("pkgname = ")]
    if declared != [expected] or expected not in CLAIMS:
        raise ValueError("the native archive does not name its fixed SeedDesk claim")
    return names


def check_debian(path):
    """Accept only the package builder's three-member Debian archive recipe."""
    members = {}
    with open(path, "rb") as archive:
        if archive.read(8) != b"!<arch>\n":
            raise ValueError("the Debian package has no archive header")
        while header := archive.read(60):
            if len(header) != 60 or header[58:] != b"`\n":
                raise ValueError("the Debian package has an invalid member header")
            name = header[:16].decode("ascii").strip().removesuffix("/")
            size = int(header[48:58])
            if name not in ("debian-binary", "control.tar.gz", "data.tar.gz", "control.tar.xz", "data.tar.xz", "control.tar.zst", "data.tar.zst") or name in members or not 0 < size <= MAX_FILE_BYTES:
                raise ValueError("the Debian package has an unsupported member")
            data = archive.read(size)
            if len(data) != size or (size % 2 and archive.read(1) != b"\n"):
                raise ValueError("the Debian package has incomplete member bytes")
            members[name] = data
    controls = [name for name in members if name.startswith("control.tar.")]
    payloads = [name for name in members if name.startswith("data.tar.")]
    if members.get("debian-binary") != b"2.0\n" or len(controls) != 1 or len(payloads) != 1 or len(members) != 3:
        raise ValueError("the Debian package is incomplete")
    expected = Path(path).name.removesuffix(FORMATS["dpkg"])
    metadata = subprocess.run(["/usr/bin/dpkg-deb", "--field", os.fspath(path), "Package"],
                              stdin=subprocess.DEVNULL, capture_output=True, text=True,
                              env={"PATH":"/usr/bin:/bin", "LC_ALL":"C"}, cwd="/", close_fds=True, timeout=60)
    if metadata.returncode or metadata.stdout.strip() != expected or expected not in CLAIMS:
        raise ValueError("the Debian archive does not name its fixed SeedDesk claim")
    result = set()
    for name in (*controls, *payloads):
        # The host's fixed decoder supports its native dpkg compression recipe,
        # including zstd. Read bounded tar bytes; never extract any pathname.
        option = "--ctrl-tarfile" if name in controls else "--fsys-tarfile"
        decoder = subprocess.Popen(["/usr/bin/dpkg-deb", option, os.fspath(path)],
                                   stdin=subprocess.DEVNULL, stdout=subprocess.PIPE, close_fds=True,
                                   env={"PATH":"/usr/bin:/bin", "LC_ALL":"C"}, cwd="/", start_new_session=True)
        try:
            bounded = BoundedReader(decoder.stdout)
            with tarfile.open(fileobj=bounded, mode="r|") as source:
                names = check_members(source)
            while bounded.read(65536):
                pass
            if name in controls and "control" not in names:
                raise ValueError("the Debian package lacks its control metadata")
            if name in payloads:
                result = names
            if decoder.wait(timeout=60):
                raise ValueError("the Debian package could not be decoded")
        finally:
            decoder.stdout.close()
            try:
                os.killpg(decoder.pid, signal.SIGKILL)
            except ProcessLookupError:
                pass
            decoder.wait()
    return result


def _rpm_header(source):
    """One rpm header structure: its index entries by tag and its data store."""
    if source.read(8) != RPM_HEADER:
        raise ValueError("the rpm package has no header")
    counts = source.read(8)
    if len(counts) != 8:
        raise ValueError("the rpm package has a truncated header")
    entries, length = struct.unpack(">II", counts)
    if not 0 < entries <= MAX_MEMBERS or not 0 < length <= RPM_HEADER_BYTES:
        raise ValueError("the rpm package header exceeds its bound")
    index = source.read(16 * entries)
    data = source.read(length)
    if len(index) != 16 * entries or len(data) != length:
        raise ValueError("the rpm package has a truncated header")
    tags = {}
    for offset in range(0, len(index), 16):
        tag, kind, position, count = struct.unpack(">IIiI", index[offset:offset + 16])
        tags[tag] = (kind, position, count)
    return tags, data, 16 + 16 * entries + length


def _rpm_string(tags, data, tag):
    kind, position, _count = tags.get(tag, (None, -1, 0))
    if kind != 6 or not 0 <= position < len(data):
        raise ValueError("the rpm package lacks its metadata")
    end = data.find(b"\0", position)
    if end < 0:
        raise ValueError("the rpm package has unterminated metadata")
    return data[position:end].decode("utf-8")


class CpioMember:
    def __init__(self, name, mode, uid, gid, size):
        self.name, self.uid, self.gid, self.size = name, uid, gid, size
        self.kind = stat.S_IFMT(mode)
        self.mode = mode & 0o7777

    def isfile(self):
        return self.kind == stat.S_IFREG

    def isdir(self):
        return self.kind == stat.S_IFDIR


class CpioArchive:
    """Members of a newc ("070701") cpio stream, as tarfile yields them; file
    bytes are read in sequence and never extracted to a pathname."""

    def __init__(self, source):
        self.source = source
        self.pending = 0

    def _read(self, count):
        block = self.source.read(count)
        if len(block) != count:
            raise ValueError("the rpm payload is truncated")
        return block

    def _skip(self):
        while self.pending:
            self.pending -= len(self._read(min(self.pending, 1024 * 1024)))

    def __iter__(self):
        while True:
            self._skip()
            header = self._read(110)
            if header[:6] != b"070701":
                raise ValueError("the rpm payload is not a newc cpio archive")
            try:
                fields = [int(header[6 + 8 * index:14 + 8 * index], 16) for index in range(13)]
            except ValueError as error:
                raise ValueError("the rpm payload has an invalid cpio header") from error
            mode, uid, gid, size, name_size = fields[1], fields[2], fields[3], fields[6], fields[11]
            if not 0 < name_size <= 4096:
                raise ValueError("the rpm payload has an invalid cpio name")
            name = self._read(name_size)
            self._read((-(110 + name_size)) % 4)
            if not name.endswith(b"\0"):
                raise ValueError("the rpm payload has an invalid cpio name")
            name = name[:-1].decode("utf-8")
            if name == "TRAILER!!!":
                return
            self.pending = size + (-size) % 4
            yield CpioMember(name, mode, uid, gid, size)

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


def check_rpm(path):
    """Accept only the claims assembler's rpm recipe: a binary v4 package
    naming its fixed claim, with an xz-compressed newc cpio payload. A claim
    of dependencies alone, such as Fedora's development claim, has an empty
    payload: its header still names the fixed claim, and it installs nothing."""
    expected = Path(path).name.removesuffix(FORMATS["dnf"])
    with open(path, "rb") as package:
        lead = package.read(96)
        if len(lead) != 96 or lead[:4] != RPM_LEAD or lead[4] != 3 or lead[6:8] != b"\0\0" or lead[78:80] != b"\0\5":
            raise ValueError("the rpm package has no binary lead")
        _tags, _data, size = _rpm_header(package)
        if package.read((-size) % 8).strip(b"\0"):
            raise ValueError("the rpm signature header has invalid padding")
        tags, data, _size = _rpm_header(package)
        if (_rpm_string(tags, data, RPM_TAGS["name"]) != expected or expected not in CLAIMS
                or _rpm_string(tags, data, RPM_TAGS["payload_format"]) != "cpio"
                or _rpm_string(tags, data, RPM_TAGS["payload_compressor"]) != "xz"):
            raise ValueError("the rpm archive does not name its fixed SeedDesk claim")
        with lzma.LZMAFile(package, "rb", format=lzma.FORMAT_XZ) as payload:
            return check_members(CpioArchive(BoundedReader(payload)), allow_empty=True)


def check_archive(backend, path):
    """Each native format's root-side recipe check names the payload's entries."""
    return {"dpkg": check_debian, "pacman": check_pacman, "dnf": check_rpm}[backend](path)


class BoundedReader:
    """Bound all decompression, including extension headers before tar yields."""

    def __init__(self, source):
        self.source = source
        self.remaining = MAX_UNPACKED_BYTES + MAX_MEMBERS * 1024

    def read(self, count=-1):
        if count < 0:
            count = self.remaining + 1
        block = self.source.read(min(count, self.remaining + 1))
        self.remaining -= len(block)
        if self.remaining < 0:
            raise ValueError("native package exceeds its decompression bound")
        return block
