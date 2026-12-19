"""Fixed census operation backed by the native root census shared library."""
from __future__ import annotations

import ctypes
import json
import os
from pathlib import Path
import struct
import threading
import time

from ...core import APPLIED, FAILED, MAX_DOCUMENT, Operation, Refused

LIBRARY = Path("/usr/lib/seeddesk/privileged-census.so")
INITIAL_BUFFER_BYTES = 256 * 1024

_LOCK = threading.Lock()
_LOADED: tuple[Path, ctypes.CDLL] | None = None
_BUFFER = ctypes.create_string_buffer(INITIAL_BUFFER_BYTES)


def _library() -> ctypes.CDLL:
    global _LOADED
    path = Path(LIBRARY)
    if _LOADED is not None and _LOADED[0] == path:
        return _LOADED[1]
    lib = ctypes.CDLL(os.fspath(path))
    lib.seeddesk_census_json.argtypes = [
        ctypes.c_char_p,
        ctypes.c_uint64,
        ctypes.c_uint64,
        ctypes.c_char_p,
        ctypes.c_size_t,
    ]
    lib.seeddesk_census_json.restype = ctypes.c_ssize_t
    _LOADED = (path, lib)
    return lib


def sample_bytes(root: Path = Path("/proc")) -> bytes:
    root_bytes = os.fsencode(root)
    sampled_ns = time.monotonic_ns()
    clock_ticks = os.sysconf("SC_CLK_TCK")
    with _LOCK:
        fn = _library().seeddesk_census_json
        written = fn(root_bytes, sampled_ns, clock_ticks, _BUFFER, len(_BUFFER))
        if written >= 0:
            return ctypes.string_at(_BUFFER, written)
        if written == -2:
            large = ctypes.create_string_buffer(MAX_DOCUMENT)
            written = fn(root_bytes, sampled_ns, clock_ticks, large, len(large))
            if written >= 0:
                return ctypes.string_at(large, written)
    if written == -3:
        raise ValueError("oversized census document")
    raise OSError("native process I/O census failed")


def census(root: Path = Path("/proc")) -> dict:
    return json.loads(sample_bytes(root))


def unavailable_census():
    return json.dumps(dict(schema=1, sampled_monotonic_ns=time.monotonic_ns(), available=False,
                           delay_accounting=False, clock_ticks_per_second=os.sysconf("SC_CLK_TCK"),
                           processes=[]), separators=(",", ":")).encode()


def sample() -> bytes:
    return sample_bytes()


def handle(request):
    cached = request.cached
    document = cached.read(4, request.deadline) if hasattr(cached, "read") else cached[4]
    if len(document) > MAX_DOCUMENT:
        raise Refused(FAILED)
    return APPLIED, struct.pack("<I", len(document)) + document


OPERATION = Operation(4, handle, sample=sample, unavailable=unavailable_census, service="process-io")
