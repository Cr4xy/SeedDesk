from __future__ import annotations

import json
from pathlib import Path
import shlex
import subprocess
import time
from typing import TYPE_CHECKING

from .margins import MarginKind, bounded_wait
from .core import require
from .operation import current_deadline, event_seconds

if TYPE_CHECKING:
    from .guest import Guest
from .visual import cursor_tip
from .visual_constants import ACTION_OUTCOME_TIMEOUT
from .pointer import absolute_axis, move_mouse_relative, send_pointer_motion


#: How long the first corner is looked at for the desktop's arrow before the
#: other corner is tried instead.
CORNER_ARROW_PATIENCE = 10.0
#: Where the pointer is driven, and the step back from that corner it then takes.
FIRST_CORNER = ((-70, 70), (30, -60))
LAST_CORNER = ((-70, -70), (30, 60))


def park_pointer_on_the_desktop(
    guest: Guest, screen: tuple[int, int], name: str
) -> None:
    """Move pointer onto the desktop (not edges, where clamped arrows clip, and away from app custom
    cursors) and poll for paint under load; first corner times out in 10s if covered by an app,
    while the last corner fails if expired.
    """
    screen_width, screen_height = screen
    area = (0, 0, screen_width - 1, screen_height - 1)

    def stand(index: int, corner: tuple[tuple[int, int], tuple[int, int]]) -> Path:
        (x, y), inset = corner
        for _ in range(30):
            send_pointer_motion(guest, x, y)
            time.sleep(0.03)
        move_mouse_relative(guest, *inset)
        return guest.work / f"{name}-{index}.ppm"

    def drawn(frame: Path) -> bool:
        guest.hmp(f"screendump {frame}")
        return cursor_tip(frame, area) is not None

    frame = stand(0, FIRST_CORNER)
    with bounded_wait(MarginKind.FRAME_UPDATE, CORNER_ARROW_PATIENCE) as wait:
        while True:
            if drawn(frame):
                wait.matched = True
                return
            if wait.expired:
                break
            time.sleep(0.1)
    frame = stand(1, LAST_CORNER)
    with bounded_wait(MarginKind.FRAME_UPDATE,
                      event_seconds(CORNER_ARROW_PATIENCE, "the desktop's arrow on an empty corner")) as wait:
        while True:
            if drawn(frame):
                wait.matched = True
                return
            if wait.expired:
                break
            time.sleep(0.1)
    require(
        False,
        f"the desktop's own arrow is nowhere on an empty corner of the screen before {name}",
        "draw the desktop's own cursor wherever no application has set one",
        f"open {guest.work}/{name}-0.ppm",
    )


def qmp_multitouch_event(
    kind: str, slot: int, tracking_id: int, axis: str, value: int
) -> dict[str, object]:
    return {
        "type": "mtt",
        "data": {
            "type": kind,
            "slot": slot,
            "tracking-id": tracking_id,
            "axis": axis,
            "value": value,
        },
    }


def send_multitouch_frame(
    guest: Guest, events: list[dict[str, object]]
) -> None:
    response = guest.qmp(
        "input-send-event",
        {"device": "display0", "head": 0, "events": events},
    )
    require(
        "error" not in response,
        f"QEMU refused a bounded multitouch frame: {response}",
        "keep the display-associated virtio multitouch device and QMP mtt route",
        "inspect the retained QEMU serial log",
    )


def touch_axis(coordinate: int, extent: int) -> int:
    return absolute_axis(coordinate, extent)


INTERRUPT_STARTED_GESTURE = r'''
import json, socket, sys, uuid
request = json.loads(sys.argv[1])
nonce = uuid.uuid4().hex
request.update(operation='gesture', nonce=nonce)
with socket.socket(socket.AF_UNIX, socket.SOCK_STREAM) as client:
    client.settimeout(float(sys.argv[2]))
    client.connect('/run/seeddesk-interactive-input/control.sock')
    client.sendall(json.dumps(request).encode() + b'\n')
    with client.makefile('rb') as stream:
        started = json.loads(stream.readline(2049))
        if (started.get('gesture_started') is not True or started.get('nonce') != nonce
                or sum(contact >= 0 for contact in started.get('kernel_contacts', [])) != request['fingers']):
            raise RuntimeError('no matching gesture-started receipt with held kernel contacts')
        client.shutdown(socket.SHUT_RDWR)
print(json.dumps({'nonce': nonce, 'started': started}))
'''


def interrupted_gesture_released(report, nonce):
    """True for proven disconnect cleanup; False for a natural finish to retry."""
    last = report.get('last_gesture')
    if report.get('ok') is not True or not isinstance(last, dict) or last.get('nonce') != nonce:
        raise RuntimeError('the touch service returned no matching gesture outcome')
    if last.get('started') is not True:
        raise RuntimeError('the interrupted gesture never started')
    if last.get('completed') is True:
        return False
    if last.get('disconnected') is not True or report.get('kernel_contacts') != [-1] * 4:
        raise RuntimeError('the disconnected gesture left held kernel contacts or no cleanup receipt')
    return True


