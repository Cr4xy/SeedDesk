"""Bounded explicit diagnostic inputs separate from repo snapshots. Only authored transport fixtures
belong in the repo; callers retain only the manifest, never external payloads, after a diagnostic
ends.
"""
from __future__ import annotations

import base64
from contextlib import contextmanager
import ctypes
import hashlib
import json
import os
from pathlib import Path
import re
import shutil
import stat
import tempfile

import atomic_file

MAX_FILES = 16
MAX_BYTES = 8_000_000
MANIFEST_MAX_BYTES = 65536
INPUTS_PATH = "/tmp/seeddesk-diagnostic-inputs"
SCRATCH_PATH = "/tmp/seeddesk-diagnostic-scratch"
INPUTS_ENV = "SEEDDESK_DIAGNOSTIC_INPUTS"
SCRATCH_ENV = "SEEDDESK_DIAGNOSTIC_SCRATCH"


def filesystem_type(directory):
    fd = os.open(directory, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC)
    try:
        # Linux statfs starts with a native long f_type. Keep ample aligned
        # room for the remaining ABI-specific fields without interpreting them.
        result = (ctypes.c_long * 64)()
        libc = ctypes.CDLL(None, use_errno=True)
        if libc.fstatfs(fd, ctypes.byref(result)) != 0:
            raise OSError(ctypes.get_errno(), "inspect diagnostic scratch filesystem")
        return result[0] & 0xffffffff
    finally:
        os.close(fd)


def require_disk_filesystem(kind):
    if kind in (0x01021994, 0x858458f6, 0x65735546):  # tmpfs, ramfs, FUSE
        raise ValueError("Diagnostic scratch requires a local disk-backed filesystem, not tmpfs, ramfs or FUSE.")


def validate_manifest(document):
    if not isinstance(document, dict) or set(document) != {"schema", "files"} or type(document["schema"]) is not int \
            or document["schema"] != 1 or not isinstance(document["files"], list) \
            or not 1 <= len(document["files"]) <= MAX_FILES:
        raise ValueError("Diagnostic inputs require a version 1 manifest with 1 to 16 files.")
    names, total = set(), 0
    for item in document["files"]:
        if not isinstance(item, dict) or set(item) != {"name", "source", "size_bytes", "sha256"}:
            raise ValueError("Each diagnostic input needs a name, source, size_bytes and sha256.")
        name, source = item["name"], item["source"]
        if not isinstance(name, str) or re.fullmatch(r"[A-Za-z0-9][A-Za-z0-9._-]{0,127}", name) is None \
                or name == "manifest.json" or name in names:
            raise ValueError("Diagnostic input names must be unique flat filenames; manifest.json is reserved.")
        if not isinstance(source, str) or len(source.encode()) > 512 or "\x00" in source \
                or any(part in ("", ".", "..") for part in source.split("/")):
            raise ValueError("Diagnostic input sources must be paths below this chat's workspace.")
        if type(item["size_bytes"]) is not int or not 0 <= item["size_bytes"] <= MAX_BYTES \
                or not isinstance(item["sha256"], str) or re.fullmatch(r"[0-9a-f]{64}", item["sha256"]) is None:
            raise ValueError("Diagnostic input sizes and SHA256 hashes must be explicit and bounded.")
        names.add(name)
        total += item["size_bytes"]
    if total > MAX_BYTES:
        raise ValueError("Diagnostic inputs exceed the 8,000,000 byte aggregate limit.")
    # Copy into our own object so a caller cannot change validated metadata.
    return {"schema": 1, "files": [dict(item) for item in document["files"]]}


