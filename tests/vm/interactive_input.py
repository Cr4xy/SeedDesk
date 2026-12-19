#!/usr/bin/env python3
"""Supervisor-provisioned uinput touchpad over a root-only Unix socket accepting only complete
gestures (never arbitrary evdev packets or held contacts); every request path emits the full release
frame, and closing the uinput fd guarantees kernel release if killed.
"""

from __future__ import annotations

import json
import array
import fcntl
import os
from pathlib import Path
import select
import signal
import socket
import sys
import time

from evdev import AbsInfo, UInput, ecodes

from closed_gesture import double_click, validate_nonce


SOCKET = Path("/run/seeddesk-interactive-input/control.sock")
MAX_REQUEST_BYTES = 2048
MAX_CONTACTS = 4
MAX_STEPS = 32
MAX_DURATION_MS = 1000
MAX_AMOUNT = 10
AXIS_MAX = 32767
AXIS_RESOLUTION = 300  # units/mm: a roughly 109 mm square touch surface
# How often the accept loop looks at a stop request while no client connects.
# A pace: running out only lets the loop look again, and decides nothing.
ACCEPT_PACE_MILLISECONDS = 200


def capabilities() -> dict[int, list[object]]:
    absolute = lambda maximum, resolution=0: AbsInfo(0, 0, maximum, 0, 0, resolution)
    return {
        ecodes.EV_KEY: [
            ecodes.BTN_LEFT,
            ecodes.BTN_TOUCH,
            ecodes.BTN_TOOL_FINGER,
            ecodes.BTN_TOOL_DOUBLETAP,
            ecodes.BTN_TOOL_TRIPLETAP,
            ecodes.BTN_TOOL_QUADTAP,
        ],
        ecodes.EV_ABS: [
            (ecodes.ABS_X, absolute(AXIS_MAX, AXIS_RESOLUTION)),
            (ecodes.ABS_Y, absolute(AXIS_MAX, AXIS_RESOLUTION)),
            (ecodes.ABS_MT_SLOT, absolute(MAX_CONTACTS - 1)),
            (ecodes.ABS_MT_POSITION_X, absolute(AXIS_MAX, AXIS_RESOLUTION)),
            (ecodes.ABS_MT_POSITION_Y, absolute(AXIS_MAX, AXIS_RESOLUTION)),
            (ecodes.ABS_MT_TRACKING_ID, absolute(65535)),
        ],
    }


def tool_button(fingers: int) -> int:
    return {
        1: ecodes.BTN_TOOL_FINGER,
        2: ecodes.BTN_TOOL_DOUBLETAP,
        3: ecodes.BTN_TOOL_TRIPLETAP,
        4: ecodes.BTN_TOOL_QUADTAP,
    }[fingers]


def emit_contacts(ui: UInput, points: list[tuple[int, int]], *, begin: bool) -> None:
    for slot, (x, y) in enumerate(points):
        ui.write(ecodes.EV_ABS, ecodes.ABS_MT_SLOT, slot)
        if begin:
            ui.write(ecodes.EV_ABS, ecodes.ABS_MT_TRACKING_ID, slot + 1)
        ui.write(ecodes.EV_ABS, ecodes.ABS_MT_POSITION_X, x)
        ui.write(ecodes.EV_ABS, ecodes.ABS_MT_POSITION_Y, y)
    ui.write(ecodes.EV_ABS, ecodes.ABS_X, points[0][0])
    ui.write(ecodes.EV_ABS, ecodes.ABS_Y, points[0][1])
    if begin:
        ui.write(ecodes.EV_KEY, ecodes.BTN_TOUCH, 1)
        ui.write(ecodes.EV_KEY, tool_button(len(points)), 1)
    ui.syn()


