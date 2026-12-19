"""Owned disposable-guest VKMS CRC reader; importing opens no device. Linux v6.8 drm_debugfs_crc.c
yields one hexadecimal record (\\n\\0 terminated) per read, enabling capture on open and disabling
on close; the reader fence drains only readable records and never flushes KMS or identifies frame
input.
"""
from __future__ import annotations

import ctypes
from dataclasses import dataclass
import json
import os
from pathlib import Path
import re
import select
import signal
import sys

from physical_input_service import Budget, InputFailure, JsonPipe, allocation_id, process_birth, uint


class CrcFailure(RuntimeError):
    pass


PHASES = frozenset({"starting", "start", "open", "ready", "baseline", "changed", "finished", "close"})
OPEN_STAGES = frozenset({"binding", "card_census", "card_open", "device_identity", "driver",
                         "resources", "crc_control", "crc_data"})
FAILURES = frozenset({"malformed_record", "unavailable_frame", "frame_order", "contract",
                      "device_identity", "device_resources", "ended", "interrupted",
                      "transport", "deadline", "os_error", "internal"})
_REASONS = {
    "malformed CRC record": "malformed_record",
    "VKMS CRC requires its frame counter and one checksum": "unavailable_frame",
    "CRC frame counter repeated or regressed": "frame_order",
    "CRC baseline is absent or already issued": "contract",
    "the observed CRTC is absent or ambiguous on its DRM device": "device_identity",
    "CRC reader requires exact scanout identities": "device_identity",
    "the VKMS scanout has no unique device without a render node": "device_identity",
    "the observed scanout device is not VKMS": "device_identity",
    "the observed DRM device was replaced": "device_identity",
    "the observed DRM device exposes no resources": "device_resources",
    "the observed DRM resources exceed the bound": "device_resources",
    "the observed connector is absent from its DRM device": "device_identity",
    "CRC capture ended before its result": "ended",
    "CRC reader start does not match its allocation": "contract",
    "CRC reader command is stale or out of order": "contract",
    "CRC reader received input before its outstanding reply": "contract",
    "CRC reader interrupted": "interrupted",
}


def failure_document(error, allocation, status):
    """Finite diagnostics only: never raw stderr, paths, keys or command text."""
    failure = "internal"
    if isinstance(error, CrcFailure):
        failure = _REASONS.get(str(error), "internal")
    elif isinstance(error, OSError):
        failure = "os_error"
    elif isinstance(error, InputFailure):
        failure = "deadline" if error.code == "deadline" else "transport"
    birth = status.get("birth", {})
    return {"schema": 1, "allocation": allocation, "phase": status.get("phase", "starting"),
            "open_stage": getattr(error, "crc_open_stage", None),
            "failure": failure, "errno": error.errno if isinstance(error, OSError) else None,
            "pid": birth.get("pid"), "start_ticks": birth.get("start_ticks"),
            "cleanup_failed": bool(getattr(error, "crc_cleanup_failed", False))}


@dataclass(frozen=True)
class CrcRecord:
    frame: int | None
    checksums: tuple[int, ...]


def parse_crc_record(raw: bytes) -> CrcRecord:
    """Parse the actual bounded kernel record, not shell-stripped text."""
    if (type(raw) is not bytes or not 23 <= len(raw) <= 122
            or re.fullmatch(rb"(?:0x[0-9a-f]{8}|XXXXXXXXXX)(?: 0x[0-9a-f]{8}){1,10}\n\x00", raw) is None):
        raise CrcFailure("malformed CRC record")
    frame, *checksums = raw[:-2].split(b" ")
    return CrcRecord(None if frame == b"XXXXXXXXXX" else int(frame, 16),
                     tuple(int(value, 16) for value in checksums))


class CrcHistory:
    """Bounded read-order evidence, with a single issued baseline fence."""

    def __init__(self):
        self.ordinal = 0
        self.latest = None
        self.baseline = None
        self.changed = None

    def consume(self, raw):
        record = parse_crc_record(raw)
        if record.frame is None or len(record.checksums) != 1:
            raise CrcFailure("VKMS CRC requires its frame counter and one checksum")
        if self.latest is not None:
            delta = (record.frame - self.latest["frame"]) & 0xffffffff
            if not 0 < delta < 0x80000000:
                raise CrcFailure("CRC frame counter repeated or regressed")
        self.ordinal += 1
        self.latest = {"ordinal": self.ordinal, "frame": record.frame,
                       "checksums": list(record.checksums)}
        if (self.baseline is not None and self.changed is None
                and record.checksums != tuple(self.baseline["checksums"])):
            self.changed = self.latest.copy()

    def fence(self):
        if self.latest is None or self.baseline is not None:
            raise CrcFailure("CRC baseline is absent or already issued")
        self.baseline = self.latest.copy()
        return self.baseline.copy()