def validate_package(package):
    if not isinstance(package, dict) or set(package) != {"schema", "files"} or not isinstance(package["files"], list) \
            or not 1 <= len(package["files"]) <= MAX_FILES:
        raise ValueError("Malformed diagnostic input package.")
    metadata, payloads = [], []
    for item in package["files"]:
        if not isinstance(item, dict) or set(item) != {"name", "source", "size_bytes", "sha256", "data_base64"}:
            raise ValueError("Malformed diagnostic input file.")
        metadata.append({key: value for key, value in item.items() if key != "data_base64"})
    manifest = validate_manifest({"schema": package["schema"], "files": metadata})
    for item, meta in zip(package["files"], manifest["files"]):
        encoded = item["data_base64"]
        if not isinstance(encoded, str) or len(encoded) != 4 * ((meta["size_bytes"] + 2) // 3):
            raise ValueError("Diagnostic input encoded size does not match its manifest.")
        try:
            data = base64.b64decode(encoded, validate=True)
        except (ValueError, UnicodeError) as error:
            raise ValueError("Diagnostic input is not valid base64.") from error
        if len(data) != meta["size_bytes"] or hashlib.sha256(data).hexdigest() != meta["sha256"]:
            raise ValueError("Diagnostic input bytes do not match their size and SHA256.")
        payloads.append((meta, data))
    return payloads


def manifest_sha256(document):
    manifest = validate_manifest(document)
    return hashlib.sha256(json.dumps(manifest, sort_keys=True, separators=(",", ":"),
                                     ensure_ascii=False).encode()).hexdigest()


def _read_at(directory, name, maximum):
    fd = os.open(name, os.O_RDONLY | os.O_NOFOLLOW | os.O_NONBLOCK | os.O_CLOEXEC, dir_fd=directory)
    with os.fdopen(fd, "rb") as stream:
        before = os.fstat(stream.fileno())
        if (not stat.S_ISREG(before.st_mode) or before.st_nlink != 1
                or before.st_uid != os.geteuid() or before.st_size > maximum):
            raise ValueError("Diagnostic input must be an owned bounded regular file without hardlinks.")
        data = stream.read(maximum + 1)
        after = os.fstat(stream.fileno())
        identity = lambda st: (st.st_dev, st.st_ino, st.st_size, st.st_mtime_ns, st.st_ctime_ns, st.st_nlink)
        if len(data) > maximum or identity(before) != identity(after):
            raise ValueError("Diagnostic input changed while it was read.")
        reopened = os.open(name, getattr(os, "O_PATH", os.O_RDONLY) | os.O_NOFOLLOW | os.O_CLOEXEC, dir_fd=directory)
        try:
            current = os.fstat(reopened)
        finally:
            os.close(reopened)
        if identity(current) != identity(after):
            raise ValueError("Diagnostic input was replaced while it was read.")
        return data


def package_from_directory(directory):
    fd = os.open(directory, os.O_RDONLY | os.O_DIRECTORY | os.O_NOFOLLOW | os.O_CLOEXEC)
    try:
        st = os.fstat(fd)
        if not stat.S_ISDIR(st.st_mode) or st.st_uid != os.geteuid():
            raise ValueError("Diagnostic inputs directory must be an owned real directory.")
        manifest = validate_manifest(json.loads(_read_at(fd, "manifest.json", MANIFEST_MAX_BYTES)))
        package = {"schema": 1, "files": [{**item, "data_base64": base64.b64encode(
            _read_at(fd, item["name"], item["size_bytes"])).decode("ascii")} for item in manifest["files"]]}
        validate_package(package)
        return package
    finally:
        os.close(fd)


@contextmanager
def materialize(package, parent):
    """Private disk-backed inputs/scratch (sandbox must bind inputs RO; no archive extraction or
    caller mount path). The run owner must supply a private parent and reap its worker before
    closing this context.
    """
    payloads = validate_package(package)
    require_disk_filesystem(filesystem_type(parent))
    with tempfile.TemporaryDirectory(prefix="diagnostic-inputs-", dir=parent) as temporary:
        root = Path(temporary)
        inputs, scratch = root / "inputs", root / "scratch"
        inputs.mkdir(mode=0o700)
        scratch.mkdir(mode=0o700)
        try:
            for meta, data in payloads:
                path = inputs / meta["name"]
                atomic_file.write_bytes(path, data)
                path.chmod(0o400)
            manifest = inputs / "manifest.json"
            atomic_file.write_text(manifest, json.dumps({"schema": 1, "files": [meta for meta, _ in payloads]},
                                                      sort_keys=True) + "\n")
            manifest.chmod(0o400)
            inputs.chmod(0o500)
            yield inputs, scratch
        finally:
            # A diagnostic may chmod scratch descendants; reclaim its owned
            # tree without following symlinks or touching their targets.
            inputs.chmod(0o700)
            for current, directories, _ in os.walk(scratch, followlinks=False):
                os.chmod(current, 0o700)
                for name in directories:
                    child = Path(current) / name
                    if not child.is_symlink():
                        child.chmod(0o700)
            shutil.rmtree(inputs)
            shutil.rmtree(scratch)
