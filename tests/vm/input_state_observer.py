#!/usr/bin/env python3
"""Content-free Linux evdev observer run in the guest by both the VM acceptance harness and
Mutator's agent-facing VM controller: tracks key/button levels, local monotonic wheel sequences
(without claiming persistent state), and cumulative virtio relative motion for causal button
ordering. Bounded device class and separate evdev/receipt clocks are diagnostic only; initial
snapshots have no invented event time.
"""

from __future__ import annotations

import json
import os
from pathlib import Path
import re
import select
import sys
import time


# QEMU qcodes and their Linux evdev positions.  The Rust controller keeps the
# same table because it must translate a validated tool request before this
# observer answers; test_vm_interactive.py proves the two copies agree.
ACKNOWLEDGED_QCODE_TO_EVDEV = {
    "esc": 1,
    "1": 2,
    "2": 3,
    "3": 4,
    "4": 5,
    "5": 6,
    "6": 7,
    "7": 8,
    "8": 9,
    "9": 10,
    "0": 11,
    "minus": 12,
    "equal": 13,
    "backspace": 14,
    "tab": 15,
    "q": 16,
    "w": 17,
    "e": 18,
    "r": 19,
    "t": 20,
    "y": 21,
    "u": 22,
    "i": 23,
    "o": 24,
    "p": 25,
    "bracket_left": 26,
    "bracket_right": 27,
    "ret": 28,
    "ctrl": 29,
    "a": 30,
    "s": 31,
    "d": 32,
    "f": 33,
    "g": 34,
    "h": 35,
    "j": 36,
    "k": 37,
    "l": 38,
    "semicolon": 39,
    "apostrophe": 40,
    "grave_accent": 41,
    "shift": 42,
    "backslash": 43,
    "z": 44,
    "x": 45,
    "c": 46,
    "v": 47,
    "b": 48,
    "n": 49,
    "m": 50,
    "comma": 51,
    "dot": 52,
    "slash": 53,
    "shift_r": 54,
    "alt": 56,
    "spc": 57,
    "f1": 59,
    "f2": 60,
    "f3": 61,
    "f4": 62,
    "f5": 63,
    "f6": 64,
    "f7": 65,
    "f8": 66,
    "f9": 67,
    "f10": 68,
    "less": 86,
    "f11": 87,
    "f12": 88,
    "ctrl_r": 97,
    "print": 99,
    "alt_r": 100,
    "home": 102,
    "up": 103,
    "pgup": 104,
    "left": 105,
    "right": 106,
    "end": 107,
    "down": 108,
    "pgdn": 109,
    "insert": 110,
    "delete": 111,
    "meta_l": 125,
    "meta_r": 126,
    "compose": 127,
}

ACKNOWLEDGED_POINTER_BUTTON_CODES = (
    0x110,  # BTN_LEFT
    0x111,  # BTN_RIGHT
    0x112,  # BTN_MIDDLE
    0x113,  # BTN_SIDE
)
ACKNOWLEDGED_HORIZONTAL_WHEEL_CODE = 6  # REL_HWHEEL
ACKNOWLEDGED_VERTICAL_WHEEL_CODE = 8  # REL_WHEEL
ACKNOWLEDGED_INPUT_CODES = tuple(
    sorted(
        {
            *ACKNOWLEDGED_QCODE_TO_EVDEV.values(),
            *ACKNOWLEDGED_POINTER_BUTTON_CODES,
        }
    )
)
ACKNOWLEDGED_RELATIVE_CODES = (
    ACKNOWLEDGED_HORIZONTAL_WHEEL_CODE,
    ACKNOWLEDGED_VERTICAL_WHEEL_CODE,
)
# QEMU's virtio-input HID devices declare BUS_VIRTUAL with vendor 0x0627, which
# distinguishes them from guest uinput fixtures (such as the touchpad and
# gesture mouse) without inspecting device names or paths.
QEMU_VIRTIO_INPUT_VENDOR = 0x0627


def use_monotonic_clock(device) -> int:
    """Select CLOCK_MONOTONIC via EVIOCSCLOCKID on this owned fd only at startup before initial
    levels or business input, because EVIOCSCLOCKID can discard already queued events (never affects
    other descriptors or the physical device).
    """
    import fcntl
    import struct
    fcntl.ioctl(device.fd, 0x400445A0, struct.pack("i", time.CLOCK_MONOTONIC))
    return os.fstat(device.fd).st_rdev


