"""Fixed packet-length counters. No request can supply instructions or a map."""
from __future__ import annotations

import ctypes
import errno
import os
import platform
import stat
import struct
import time

from .groups import cgroup_directory

MAX_GROUPS = 4096
READ_ONLY = 8  # BPF_F_RDONLY applies to this descriptor, not program writes.
CGROUP_STORAGE = 19
# The unit binds host bpffs here; ProtectKernelTunables keeps /sys/fs/bpf RO.
PIN_DIRECTORY = "/run/seeddesk-network-bpf"
PIN_NAME = "seeddesk-network-counters"
_LIBC = ctypes.CDLL(None, use_errno=True)
_SYSCALL = {"x86_64": 321, "aarch64": 280}.get(platform.machine())


def call(command, attributes):
    if _SYSCALL is None:
        raise OSError(errno.ENOSYS, "unsupported BPF syscall architecture")
    buffer = ctypes.create_string_buffer(bytes(attributes), len(attributes))
    result = _LIBC.syscall(ctypes.c_long(_SYSCALL), ctypes.c_int(command),
                           ctypes.byref(buffer), ctypes.c_uint(len(attributes)))
    if result < 0:
        code = ctypes.get_errno()
        raise OSError(code, os.strerror(code))
    return result


def insn(code, destination=0, source=0, offset=0, immediate=0):
    return struct.pack("<BBhi", code, destination | (source << 4), offset, immediate)


def machine_program(map_fd, loopback, counter_offset):
    # Same always-admit recipe as the original collector: skb interface and
    # length, socket cgroup ID, a bounded hash and permanent unassigned cell.
    program = [
        insn(0xbf, 6, 1), insn(0x61, 7, 6, 40), insn(0x15, 7, offset=33, immediate=loopback),
        insn(0x85, immediate=79), insn(0x7b, 10, 0, -8),
        insn(0x18, 1, 1, immediate=map_fd), insn(0),
        insn(0xbf, 2, 10), insn(0x07, 2, immediate=-8), insn(0x85, immediate=1),
        insn(0x55, offset=23), insn(0x7a, 10, offset=-24), insn(0x7a, 10, offset=-16),
        insn(0x18, 1, 1, immediate=map_fd), insn(0),
        insn(0xbf, 2, 10), insn(0x07, 2, immediate=-8),
        insn(0xbf, 3, 10), insn(0x07, 3, immediate=-24), insn(0xb7, 4, immediate=1),
        insn(0x85, immediate=2), insn(0x18, 1, 1, immediate=map_fd), insn(0),
        insn(0xbf, 2, 10), insn(0x07, 2, immediate=-8), insn(0x85, immediate=1),
        insn(0x55, offset=7), insn(0x7a, 10, offset=-8),
        insn(0x18, 1, 1, immediate=map_fd), insn(0),
        insn(0xbf, 2, 10), insn(0x07, 2, immediate=-8), insn(0x85, immediate=1),
        insn(0x15, offset=2), insn(0x61, 1, 6), insn(0xdb, 0, 1, counter_offset),
        insn(0xb7, immediate=1), insn(0x95),
    ]
    return b"".join(program)


def storage_program(map_fd, loopback, counter_offset):
    # Per-cgroup storage supplies one cell per attachment without reloading
    # instructions for every launch. No socket-cgroup-ID helper is needed.
    return b"".join([
        insn(0xbf, 6, 1), insn(0x61, 7, 6, 40), insn(0x15, 7, offset=6, immediate=loopback),
        insn(0x18, 1, 1, immediate=map_fd), insn(0), insn(0xb7, 2),
        insn(0x85, immediate=81),
        insn(0x61, 1, 6), insn(0xdb, 0, 1, counter_offset),
        insn(0xb7, immediate=1), insn(0x95),
    ])


def create_map(storage=False):
    attributes = bytearray(144)
    struct.pack_into("<IIII", attributes, 0, CGROUP_STORAGE if storage else 1,
                     16 if storage else 8, 16, 0 if storage else MAX_GROUPS + 1)
    attributes[28:38] = b"sd_net_all"
    return call(0, attributes)


def element(command, map_fd, key, value=None, flags=0):
    key_buffer = ctypes.create_string_buffer(key, len(key)) if key is not None else None
    value_buffer = ctypes.create_string_buffer(value, len(value)) if value is not None else None
    attributes = struct.pack("<IIQQQ", map_fd, 0,
                             ctypes.addressof(key_buffer) if key_buffer is not None else 0,
                             ctypes.addressof(value_buffer) if value_buffer is not None else 0, flags)
    call(command, attributes)
    return value_buffer.raw if value_buffer is not None else None


