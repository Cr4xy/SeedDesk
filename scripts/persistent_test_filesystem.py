"""Descriptor custody for lazy, one-per-test real-filesystem Rust fixtures: only the runner/runtime
opens allocation parents; tests get a request socket, never that parent or a caller-chosen host
path. Cleanup waits for descendant reaping, and the job runner owns the outer directory if a runtime
is killed.
"""
from __future__ import annotations

import array
import ctypes
import fcntl
import os
from pathlib import Path
import secrets
import re
import shutil
import socket
import stat

ROOT_ENV = "SEEDDESK_TEST_FILESYSTEM_ROOT_FD"
REQUEST_ENV = "SEEDDESK_TEST_FILESYSTEM_REQUEST_FD"
REQUEST = b"filesystem-v1"
# Small local fixtures, not a storage workload. These are safety ceilings,
# checked by the supervisor and at completion, never correctness deadlines.
MAX_ENTRIES = 128
MAX_BYTES = 8 * 1024 * 1024
MAX_DEPTH = 8
MAX_REQUESTS = 1
MAX_FIXTURES = 64
# Known persistent local Linux filesystem implementations. Unsupported hosts
# fail a requested fixture explicitly; no test silently skips or fabricates one.
PERSISTENT_TYPES = {0xEF53, 0x58465342, 0x9123683E, 0xF2F52010, 0x2FC12FC1}
DIRECTORY_FLAGS = os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC | os.O_NOFOLLOW


def filesystem_type(descriptor: int) -> int:
    libc = ctypes.CDLL(None, use_errno=True)
    result = ctypes.create_string_buffer(256)
    if libc.fstatfs(descriptor, ctypes.byref(result)) != 0:
        number = ctypes.get_errno()
        raise OSError(number, os.strerror(number))
    return ctypes.c_ulong.from_buffer(result).value


def identity(descriptor: int) -> tuple[int, int]:
    metadata = os.fstat(descriptor)
    return metadata.st_dev, metadata.st_ino


def detached_mount(descriptor: int) -> int:
    """Pin only this directory via open_tree(CLONE | AT_EMPTY_PATH) (copies no submounts or ancestor
    mount) for descendant-namespace attachment. Must run in the runtime namespace owning its source
    mount; a regular dir FD from an earlier namespace cannot be bound there.
    """
    libc = ctypes.CDLL(None, use_errno=True)
    libc.syscall.restype = ctypes.c_long
    # Linux's generic open_tree syscall and linux/mount.h / linux/fcntl.h.
    tree = libc.syscall(ctypes.c_long(428), ctypes.c_int(descriptor),
                        ctypes.c_char_p(b""), ctypes.c_uint(1 | os.O_CLOEXEC | 0x1000))
    if tree < 0:
        number = ctypes.get_errno()
        raise OSError(number, "pin the owned fixture mount: " + os.strerror(number))
    try:
        if identity(tree) != identity(descriptor):
            raise RuntimeError("detached fixture mount does not match owned directory custody")
        return tree
    except BaseException:
        os.close(tree)
        raise


def source_checkout(directory: Path) -> Path:
    for ancestor in (directory, *directory.parents):
        if os.path.lexists(ancestor / '.git'):
            return ancestor
    return directory


def consume_root(checkout: Path, environment: dict[str, str]) -> int | None:
    """Validate inherited runner custody before taking or closing the FD: env integer text alone
    never authorizes closing an FD; it must be an inherited readonly dir FD of the exact owned
    allocation root without aliasing.
    """
    supplied = environment.pop(ROOT_ENV, None)
    if supplied is None:
        return None
    if not supplied.isdecimal() or int(supplied) <= 2:
        raise RuntimeError("invalid runner filesystem custody descriptor")
    descriptor = int(supplied)
    for name, value in environment.items():
        if ((name.endswith('_FD') and value == supplied)
                or re.search(r'/proc/self/fd/' + re.escape(supplied) + r'(?:/|$)', value)):
            raise RuntimeError("runner filesystem custody aliases another descriptor authority")
    metadata = os.fstat(descriptor)
    named = Path(os.readlink(f"/proc/self/fd/{descriptor}"))
    # Allow either the runner's or cwd's checkout allocation root (e.g., app jobs running in an app
    # checkout using the runner checkout's allocation); both anchors come from execution context,
    # never an env path override.
    allocations = {root / ".artifacts/test-filesystems"
                   for root in (checkout, source_checkout(Path.cwd().resolve()))}
    if (not os.get_inheritable(descriptor) or not stat.S_ISDIR(metadata.st_mode)
            or metadata.st_uid != os.getuid() or stat.S_IMODE(metadata.st_mode) != 0o700
            or named.parent not in allocations or not re.fullmatch(r"fs-[0-9a-f]{32}", named.name)
            or fcntl.fcntl(descriptor, fcntl.F_GETFL) & os.O_ACCMODE != os.O_RDONLY):
        raise RuntimeError("the runner's filesystem custody is not an inherited owned 0700 allocation")
    current = os.stat(named, follow_symlinks=False)
    if (current.st_dev, current.st_ino) != (metadata.st_dev, metadata.st_ino):
        raise RuntimeError("the runner's filesystem custody root was replaced")
    kept = os.dup(descriptor)  # CLOEXEC; actual tests never inherit the parent
    os.close(descriptor)
    return kept