def crtc_index(crtcs, requested):
    """DRM object handles and resource-array indices are distinct identities."""
    if (not 1 <= len(crtcs) <= 64 or len(set(crtcs)) != len(crtcs)
            or any(type(value) is not int or not 0 < value < 2**32 for value in crtcs)
            or crtcs.count(requested) != 1):
        raise CrcFailure("the observed CRTC is absent or ambiguous on its DRM device")
    return crtcs.index(requested)


class _Resources(ctypes.Structure):
    _fields_ = [("count_fbs", ctypes.c_int), ("fbs", ctypes.POINTER(ctypes.c_uint32)),
                ("count_crtcs", ctypes.c_int), ("crtcs", ctypes.POINTER(ctypes.c_uint32)),
                ("count_connectors", ctypes.c_int), ("connectors", ctypes.POINTER(ctypes.c_uint32)),
                ("count_encoders", ctypes.c_int), ("encoders", ctypes.POINTER(ctypes.c_uint32)),
                ("min_width", ctypes.c_uint32), ("max_width", ctypes.c_uint32),
                ("min_height", ctypes.c_uint32), ("max_height", ctypes.c_uint32)]


class _Version(ctypes.Structure):
    # libdrm's userspace drmVersion uses int lengths, unlike drm_version ioctl.
    # Void pointers avoid an unbounded implicit C-string read by ctypes.
    _fields_ = [("version_major", ctypes.c_int), ("version_minor", ctypes.c_int),
                ("version_patchlevel", ctypes.c_int), ("name_len", ctypes.c_int),
                ("name", ctypes.c_void_p), ("date_len", ctypes.c_int),
                ("date", ctypes.c_void_p), ("desc_len", ctypes.c_int), ("desc", ctypes.c_void_p)]


class VkmsCrcDevice:
    """Resolve only the exact observed scanout device and CRTC, then retain it."""

    def __init__(self, binding):
        self.fd = None
        self._open_stage = "binding"
        try:
            self._open(binding)
        except BaseException as error:
            error.crc_open_stage = self._open_stage
            raise

    def _open(self, binding):
        expected = {"device", "connector", "crtc"}
        if (type(binding) is not dict or set(binding) != expected
                or any(not uint(binding[key]) for key in expected)
                or any(binding[key] >= 2**32 for key in ("connector", "crtc"))):
            raise CrcFailure("CRC reader requires exact scanout identities")
        self._open_stage = "card_census"
        cards = [path for path in Path("/dev/dri").glob("card[0-9]*")
                 if path.stat().st_rdev == binding["device"]]
        if len(cards) != 1 or list(Path("/dev/dri").glob("renderD*")):
            raise CrcFailure("the VKMS scanout has no unique device without a render node")
        card = cards[0]
        self._open_stage = "card_open"
        descriptor = os.open(card, os.O_RDONLY | os.O_CLOEXEC)
        try:
            self._open_stage = "device_identity"
            if os.fstat(descriptor).st_rdev != binding["device"]:
                raise CrcFailure("the observed DRM device was replaced")
            self._open_stage = "driver"
            drm = ctypes.CDLL("libdrm.so.2")
            drm.drmGetVersion.argtypes = [ctypes.c_int]
            drm.drmGetVersion.restype = ctypes.POINTER(_Version)
            drm.drmFreeVersion.argtypes = [ctypes.POINTER(_Version)]
            drm.drmFreeVersion.restype = None
            version = drm.drmGetVersion(descriptor)
            if not version:
                raise CrcFailure("the observed scanout device is not VKMS")
            try:
                value = version.contents
                if (value.name_len != 4 or not value.name
                        or any(part < 0 for part in (value.version_major, value.version_minor,
                                                     value.version_patchlevel))
                        or ctypes.string_at(value.name, 5) != b"vkms\0"):
                    raise CrcFailure("the observed scanout device is not VKMS")
            finally:
                drm.drmFreeVersion(version)
            self._open_stage = "resources"
            drm.drmModeGetResources.argtypes = [ctypes.c_int]
            drm.drmModeGetResources.restype = ctypes.POINTER(_Resources)
            drm.drmModeFreeResources.argtypes = [ctypes.POINTER(_Resources)]
            resources = drm.drmModeGetResources(descriptor)
            if not resources:
                raise CrcFailure("the observed DRM device exposes no resources")
            try:
                value = resources.contents
                if not (1 <= value.count_crtcs <= 64 and 1 <= value.count_connectors <= 64):
                    raise CrcFailure("the observed DRM resources exceed the bound")
                index = crtc_index(list(value.crtcs[:value.count_crtcs]), binding["crtc"])
                if binding["connector"] not in value.connectors[:value.count_connectors]:
                    raise CrcFailure("the observed connector is absent from its DRM device")
            finally:
                drm.drmModeFreeResources(resources)
            self.binding = {**binding, "crtc_index": index}
            directory = Path("/sys/kernel/debug/dri", str(os.minor(binding["device"])),
                             f"crtc-{index}", "crc")
            # Source selection does not enable capture; opening data does.
            self._open_stage = "crc_control"
            (directory / "control").write_text("auto\n")  # atomic-write: exempt a debugfs control file
            self._open_stage = "crc_data"
            self.fd = os.open(directory / "data", os.O_RDONLY | os.O_NONBLOCK | os.O_CLOEXEC)
        finally:
            os.close(descriptor)

    def read(self):
        return os.read(self.fd, 122)

    def close(self):
        if self.fd is not None:
            descriptor, self.fd = self.fd, None
            os.close(descriptor)