def release_all(ui: UInput) -> None:
    for slot in range(MAX_CONTACTS):
        ui.write(ecodes.EV_ABS, ecodes.ABS_MT_SLOT, slot)
        ui.write(ecodes.EV_ABS, ecodes.ABS_MT_TRACKING_ID, -1)
    ui.write(ecodes.EV_KEY, ecodes.BTN_TOUCH, 0)
    for fingers in range(1, MAX_CONTACTS + 1):
        ui.write(ecodes.EV_KEY, tool_button(fingers), 0)
    ui.syn()


def validate(request: object) -> dict[str, object]:
    fields = {
        "operation",
        "gesture",
        "direction",
        "amount",
        "duration_ms",
        "steps",
        "fingers",
    }
    if not isinstance(request, dict) or set(request) not in (fields, fields | {"nonce"}):
        raise ValueError("gesture request has the wrong fields")
    if "nonce" in request:
        validate_nonce(request["nonce"])
    if request["operation"] != "gesture":
        raise ValueError("operation is not gesture")
    gesture = request["gesture"]
    direction = request["direction"]
    amount = request["amount"]
    duration = request["duration_ms"]
    steps = request["steps"]
    fingers = request["fingers"]
    if gesture not in ("scroll", "pinch", "swipe"):
        raise ValueError("unsupported gesture")
    if gesture == "pinch":
        if direction not in ("in", "out") or fingers != 2:
            raise ValueError("pinch requires two fingers and in or out")
    elif direction not in ("up", "down", "left", "right"):
        raise ValueError("scroll and swipe require a cardinal direction")
    if gesture == "scroll" and fingers != 2:
        raise ValueError("scroll requires two fingers")
    if gesture == "swipe" and fingers not in (3, 4):
        raise ValueError("swipe requires three or four fingers")
    if (
        not isinstance(amount, int)
        or isinstance(amount, bool)
        or not 1 <= amount <= MAX_AMOUNT
        or not isinstance(duration, int)
        or isinstance(duration, bool)
        or not 50 <= duration <= MAX_DURATION_MS
        or not isinstance(steps, int)
        or isinstance(steps, bool)
        or not 2 <= steps <= MAX_STEPS
    ):
        raise ValueError("gesture bounds were exceeded")
    return request


def initial_points(fingers: int) -> list[tuple[int, int]]:
    # Keep a two-finger pinch far enough apart that even the maximum inward
    # distance cannot cross the contacts. Three- and four-finger swipes need
    # less spacing and retain the same movement margin at either edge.
    spacing = {2: 10000, 3: 5000, 4: 4000}[fingers]
    start = 16384 - spacing * (fingers - 1) // 2
    return [(start + spacing * index, 16384) for index in range(fingers)]


def moved_points(
    original: list[tuple[int, int]], gesture: str, direction: str, distance: int
) -> list[tuple[int, int]]:
    if gesture == "pinch":
        sign = -1 if direction == "in" else 1
        center = sum(x for x, _ in original) // len(original)
        return [
            (center + (x - center) + sign * (-1 if x < center else 1) * distance, y)
            for x, y in original
        ]
    dx, dy = {
        "up": (0, -distance),
        "down": (0, distance),
        "left": (-distance, 0),
        "right": (distance, 0),
    }[direction]
    return [(x + dx, y + dy) for x, y in original]


def client_connected(poller: select.poll) -> bool:
    return not any(
        event & (select.POLLHUP | select.POLLERR | select.POLLNVAL)
        for _, event in poller.poll(0)
    )


def wait_until(deadline: float, poller: select.poll) -> None:
    while True:
        if not client_connected(poller):
            raise ConnectionError("gesture client disconnected")
        remaining = deadline - time.monotonic()
        if remaining <= 0:
            return
        time.sleep(min(remaining, 0.01))