class OwnedDirectory:

    def __init__(self, parent: int):
        self.parent = os.dup(parent)
        self.name = "fs-" + secrets.token_hex(16)
        self.descriptor = None
        try:
            os.mkdir(self.name, 0o700, dir_fd=self.parent)
            self.descriptor = os.open(self.name, DIRECTORY_FLAGS, dir_fd=self.parent)
            self.identity = identity(self.descriptor)
        except BaseException:
            if self.descriptor is not None:
                os.close(self.descriptor)
            os.close(self.parent)
            raise

    def check(self) -> None:
        entries = 0
        size = 0

        def walk(directory: int, depth: int) -> None:
            nonlocal entries, size
            if depth > MAX_DEPTH:
                raise RuntimeError("persistent filesystem fixture exceeded its depth ceiling")
            with os.scandir(directory) as children:
                for child in children:
                    entries += 1
                    if entries > MAX_ENTRIES:
                        raise RuntimeError("persistent filesystem fixture exceeded its entry ceiling")
                    try:
                        metadata = child.stat(follow_symlinks=False)
                    except FileNotFoundError:
                        continue  # a live fixture may rename its own entry
                    size += metadata.st_size if stat.S_ISREG(metadata.st_mode) else 0
                    if size > MAX_BYTES:
                        raise RuntimeError("persistent filesystem fixture exceeded its byte ceiling")
                    if stat.S_ISDIR(metadata.st_mode):
                        try:
                            nested = os.open(child.name, DIRECTORY_FLAGS, dir_fd=directory)
                        except (FileNotFoundError, NotADirectoryError):
                            continue
                        try:
                            walk(nested, depth + 1)
                        finally:
                            os.close(nested)
        # A fresh open-file description gives every scan its own directory
        # offset; scandir(fd)'s dup would otherwise share our held offset.
        fresh = os.open(".", DIRECTORY_FLAGS, dir_fd=self.descriptor)
        try:
            walk(fresh, 0)
        finally:
            os.close(fresh)

    def close(self) -> None:
        if self.descriptor is None:
            return
        try:
            metadata = os.stat(self.name, dir_fd=self.parent, follow_symlinks=False)
            if (metadata.st_dev, metadata.st_ino) != self.identity:
                raise RuntimeError("refusing to remove a replaced persistent fixture directory")
            # rmtree's fd-based traversal does not follow test-written symlinks.
            # Callers have already reaped every process that could mutate it.
            shutil.rmtree(self.name, dir_fd=self.parent)
        finally:
            os.close(self.descriptor)
            self.descriptor = None
            os.close(self.parent)