def drain(device, history, budget, channel):
    """Reach EAGAIN, keeping the latest record; never claim a pipeline flush."""
    while True:
        budget.remaining()
        channel.check_peer()
        try:
            raw = device.read()
        except BlockingIOError:
            return
        if not raw:
            raise CrcFailure("CRC capture ended before its result")
        history.consume(raw)


def serve(channel, budget, allocation, *, device_factory=VkmsCrcDevice,
          birth=process_birth, wait=select.select, status=None):
    """One start, baseline, result and close; an uncertain reply is never replayed."""
    status = {} if status is None else status
    status.update(phase="starting", birth=birth())
    identity = {"schema": 1, "allocation": allocation, **status["birth"]}
    channel.write({**identity, "state": "starting"}, budget)
    status["phase"] = "start"
    start = channel.read(budget)
    if (type(start) is not dict or set(start) != {"operation", "allocation", "binding"}
            or start["operation"] != "start" or start["allocation"] != allocation):
        raise CrcFailure("CRC reader start does not match its allocation")
    status["phase"] = "open"
    device = device_factory(start["binding"])
    failure = None
    try:
        status["phase"] = "ready"
        channel.write({**identity, "state": "ready", "binding": device.binding}, budget)
        history = CrcHistory()
        phase = "baseline"
        while True:
            budget.remaining()
            readable, _, _ = wait([channel.reader, device.fd], [], [], budget.remaining())
            if device.fd in readable:
                drain(device, history, budget, channel)
            if channel.reader not in readable:
                continue
            request = channel.read(budget)
            if request == {"operation": "close", "allocation": allocation}:
                status["phase"] = "close"
                device.close()
                channel.write({"state": "closed", "allocation": allocation}, budget)
                return
            if phase == "finished" or request != {"operation": phase, "allocation": allocation}:
                raise CrcFailure("CRC reader command is stale or out of order")
            status["phase"] = phase
            while True:
                drain(device, history, budget, channel)
                if phase == "baseline" and history.latest is not None:
                    record = history.fence()
                    break
                if phase == "changed" and history.changed is not None:
                    record = history.changed
                    break
                readable, _, _ = wait([channel.reader, device.fd], [], [], budget.remaining())
                channel.check_peer()
                if channel.reader in readable:
                    raise CrcFailure("CRC reader received input before its outstanding reply")
            channel.write({"state": phase, "allocation": allocation, **record}, budget)
            phase = "changed" if phase == "baseline" else "finished"
            status["phase"] = phase
    except BaseException as error:
        failure = error
        raise
    finally:
        try:
            device.close()
        except BaseException:
            if failure is None:
                raise
            failure.crc_cleanup_failed = True


def main():
    allocation = allocation_id(sys.argv[1])
    budget = Budget(float(sys.argv[2]))

    def interrupted(_signum, _frame):
        raise CrcFailure("CRC reader interrupted")

    signal.signal(signal.SIGTERM, interrupted)
    signal.signal(signal.SIGALRM, interrupted)
    signal.setitimer(signal.ITIMER_REAL, budget.remaining())
    status = {}
    try:
        serve(JsonPipe(sys.stdin.fileno(), sys.stdout.fileno()), budget, allocation, status=status)
    except BaseException as error:
        print(json.dumps(failure_document(error, allocation, status), separators=(",", ":")),
              file=sys.stderr, flush=True)
        raise SystemExit(1) from None
    finally:
        signal.setitimer(signal.ITIMER_REAL, 0)


if __name__ == "__main__":
    main()
