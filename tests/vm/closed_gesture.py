"""Produce and validate one closed mouse gesture in the guest clock (kernel uinput fixture,
independent of QEMU USB conformance). Certifies producer edges only, never compositor acceptance or
app outcome.
"""
from __future__ import annotations

from dataclasses import dataclass
import re
import time
from typing import Callable


DEVICE_CLASS = "virtual_relative"
CLOCK = "guest_monotonic"
HOLD_NS = 80_000_000
GAP_NS = 80_000_000
MAX_PRESS_INTERVAL_NS = 300_000_000
MAX_SEQUENCE_NS = 600_000_000


def validate_nonce(nonce: object) -> str:
    if not isinstance(nonce, str) or re.fullmatch(r"[0-9a-f]{32}", nonce) is None:
        raise ValueError("a gesture needs one fresh 128-bit request nonce")
    return nonce


@dataclass(frozen=True)
class GestureClock:
    now: Callable[[], int] = time.monotonic_ns
    sleep: Callable[[float], None] = time.sleep


def double_click(emit: Callable[[bool], None], connected: Callable[[], bool],
                 nonce: str, *, clock: GestureClock = GestureClock()) -> dict:
    """Own every edge and release without catch-up bursts after delayed wakes, starting each minimum
    hold after the prior write completes and aborting before exceeding max interval. Always attempts
    final release on cancel or uncertain writes; caller owns the uinput FD for process-death
    cleanup.
    """
    nonce = validate_nonce(nonce)
    edges = []
    started = clock.now()
    held = False
    failure = None

    def check() -> None:
        if not connected():
            raise ConnectionError("gesture client disconnected")
        if clock.now() - started > MAX_SEQUENCE_NS:
            raise TimeoutError("the guest could not produce a bounded mouse gesture")

    def wait_after(previous: int, duration: int) -> None:
        while True:
            check()
            remaining = previous + duration - clock.now()
            if remaining <= 0:
                return
            clock.sleep(min(remaining / 1_000_000_000, .010))

    try:
        for index, down in enumerate((True, False, True, False)):
            if edges:
                wait_after(edges[-1]["after_ns"], HOLD_NS if held else GAP_NS)
            check()
            before = clock.now()
            if index == 2 and before - edges[0]["before_ns"] > MAX_PRESS_INTERVAL_NS:
                raise TimeoutError("the guest missed the second-press interval")
            # Arm cleanup before the write: failure leaves delivery unknown.
            if down:
                held = True
            emit(down)
            after = clock.now()
            edges.append({"down": down, "before_ns": before, "after_ns": after})
            held = down
        receipt = {"schema": 1, "nonce": nonce, "clock": CLOCK,
                   "device_class": DEVICE_CLASS, "edges": edges,
                   "released": True}
        validate_receipt(receipt, nonce)
        return receipt
    except BaseException as error:
        failure = error
        raise
    finally:
        if held:
            try:
                emit(False)
            except BaseException as error:
                if failure is None:
                    raise
                failure.add_note("mouse release also failed: " + type(error).__name__)


def validate_receipt(receipt: object, nonce: str) -> float:
    validate_nonce(nonce)
    if (not isinstance(receipt, dict)
            or set(receipt) != {"schema", "nonce", "clock", "device_class", "edges", "released"}
            or type(receipt["schema"]) is not int or receipt["schema"] != 1
            or receipt["nonce"] != nonce or receipt["clock"] != CLOCK
            or receipt["device_class"] != DEVICE_CLASS or receipt["released"] is not True):
        raise ValueError("the mouse gesture returned no matching producer receipt")
    edges = receipt["edges"]
    if not isinstance(edges, list) or len(edges) != 4:
        raise ValueError("the mouse gesture did not produce four edges")
    for index, (edge, down) in enumerate(zip(edges, (True, False, True, False))):
        if (not isinstance(edge, dict) or set(edge) != {"down", "before_ns", "after_ns"}
                or edge["down"] is not down
                or type(edge["before_ns"]) is not int or type(edge["after_ns"]) is not int
                or not 0 <= edge["before_ns"] <= edge["after_ns"]):
            raise ValueError("the mouse gesture returned a malformed edge")
        if index:
            minimum = HOLD_NS if index % 2 else GAP_NS
            if edge["before_ns"] - edges[index - 1]["after_ns"] < minimum:
                raise ValueError("the mouse gesture compressed its input edges")
    # A write is bracketed, not assumed instantaneous. Use the widest interval.
    interval = edges[2]["after_ns"] - edges[0]["before_ns"]
    if interval > MAX_PRESS_INTERVAL_NS or edges[-1]["after_ns"] - edges[0]["before_ns"] > MAX_SEQUENCE_NS:
        raise ValueError("the mouse gesture exceeded its guest-clock interval")
    return interval / 1_000_000_000