def readonly_map(map_fd):
    # GET_FD_BY_ID still needs CAP_SYS_ADMIN on supported kernels. Briefly
    # pin our fixed map on the system bpffs and reopen with descriptor-only
    # BPF_F_RDONLY instead. The account never sees a writable pin or FD.
    directory = os.open(PIN_DIRECTORY, os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC | os.O_NOFOLLOW)
    descriptor = -1
    pinned = False
    try:
        metadata = os.fstat(directory)
        if not stat.S_ISDIR(metadata.st_mode) or metadata.st_uid != 0 or metadata.st_mode & 0o022:
            raise ValueError("bpffs must be a protected root-owned directory")
        filesystem = (ctypes.c_long * 32)()
        if _LIBC.fstatfs(directory, ctypes.byref(filesystem)) != 0:
            raise OSError(ctypes.get_errno(), "cannot validate bpffs")
        if filesystem[0] != 0xCAFE4A11:
            raise ValueError("the system bpffs is not mounted")
        # Recover only our fixed stale pin from a crash between pin and unlink.
        try:
            os.unlink(PIN_NAME, dir_fd=directory)
        except FileNotFoundError:
            pass
        path = ctypes.create_string_buffer(os.fsencode(PIN_DIRECTORY + "/" + PIN_NAME))
        call(6, struct.pack("<QII", ctypes.addressof(path), map_fd, 0))
        pinned = True
        descriptor = call(7, struct.pack("<QII", ctypes.addressof(path), 0, READ_ONLY))
        os.unlink(PIN_NAME, dir_fd=directory)
        pinned = False
        result, descriptor = descriptor, -1
        return result
    finally:
        try:
            if descriptor >= 0:
                os.close(descriptor)
            if pinned:
                os.unlink(PIN_NAME, dir_fd=directory)
        finally:
            os.close(directory)


def load(program, attach_type, name):
    instructions = ctypes.create_string_buffer(program, len(program))
    license_text = ctypes.create_string_buffer(b"GPL\0")
    log = ctypes.create_string_buffer(16384)
    attributes = bytearray(144)
    struct.pack_into("<IIQQIIQ", attributes, 0, 8, len(program) // 8,
                     ctypes.addressof(instructions), ctypes.addressof(license_text),
                     1, len(log), ctypes.addressof(log))
    encoded = name.encode("ascii")[:15]
    attributes[48:48 + len(encoded)] = encoded
    struct.pack_into("<I", attributes, 68, attach_type)
    try:
        return call(5, attributes)
    except OSError as error:
        raise OSError(error.errno, "fixed counter program refused: " + log.value.decode(errors="replace")) from error


def attach(program, group, attach_type):
    return call(28, struct.pack("<IIIIQQ", program, group, attach_type, 0, 0, 0))


class Collector:
    def __init__(self, loopback):
        self.map = -1
        self.readonly = -1
        self.programs = []
        self.links = []
        self.states = {}
        self.storage = False
        self.machine_failure = None
        try:
            self._load(loopback)
            root = os.open("/sys/fs/cgroup", os.O_RDONLY | os.O_DIRECTORY | os.O_CLOEXEC)
            try:
                cgroup_directory(root)
                self.links = self.attach_group(root)
            finally:
                os.close(root)
        except OSError as error:
            self.machine_failure = str(error)
            self.close()
            self.storage = True
            try:
                self._load(loopback)
            except BaseException:
                self.close()
                raise
        try:
            self.readonly = readonly_map(self.map)
        except BaseException:
            self.close()
            raise

    def _load(self, loopback):
        self.map = create_map(self.storage)
        recipe = storage_program if self.storage else machine_program
        if not self.storage:
            element(2, self.map, struct.pack("<Q", 0), bytes(16))
        for kind, suffix in [(0, "rx"), (1, "tx")]:
            self.programs.append(load(recipe(self.map, loopback, kind * 8), kind, "sd_net_" + suffix))

    def attach_group(self, group):
        links = []
        try:
            for kind, program in enumerate(self.programs):
                links.append(attach(program, group, kind))
            return links
        except BaseException:
            for link in links:
                os.close(link)
            raise

    def prune(self, now=None):
        if self.storage:
            return
        now = time.monotonic() if now is None else now
        previous = None
        present = set()
        stale = []
        for _ in range(MAX_GROUPS + 2):
            try:
                key = element(4, self.map, previous, bytes(8))
            except OSError as error:
                if error.errno == errno.ENOENT:
                    break
                raise
            if key in present:
                raise ValueError("counter iteration repeated a key")
            present.add(key)
            previous = key
            if key == bytes(8):
                continue
            value = element(1, self.map, key, bytes(16))
            old, changed = self.states.get(key, (value, now))
            if old != value:
                changed = now
            if now - changed >= 60:
                stale.append(key)
            else:
                self.states[key] = (value, changed)
        else:
            raise ValueError("counter map exceeded its bound")
        # Deleting during GET_NEXT_KEY iteration restarts at the first key
        # when the preceding key disappeared. Scan once before pruning.
        for key in stale:
            element(3, self.map, key)
            self.states.pop(key, None)
        self.states = {key: value for key, value in self.states.items() if key in present}

    def close(self):
        for descriptor in [*self.links, *self.programs, self.map, self.readonly]:
            if descriptor >= 0:
                os.close(descriptor)
        self.links, self.programs, self.map, self.readonly = [], [], -1, -1