def verify_touchscreen_and_touchpad_input(
    guest: Guest,
    state: str,
    target: tuple[int, int],
    viewport: tuple[int, int],
) -> None:
    service = guest.ssh(
        "sudo systemctl is-active seeddesk-interactive-input.service", check=False
    )
    require(
        service.returncode == 0 and service.stdout.strip() == "active",
        f"the bounded touchpad helper is not active: {service.stdout} {service.stderr}",
        "provision the root-owned uinput touchpad before SeedDesk starts",
        "systemctl status seeddesk-interactive-input.service",
    )
    x = touch_axis(target[0], viewport[0])
    y = touch_axis(target[1], viewport[1])
    moved_x = touch_axis(min(target[0] + 20, viewport[0] - 1), viewport[0])
    tracking = 41

    # Begin then cancel first: this is the same generic release event the VM
    # controller sends when a request is interrupted. A second closed sequence
    # proves no contact from the cancelled one remains wedged.
    send_multitouch_frame(
        guest,
        [
            qmp_multitouch_event("begin", 0, tracking, "x", x),
            qmp_multitouch_event("data", 0, tracking, "x", x),
            qmp_multitouch_event("data", 0, tracking, "y", y),
        ],
    )
    send_multitouch_frame(
        guest, [qmp_multitouch_event("cancel", 0, -1, "x", 0)]
    )
    send_multitouch_frame(
        guest,
        [
            qmp_multitouch_event("begin", 0, tracking + 1, "x", x),
            qmp_multitouch_event("data", 0, tracking + 1, "x", x),
            qmp_multitouch_event("data", 0, tracking + 1, "y", y),
        ],
    )
    send_multitouch_frame(
        guest,
        [
            qmp_multitouch_event("update", 0, tracking + 1, "x", moved_x),
            qmp_multitouch_event("data", 0, tracking + 1, "x", moved_x),
            qmp_multitouch_event("data", 0, tracking + 1, "y", y),
        ],
    )
    send_multitouch_frame(
        guest,
        [
            qmp_multitouch_event("data", 0, tracking + 1, "x", moved_x),
            qmp_multitouch_event("data", 0, tracking + 1, "y", y),
            qmp_multitouch_event("end", 0, -1, "x", moved_x),
        ],
    )

    def gesture(
        kind: str,
        direction: str,
        *,
        fingers: int,
        duration_ms: int = 300,
        steps: int = 12,
    ) -> subprocess.CompletedProcess[str]:
        request = json.dumps(
            {
                "gesture": kind,
                "direction": direction,
                "amount": 3,
                "duration_ms": duration_ms,
                "steps": steps,
                "fingers": fingers,
            },
            separators=(",", ":"),
        )
        return guest.ssh(
            "sudo -- /opt/seeddesk/interactive-input gesture "
            + shlex.quote(request),
            check=False,
        )

    # Kill a client inside an active gesture. The service observes the closed
    # socket and releases its kernel contacts before accepting the calls below.
    interrupted_request = json.dumps(
        {
            "gesture": "pinch",
            "direction": "out",
            "amount": 3,
            "duration_ms": 1000,
            "steps": 32,
            "fingers": 2,
        },
        separators=(",", ":"),
    )
    deadline = current_deadline()
    while True:
        deadline.check("starting an interrupted gesture attempt")
        interrupted = guest.ssh("sudo python3 -c " + shlex.quote(INTERRUPT_STARTED_GESTURE)
            + " " + shlex.quote(interrupted_request)
            + " " + shlex.quote(str(deadline.remaining)))
        started = json.loads(interrupted.stdout)
        # The service handles status only after the gesture's finally-release.
        # Query actual kernel slots, never the later Wayland client state.
        status = guest.ssh("sudo /opt/seeddesk/interactive-input status")
        deadline.check("accepting gesture disconnect cleanup")
        if interrupted_gesture_released(json.loads(status.stdout), started['nonce']):
            break
        # Natural completion before disconnect is inconclusive; use another
        # started gesture within the same inherited operation deadline.
    # Three- and four-finger swipes are the desktop's by default
    # (`claimed_swipe_fingers`), so a client is never handed one; the
    # touchpad's own route to clients is its two-finger scroll and pinch.
    for kind, direction, fingers in (
        ("scroll", "down", 2),
        ("pinch", "out", 2),
    ):
        completed = gesture(kind, direction, fingers=fingers)
        require(
            completed.returncode == 0,
            f"the real touchpad refused {kind}: {completed.stdout} {completed.stderr}",
            "emit one complete bounded contact sequence through the uinput touchpad",
            "systemctl status seeddesk-interactive-input.service; journalctl -t seeddesk -o cat",
        )

    expected = {
        "touch_down",
        "touch_motion",
        "touch_up",
        "scroll_axis",
        "pinch_begin",
        "pinch_update",
        "pinch_end",
    }
    report: dict[str, object] = {}
    with bounded_wait(MarginKind.GUEST_FILE,
                      event_seconds(ACTION_OUTCOME_TIMEOUT, "every touch and gesture event")) as wait:
        while not wait.expired:
            read = guest.ssh(f"cat {state}/input-events.json", check=False)
            if read.returncode == 0:
                try:
                    report = json.loads(read.stdout)
                except json.JSONDecodeError:
                    report = {}
            events = report.get("events", [])
            if isinstance(events, list) and expected.issubset(events):
                wait.matched = True
                break
            time.sleep(0.05)
    events = report.get("events", [])

    def ordered(names: tuple[str, ...]) -> bool:
        if not isinstance(events, list):
            return False
        position = 0
        for name in names:
            try:
                position = events.index(name, position) + 1
            except ValueError:
                return False
        return True

    require(
        isinstance(events, list)
        and expected.issubset(events)
        # QEMU's mtt cancel closes the kernel slot, which libinput maps to Wayland touch_up rather
        # than wl_touch.cancel, so require the cancelled sequence to end before the next
        # down/move/up sequence starts.
        and ordered(
            ("touch_down", "touch_up", "touch_down", "touch_motion", "touch_up")
        )
        and ordered(("pinch_begin", "pinch_update", "pinch_end"))
        and report.get("active_touch_contacts") == [],
        f"the Wayland probe observed an incomplete input route or held contact: {report}",
        "route evdev touch and libinput gestures in order and release every contact",
        f"cat {state}/input-events.json; cat {state}/probe.log; journalctl -t seeddesk -o cat",
    )
