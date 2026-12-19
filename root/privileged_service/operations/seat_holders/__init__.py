"""Fixed read-only scan: which programs hold the seat's display and input devices.

It runs in the unprivileged process-io unit, which may read every process's
descriptor links but write nothing, and answers only the root control
service, which records the result as a broker's exit evidence.
"""
from __future__ import annotations

import json
import os
import re

from ...core import APPLIED, NOT_YOURS, Operation, Refused

MAX_HOLDERS = 512
MAX_PROCESSES = 4096
MAX_DESCRIPTORS = 4096
MAX_DEVICES = 256
DEVICES = (("/sys/class/drm", re.compile(r"card[0-9]+"), "/dev/dri/", "drm"),
           ("/sys/class/input", re.compile(r"event[0-9]+"), "/dev/input/", "input"))


def seat0(major_minor: str) -> bool | None:
    """Whether udev puts the device on seat0; None when that is unreadable."""
    if not re.fullmatch(r"[0-9]+:[0-9]+", major_minor):
        return None
    try:
        fd = os.open(f"/run/udev/data/c{major_minor}", os.O_RDONLY | os.O_CLOEXEC | os.O_NOFOLLOW | os.O_NONBLOCK)
    except FileNotFoundError:
        return True  # Untagged devices belong to seat0.
    except OSError:
        return None
    with os.fdopen(fd, "rb") as properties:
        if os.fstat(properties.fileno()).st_uid != 0:
            return None
        data = properties.read(65537)
    if len(data) > 65536:
        return None
    for line in data.decode("utf-8", "replace").splitlines():
        if line.startswith("E:ID_SEAT="):
            return line == "E:ID_SEAT=seat0"
    return True


def devices() -> tuple[dict[str, str], bool]:
    found, complete = {}, True
    for directory, name, prefix, kind in DEVICES:
        try:
            names = sorted(os.listdir(directory))
        except OSError:
            complete = False
            continue
        if len(names) > MAX_DEVICES:
            complete = False
            names = names[:MAX_DEVICES]
        for entry in names:
            if not name.fullmatch(entry):
                continue
            try:
                with open(f"{directory}/{entry}/dev", encoding="ascii") as number:
                    major_minor = number.read(32).strip()
            except OSError:
                complete = False
                continue
            on_seat = seat0(major_minor)
            if on_seat is None:
                complete = False
            elif on_seat:
                found[prefix + entry] = kind
    return found, complete


def holders(deadline) -> tuple[list[dict], bool]:
    seat, complete = devices()
    result = []
    try:
        processes = [name for name in os.listdir("/proc") if name.isdecimal()]
    except OSError:
        return result, False
    if len(processes) > MAX_PROCESSES:
        complete, processes = False, processes[:MAX_PROCESSES]
    for name in processes:
        deadline.remaining()
        try:
            uid = os.stat(f"/proc/{name}").st_uid
            with open(f"/proc/{name}/comm", encoding="utf-8", errors="replace") as comm:
                command = comm.read(64).rstrip("\n")
            descriptors = os.listdir(f"/proc/{name}/fd")
        except FileNotFoundError:
            continue
        except OSError:
            complete = False
            continue
        if len(descriptors) > MAX_DESCRIPTORS:
            complete, descriptors = False, descriptors[:MAX_DESCRIPTORS]
        kinds = set()
        for descriptor in descriptors:
            try:
                # readlink names the kernel's path; it never asks the file's
                # own filesystem for attributes.
                kind = seat.get(os.readlink(f"/proc/{name}/fd/{descriptor}"))
            except FileNotFoundError:
                continue
            except OSError:
                complete = False
                continue
            if kind:
                kinds.add(kind)
        for kind in sorted(kinds):
            result.append({"pid": int(name), "uid": uid, "name": command, "device_kind": kind})
        if len(result) > MAX_HOLDERS:
            return result[:MAX_HOLDERS], False
    return result, complete


def handle(request):
    # Only the root control service asks, for the record it keeps.
    if request.peer_uid != 0:
        raise Refused(NOT_YOURS)
    found, complete = holders(request.deadline)
    return APPLIED, json.dumps({"complete": complete, "holders": found},
                               separators=(",", ":")).encode()


OPERATION = Operation(7, handle, service="process-io", seconds=8)