def serve(*, monotonic: bool = False, identity: str | None = None) -> None:
    # Keep the declarative tables importable by host-side conformance tests on
    # machines that deliberately do not have python-evdev. Only the guest
    # process which actually opens evdev needs the package.
    from evdev import InputDevice, ecodes, list_devices

    if identity is not None and re.fullmatch(r"[0-9a-f]{32}", identity) is None:
        raise ValueError("input observer identity must be a fresh allocation")

    devices = []
    key_states: dict[int, dict[int, bool]] = {}
    relative_capabilities: dict[int, set[int]] = {}
    relative_sequences = {code: 0 for code in ACKNOWLEDGED_RELATIVE_CODES}
    relative_mouse_devices: set[int] = set()
    device_classes: dict[int, str] = {}
    event_sequence = 0
    kernel_devices: dict[int, int] = {}
    inventory = []
    device_ordinals = {}
    # The declared virtio tablet's absolute axes, normalized to QEMU's 0..32767
    # as the harness states positions: its bounds per device, the position
    # last reported, and the one its current report is building.
    tablet_axes: dict[int, tuple] = {}
    tablet_positions: dict[int, list[int]] = {}

    for path in list_devices():
        device = None
        try:
            device = InputDevice(path)
            capabilities = device.capabilities()
            keys = set(capabilities.get(ecodes.EV_KEY, ())).intersection(
                ACKNOWLEDGED_INPUT_CODES
            )
            relative = set(capabilities.get(ecodes.EV_REL, ())).intersection(
                ACKNOWLEDGED_RELATIVE_CODES
            )
            virtio_hid = (
                device.info.bustype == ecodes.BUS_VIRTUAL
                and getattr(device.info, "vendor", None) == QEMU_VIRTIO_INPUT_VENDOR
            )
            raw_mouse = virtio_hid and bool(
                set(capabilities.get(ecodes.EV_REL, ())).intersection(
                    {ecodes.REL_X, ecodes.REL_Y}
                )
            )
            absolute_codes = {axis[0] if isinstance(axis, tuple) else axis
                              for axis in capabilities.get(ecodes.EV_ABS, ())}
            multitouch_codes = {
                getattr(ecodes, "ABS_MT_SLOT", 0x2F),
                getattr(ecodes, "ABS_MT_POSITION_X", 0x35),
            }
            tablet = (
                virtio_hid
                and {ecodes.ABS_X, ecodes.ABS_Y}.issubset(absolute_codes)
                and not multitouch_codes.intersection(absolute_codes)
            )
            if not keys and not relative and not raw_mouse and not tablet:
                device.close()
                continue
            if monotonic:
                kernel_devices[device.fd] = use_monotonic_clock(device)
            active = set(device.active_keys()) if keys else set()
            devices.append(device)
            key_states[device.fd] = {code: code in active for code in keys}
            relative_capabilities[device.fd] = relative
            device_classes[device.fd] = (
                "virtio_relative" if raw_mouse else
                "tablet" if tablet else "other"
            )
            if identity is not None:
                if len(inventory) >= 64:
                    raise RuntimeError("input observer device inventory exceeded its bound")
                number = os.fstat(device.fd).st_rdev
                target = os.path.realpath(f"/sys/dev/char/{os.major(number)}:{os.minor(number)}/device")
                matches = [part for part in Path(target).parts if re.fullmatch(r"input[0-9]+", part)]
                if len(matches) != 1:
                    raise RuntimeError("input observer device has no exact kernel incarnation")
                ordinal = len(inventory) + 1
                device_ordinals[device.fd] = ordinal
                inventory.append({"ordinal": ordinal, "kernel_device": number,
                                  "kernel_input_id": int(matches[0][5:]),
                                  "device_class": device_classes[device.fd]})
            if raw_mouse:
                relative_mouse_devices.add(device.fd)
            if tablet:
                axes = tuple(device.absinfo(code) for code in (ecodes.ABS_X, ecodes.ABS_Y))
                if all(axis.max > axis.min for axis in axes):
                    tablet_axes[device.fd] = tuple((axis.min, axis.max) for axis in axes)
                    tablet_positions[device.fd] = [axis.value for axis in axes]
        except OSError:
            if device is not None:
                device.close()
            if identity is not None:
                raise

    if identity is not None:
        stat = Path("/proc/self/stat").read_text().rsplit(")", 1)[1].split()
        print(json.dumps({"observer_ready": {"allocation": identity, "pid": os.getpid(),
              "start_ticks": int(stat[19]), "devices": inventory}}, separators=(",", ":")), flush=True)

    def edge_evidence(device, event) -> dict:
        """Separates observer receipt time from the evdev event clock (CLOCK_REALTIME normally,
        CLOCK_MONOTONIC at startup before initial snapshots/dispatch in exact-input mode),
        bracketing received_realtime with monotonic reads to expose realtime steps and descheduling
        without conflating observer scheduling delay with kernel delivery time; device class uses
        only bus/capabilities, never name or path.
        """
        nonlocal event_sequence
        received_monotonic = time.monotonic_ns()
        received_realtime = time.time_ns()
        after_realtime = time.monotonic_ns()
        event_sequence += 1
        return {
            "sequence": event_sequence,
            "device_class": device_classes[device.fd],
            **({"device_ordinal": device_ordinals[device.fd]} if identity is not None else {}),
            "type": event.type,
            "code": event.code,
            "value": event.value,
            **({"kernel_monotonic_ns": event.sec * 1_000_000_000 + event.usec * 1_000,
                "kernel_device": kernel_devices[device.fd]} if monotonic else
               {"kernel_realtime_ns": event.sec * 1_000_000_000 + event.usec * 1_000}),
            "observer_monotonic_ns": received_monotonic,
            "observer_realtime_ns": received_realtime,
            "observer_monotonic_after_realtime_ns": after_realtime,
        }

    def report_key(code: int, transitioned: bool = False, *, edge: dict | None = None) -> None:
        holders = [state[code] for state in key_states.values() if code in state]
        print(
            json.dumps(
                {
                    "code": code,
                    "available": bool(holders),
                    "held": any(holders),
                    "transitioned": transitioned,
                    **({"edge": edge} if edge is not None else {}),
                },
                separators=(",", ":"),
            ),
            flush=True,
        )

    def report_relative(code: int, value: int, *, edge: dict | None = None) -> None:
        available = any(
            code in capabilities for capabilities in relative_capabilities.values()
        )
        print(
            json.dumps(
                {
                    "code": code,
                    "available": available,
                    "sequence": relative_sequences[code],
                    "value": value,
                    **({"edge": edge} if edge is not None else {}),
                },
                separators=(",", ":"),
            ),
            flush=True,
        )

    def report_absolute() -> None:
        """Reports the kernel's last virtio tablet position only when exactly one virtio tablet
        exists; any other count reports unavailable so the harness reads the kernel directly.
        """
        available = len(tablet_axes) == 1
        x = y = 0
        if available:
            (fd, bounds), = tablet_axes.items()
            x, y = (round((value - low) * 32767 / (high - low))
                    for value, (low, high) in zip(tablet_positions[fd], bounds))
        print(json.dumps({"absolute": {"available": available, "x": x, "y": y}},
                         separators=(",", ":")), flush=True)

    report_absolute()
    for code in ACKNOWLEDGED_INPUT_CODES:
        report_key(code)
    for code in ACKNOWLEDGED_RELATIVE_CODES:
        report_relative(code, 0)
    print(
        json.dumps(
            {
                "relative": {
                    "available": bool(relative_mouse_devices),
                    "dx": 0,
                    "dy": 0,
                }
            },
            separators=(",", ":"),
        ),
        flush=True,
    )

    while devices:
        for device in select.select(devices, (), ())[0]:
            for event in device.read():
                if event.type == ecodes.EV_SYN and event.code == ecodes.SYN_DROPPED:
                    print('{"observer_failed":{"reason":"kernel_overflow"}}', flush=True)
                    return
                if device.fd in tablet_axes:
                    if event.type == ecodes.EV_ABS and event.code in (ecodes.ABS_X, ecodes.ABS_Y):
                        tablet_positions[device.fd][0 if event.code == ecodes.ABS_X else 1] = event.value
                    elif event.type == ecodes.EV_SYN and event.code == ecodes.SYN_REPORT:
                        report_absolute()
                if event.type == ecodes.EV_KEY and event.code in ACKNOWLEDGED_INPUT_CODES:
                    edge = edge_evidence(device, event)
                    key_states[device.fd][event.code] = event.value != 0
                    # Value 2 is automatic repeat, not a new physical down
                    # edge. Preserve its current level for diagnostics without
                    # allowing it to satisfy an edge-specific acknowledgement.
                    report_key(event.code, event.value in (0, 1), edge=edge)
                elif (
                    event.type == ecodes.EV_REL
                    and event.code in ACKNOWLEDGED_RELATIVE_CODES
                    and event.value != 0
                ):
                    edge = edge_evidence(device, event)
                    relative_sequences[event.code] += 1
                    report_relative(event.code, event.value, edge=edge)
                elif (
                    event.type == ecodes.EV_REL
                    and device.fd in relative_mouse_devices
                ):
                    dx = event.value if event.code == ecodes.REL_X else 0
                    dy = event.value if event.code == ecodes.REL_Y else 0
                    if dx or dy:
                        print(
                            json.dumps(
                                {
                                    "edge": edge_evidence(device, event),
                                    "relative": {
                                        "available": True,
                                        "dx": dx,
                                        "dy": dy,
                                    }
                                },
                                separators=(",", ":"),
                            ),
                            flush=True,
                        )


if __name__ == "__main__":
    identity = sys.argv[sys.argv.index("--identity") + 1] if "--identity" in sys.argv[1:] else None
    serve(monotonic="--monotonic" in sys.argv[1:], identity=identity)