def perform(ui: UInput, request: dict[str, object], client: socket.socket, *, on_started=lambda: None) -> None:
    fingers = int(request["fingers"])
    steps = int(request["steps"])
    duration = int(request["duration_ms"]) / 1000.0
    original = initial_points(fingers)
    total_distance = int(request["amount"]) * 450
    poller = select.poll()
    poller.register(client, select.POLLHUP | select.POLLERR | select.POLLNVAL)
    started = time.monotonic()
    emit_contacts(ui, original, begin=True)
    on_started()
    if "nonce" in request:
        client.sendall(json.dumps({"gesture_started": True, "nonce": request["nonce"],
            "kernel_contacts": kernel_contacts(ui)}, separators=(",", ":")).encode() + b"\n")
    for step in range(1, steps + 1):
        wait_until(started + duration * step / steps, poller)
        distance = total_distance * step // steps
        points = moved_points(
            original, str(request["gesture"]), str(request["direction"]), distance
        )
        if any(not 0 <= coordinate <= AXIS_MAX for point in points for coordinate in point):
            raise ValueError("gesture left the touchpad coordinate range")
        emit_contacts(ui, points, begin=False)


def kernel_contacts(ui):
    """Read held tracking IDs from the kernel, independently of our writes."""
    slots = array.array('i', [ecodes.ABS_MT_TRACKING_ID] + [0] * MAX_CONTACTS)
    # EVIOCGMTSLOTS: _IOC(_IOC_READ, 'E', 0x0a, buffer size).
    request = 0x80000000 | (len(slots) * slots.itemsize << 16) | (ord('E') << 8) | 0x0a
    fcntl.ioctl(ui.device.fd, request, slots, True)
    return list(slots)[1:]


def read_bounded_line(client: socket.socket, what: str) -> bytes:
    """Reads one size-bounded line from client without a timeout: loaded guests may delay peers, EOF
    is rejected, and silent live peers are bounded by the host's guest-command wait or guest
    lifetime.
    """
    encoded = bytearray()
    while b"\n" not in encoded:
        chunk = client.recv(min(512, MAX_REQUEST_BYTES + 1 - len(encoded)))
        if not chunk:
            raise ConnectionError(f"{what} ended before a line arrived")
        encoded.extend(chunk)
        if len(encoded) > MAX_REQUEST_BYTES:
            raise ValueError(f"{what} is too large")
    line, remainder = bytes(encoded).split(b"\n", 1)
    if remainder:
        raise ValueError(f"{what} carries more than one line")
    return line


def read_request(client: socket.socket) -> object:
    return json.loads(read_bounded_line(client, "request"))


class MouseOwnerPoisoned(RuntimeError):
    """A device whose last write is uncertain must close before another request."""


def perform_mouse(mouse: UInput, client: socket.socket, nonce: str,
                  stopping) -> dict:
    poller = select.poll()
    poller.register(client, select.POLLHUP | select.POLLERR | select.POLLNVAL)
    primary: BaseException | None = None

    def emit(down: bool) -> None:
        nonlocal primary
        try:
            mouse.write(ecodes.EV_KEY, ecodes.BTN_LEFT, int(down))
            mouse.syn()
        except BaseException as error:
            if primary is None:
                primary = error
            elif error is not primary:
                primary.add_note(f"mouse release also failed: {type(error).__name__}: {error}")
            raise

    try:
        return double_click(emit, lambda: not stopping() and client_connected(poller), nonce)
    except BaseException:
        if primary is not None:
            raise MouseOwnerPoisoned("mouse write was uncertain; retiring its input device") from primary
        raise