class Filesystems:
    """Runtime-owned allocation custody, captured before read-only mounts."""

    def __init__(self, checkout: Path, environment: dict[str, str]):
        self.owned = []
        supplied = consume_root(checkout, environment)
        environment.pop(REQUEST_ENV, None)
        if supplied is not None:
            self.parent = supplied
        else:
            # Fixed checkout-local allocation, not a writable path override.
            # The held descriptor stays private to the runtime across its RO
            # checkout mount; the test gets only an individual fresh child.
            checkout_fd = os.open(checkout, DIRECTORY_FLAGS)
            try:
                try:
                    os.mkdir(".artifacts", 0o700, dir_fd=checkout_fd)
                except FileExistsError:
                    pass
                self.parent = os.open(".artifacts", DIRECTORY_FLAGS, dir_fd=checkout_fd)
            finally:
                os.close(checkout_fd)
            artifacts = self.parent
            try:
                try:
                    os.mkdir("test-filesystems", 0o700, dir_fd=artifacts)
                except FileExistsError:
                    pass
                self.parent = os.open("test-filesystems", DIRECTORY_FLAGS, dir_fd=artifacts)
            finally:
                os.close(artifacts)
        metadata = os.fstat(self.parent)
        if metadata.st_uid != os.getuid() or stat.S_IMODE(metadata.st_mode) != 0o700:
            os.close(self.parent)
            raise RuntimeError("filesystem allocation parent must be owned and 0700")
        # Hide the whole allocation container, including other jobs' names.
        self.path = (Path(os.readlink(f"/proc/self/fd/{self.parent}")).parent
                     if supplied is not None else checkout / ".artifacts/test-filesystems")
        self.parent_path = Path(os.readlink(f"/proc/self/fd/{self.parent}"))

    def enter_namespace(self) -> None:
        """Reopen the fixed allocation root in this namespace before read-only/withheld mounts
        because an inherited FD retains the earlier mount namespace. Identity must still match the
        held root so no replacement path becomes custody.
        """
        current = os.open(self.parent_path, DIRECTORY_FLAGS)
        try:
            if identity(current) != identity(self.parent):
                raise RuntimeError("filesystem allocation root changed at namespace entry")
        except BaseException:
            os.close(current)
            raise
        previous, self.parent = self.parent, current
        os.close(previous)

    def allocate(self) -> OwnedDirectory:
        if len(self.owned) >= MAX_FIXTURES:
            raise RuntimeError("runtime exceeded its persistent fixture count ceiling")
        kind = filesystem_type(self.parent)
        if kind not in PERSISTENT_TYPES:
            raise RuntimeError(f"no supported persistent local filesystem for the fixture (fstatfs type {kind:#x})")
        directory = OwnedDirectory(self.parent)
        self.owned.append(directory)
        return directory

    def close(self) -> None:
        try:
            errors = []
            for directory in self.owned:
                try:
                    directory.close()
                except (OSError, RuntimeError) as error:
                    errors.append(str(error))
            if errors:
                raise RuntimeError("; ".join(errors))
        finally:
            os.close(self.parent)


class UnavailableFilesystems:
    """Ordinary nested tests need no new allocation grant in a sealed checkout."""

    path = None

    def __init__(self, reason: str):
        self.reason = reason

    def allocate(self):
        raise RuntimeError("persistent fixture allocation is unavailable: " + self.reason)

    def enter_namespace(self) -> None:
        pass

    def close(self) -> None:
        pass


def runtime_filesystems(checkout: Path, environment: dict[str, str]):
    supplied = ROOT_ENV in environment
    try:
        return Filesystems(checkout, environment)
    except (OSError, RuntimeError) as error:
        if supplied:
            raise  # invalid supplied custody is an explicit refusal
        # No fixture was requested. A runtime nested in a sealed test may
        # read its checkout but cannot provision new persistent host writes.
        # A request fails explicitly; it never skips or substitutes tmpfs.
        return UnavailableFilesystems(str(error))


class FixtureService:

    def __init__(self, filesystems: Filesystems):
        self.filesystems = filesystems
        self.server, self.child = socket.socketpair(socket.AF_UNIX, socket.SOCK_SEQPACKET)
        self.server.setblocking(False)
        self.directory = None
        self.requests = 0
        self.failure = None

    def serve(self) -> None:
        if self.server.fileno() < 0:
            return
        try:
            request = self.server.recv(64)
        except BlockingIOError:
            return
        if not request:
            self.server.close()
            return
        self.requests += 1
        try:
            if request != REQUEST or self.requests > MAX_REQUESTS:
                raise RuntimeError("invalid or repeated persistent fixture request")
            self.directory = self.filesystems.allocate()
            tree = detached_mount(self.directory.descriptor)
            try:
                self.server.sendmsg([b"ok"], [(socket.SOL_SOCKET, socket.SCM_RIGHTS,
                                             array.array("i", [tree]))])
            finally:
                os.close(tree)
        except (OSError, RuntimeError) as error:
            self.failure = str(error)
            self.server.send(str(error).encode()[:1024])

    def check(self) -> None:
        if self.directory is not None:
            try:
                self.directory.check()
            except (OSError, RuntimeError) as error:
                self.failure = str(error)

    def close(self) -> None:
        self.server.close()
        self.child.close()
        # Allocation stays in runtime custody until its descendant scope
        # has reaped all children, including a test that failed or panicked.
