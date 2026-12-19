"""Shared isolated-subprocess harness and doubles for privileged_service tests.

All helpers live strictly inside root/tests/ and run inside the same isolated
`/usr/bin/python3 -I -B` subprocess as the tests they serve.
"""
from __future__ import annotations

import array
import errno as _errno
import importlib.util
import os
from pathlib import Path
import socket
import struct
import subprocess
from types import SimpleNamespace

ROOT = Path(__file__).resolve().parents[1]


def _load_atomic_file():
    spec = importlib.util.spec_from_file_location("_privileged_fixture_atomic_file", ROOT / "scripts/atomic_file.py")
    module = importlib.util.module_from_spec(spec)
    spec.loader.exec_module(module)
    return module


atomic_file = _load_atomic_file()

_BOOTSTRAP = r"""
import array, ctypes, errno, importlib, io, os, socket, stat, struct, sys, tempfile, threading
from pathlib import Path
from types import SimpleNamespace
from unittest.mock import patch, call
sys.path.insert(0, sys.argv[1])
sys.path.insert(1, str(Path(sys.argv[1]) / 'tests'))
from privileged_service_fixture import (
    FakeStream, expect_raises, expect_refused, make_hid_sysfs,
    make_lock, make_workers, marker_patches, publish, root_fstat, stat_line, write_fixture,
)
s = importlib.import_module(sys.argv[2])
"""


def run_isolated_check(test_case, full_module: str, program: str) -> None:
    """Run `program` in a fresh `-I -B` Python process with `s = import_module(full_module)`."""
    result = subprocess.run(
        ["/usr/bin/python3", "-I", "-B", "-c", _BOOTSTRAP + program, str(ROOT), full_module],
        stdout=subprocess.PIPE,
        stderr=subprocess.PIPE,
        text=True,
        check=False,
    )
    test_case.assertEqual(result.returncode, 0, result.stderr)


def publish(path: Path, text: str) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    atomic_file.write_text(path, text)


def write_fixture(path: Path, data: bytes) -> None:
    path.parent.mkdir(parents=True, exist_ok=True)
    atomic_file.write_bytes(path, data)


def stat_line(start: int = 777, delay: int = 31, state: str = "S", proc: str = "4242 (qemu (worker) x)") -> str:
    fields = [state] + ["0"] * 49
    fields[19], fields[39] = str(start), str(delay)
    return f"{proc} " + " ".join(fields)


def expect_refused(fn, outcome=None, detail: str = ""):
    from privileged_service import core

    try:
        fn()
    except core.Refused as error:
        if outcome is not None:
            assert error.outcome == outcome, (error.outcome, outcome, detail)
        return error
    raise AssertionError(f"expected Refused({outcome!r}) {detail}")


def expect_raises(exc_type, fn, *, err_no=None, detail: str = ""):
    try:
        fn()
    except exc_type as error:
        if err_no is not None:
            assert error.errno == err_no, (error.errno, err_no, detail)
        return error
    raise AssertionError(f"expected {exc_type!r} {detail}")


class FakeStream:
    """In-memory Unix stream double for privileged_service server/core tests."""

    def __init__(self, data: bytes = b"", *, descriptors=(), account: int | None = None,
                 gid: int = 2**31 + 31, pid: int = 42, check_blocking: bool = False,
                 check_timeout: bool = False, on_recv=None, fail_send: Exception | None = None):
        self.data, self.descriptors = data, tuple(descriptors)
        self.account, self.gid, self.pid = account, gid, pid
        self.check_blocking, self.check_timeout = check_blocking, check_timeout
        self.on_recv, self.fail_send = on_recv, fail_send
        self.sent, self.timeouts, self.closed = [], [], False

    def getsockopt(self, *_args):
        return struct.pack("iII", self.pid, self.account, self.gid)

    def settimeout(self, value):
        if self.check_timeout:
            assert 0 < value <= 1.0
        self.timeouts.append(value)

    def setblocking(self, value):
        if self.check_blocking:
            assert value is False

    def recv(self, length):
        if self.on_recv is not None:
            self.on_recv()
        chunk, self.data = self.data[:length], self.data[length:]
        return chunk

    def recvmsg(self, *_args):
        ancillary = (
            [(socket.SOL_SOCKET, socket.SCM_RIGHTS, array.array("i", self.descriptors).tobytes())]
            if self.descriptors else []
        )
        return self.data, ancillary, 0, None

    def send(self, contents):
        if self.fail_send is not None:
            raise self.fail_send
        self.sent.append(contents)

    sendall = send

    def shutdown(self, _how):
        pass

    def close(self):
        self.closed = True


def make_lock(*, acquire_result=True, waits=None):
    def acquire(**kwargs):
        if waits is not None:
            waits.append(kwargs["timeout"] if "timeout" in kwargs else kwargs)
        return acquire_result

    return SimpleNamespace(acquire=acquire, release=lambda: None)


def make_workers(released=None):
    return SimpleNamespace(release=lambda: released.append(True) if released is not None else None)


def root_fstat(real_fstat=os.fstat, *, uid_override=None):
    """Return an `os.fstat` wrapper that presents root ownership for scratch fixtures."""

    def wrapper(fd):
        info = real_fstat(fd)
        st_uid = 0 if uid_override is None or info.st_uid == uid_override else info.st_uid
        return SimpleNamespace(
            st_mode=info.st_mode, st_uid=st_uid, st_nlink=info.st_nlink,
            st_dev=info.st_dev, st_ino=info.st_ino, st_size=info.st_size,
        )

    return wrapper


def make_hid_sysfs(tree: Path, *, dev: bytes = b"240:7\n", uevent: bytes | None = b"HID_ID=0003:00005B3D:00000E27\n",
                   report: bytes | None = None, driver: str | None = "hid-generic") -> Path:
    (tree / "device").mkdir(parents=True, exist_ok=True)
    (tree / "subsystem").symlink_to("/sys/class/hidraw")
    write_fixture(tree / "dev", dev)
    if uevent is not None:
        write_fixture(tree / "device/uevent", uevent)
    if report is not None:
        write_fixture(tree / "device/report_descriptor", report)
    if driver is not None:
        (tree / "device/driver").symlink_to("/sys/bus/hid/drivers/" + driver)
    return tree


def marker_patches(s, markers: dict):
    """Return `(set_marker, get_marker, clear_marker)` callbacks backed by `markers`."""

    def set_marker(fd, name, value):
        markers[(s.identity(fd), name)] = value

    def get_marker(fd, name):
        if (s.identity(fd), name) not in markers:
            raise OSError(_errno.ENODATA, "unmarked")
        return markers[(s.identity(fd), name)]

    def clear_marker(fd, name):
        del markers[(s.identity(fd), name)]

    return set_marker, get_marker, clear_marker