def serve() -> int:
    SOCKET.unlink(missing_ok=True)
    stopping = False
    last_gesture = None

    def stop(_signum: int, _frame: object) -> None:
        nonlocal stopping
        stopping = True

    signal.signal(signal.SIGTERM, stop)
    signal.signal(signal.SIGINT, stop)
    with UInput(
        capabilities(),
        name="SeedDesk VM Touchpad",
        phys="seeddesk-vm/input0",
        vendor=0x1D6B,
        product=0x0101,
        version=1,
        input_props=[ecodes.INPUT_PROP_POINTER],
    ) as ui, UInput(
        {ecodes.EV_KEY: [ecodes.BTN_LEFT], ecodes.EV_REL: [ecodes.REL_X, ecodes.REL_Y]},
        name="SeedDesk VM Gesture Mouse", phys="seeddesk-vm/gesture0",
        bustype=ecodes.BUS_VIRTUAL,
    ) as mouse, socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as server:
        server.bind(os.fspath(SOCKET))
        os.chmod(SOCKET, 0o600)
        server.listen(1)
        # The listening socket keeps no limit, which every accepted socket
        # would inherit; the loop paces its look at a stop request by poll.
        arrivals = select.poll()
        arrivals.register(server, select.POLLIN)
        try:
            while not stopping:
                if not arrivals.poll(ACCEPT_PACE_MILLISECONDS):
                    continue
                client, _ = server.accept()
                with client:
                    try:
                        request = read_request(client)
                        if request == {"operation": "status"}:
                            answer = {"ok": True, "device": "touchpad",
                                "kernel_contacts": kernel_contacts(ui), "last_gesture": last_gesture}
                        elif isinstance(request, dict) and request.get("operation") == "double_click":
                            if set(request) != {"operation", "nonce"}:
                                raise ValueError("mouse gesture request has the wrong fields")
                            nonce = validate_nonce(request["nonce"])
                            receipt = perform_mouse(mouse, client, nonce, lambda: stopping)
                            answer = {"ok": True, "sequence": receipt}
                        else:
                            request = validate(request)
                            last_gesture = {"nonce": request.get("nonce"), "started": False,
                                "completed": False, "disconnected": False}
                            def began():
                                last_gesture["started"] = True
                            try:
                                perform(ui, request, client, on_started=began)
                                last_gesture["completed"] = True
                            except ConnectionError:
                                last_gesture["disconnected"] = True
                                raise
                            answer = {"ok": True, "contacts_released": True}
                    except MouseOwnerPoisoned:
                        # Escape the request loop: context exit destroys the
                        # uinput owner before systemd may restart this fixture.
                        raise
                    except Exception as error:
                        answer = {"ok": False, "error": str(error)[:160]}
                    finally:
                        release_all(ui)
                    try:
                        client.sendall(json.dumps(answer, separators=(",", ":")).encode() + b"\n")
                    except OSError:
                        pass
        finally:
            release_all(ui)
            SOCKET.unlink(missing_ok=True)
    return 0


def call(request: dict[str, object]) -> int:
    encoded = json.dumps(request, separators=(",", ":")).encode() + b"\n"
    if len(encoded) > MAX_REQUEST_BYTES:
        raise SystemExit("interactive input request is too large")
    with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as client:
        # Intentional omission of socket timeout: gesture duration varies with guest load, and the
        # host's guest-command bound (or guest lifetime) ends a wedged service.
        client.connect(os.fspath(SOCKET))
        client.sendall(encoded)
        answer = read_bounded_line(client, "answer")
    decoded = json.loads(answer)
    if not decoded.get("ok"):
        print(decoded.get("error", "interactive input was refused"), file=sys.stderr)
        return 1
    if request.get("operation") in ("double_click", "status"):
        print(json.dumps(decoded, separators=(",", ":")))
    return 0


def main(arguments: list[str]) -> int:
    if arguments == ["serve"]:
        return serve()
    if arguments == ["status"]:
        return call({"operation": "status"})
    if len(arguments) == 2 and arguments[0] == "double-click":
        return call({"operation": "double_click", "nonce": validate_nonce(arguments[1])})
    if len(arguments) == 2 and arguments[0] == "gesture":
        request = json.loads(arguments[1])
        if not isinstance(request, dict):
            raise SystemExit("gesture must be a JSON object")
        return call({**request, "operation": "gesture"})
    raise SystemExit("usage: interactive-input serve|status|gesture JSON|double-click NONCE")


if __name__ == "__main__":
    raise SystemExit(main(sys.argv[1:]))
