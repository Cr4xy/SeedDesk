from __future__ import annotations

from pathlib import Path
import json
import shlex
import time
from typing import TYPE_CHECKING

from host_pressure import dilated

from .margins import MarginKind, bounded_wait
from .configuration import Clock, SYSTEM_CLOCK
from .core import require
from .causal_wait import ConditionExpired, await_condition
from .light_observer import guest_control_span
from .operation import (Deadline, bounded_seconds, cleanup_on_failure, current_deadline,
                        operation_scope, operation_step, own_resource, release_resource)
from .observation_epoch import EvidenceSlot
from .scenario_transport import check_transport

if TYPE_CHECKING:
    from .guest import Guest
from .journal import journal_record, journal_snapshot
from .visual import (
    cursor_tip,
    frames_differ_beyond_the_caret_and_clock,
    full_vm_pointer_region,
    ppm_image,
    resize_arrow_tip,
    settle_frame,
    window_menu_panel,
)
from .visual_constants import (
    ACTION_OUTCOME_TIMEOUT,
    GUEST_BUTTON_PROBE,
    POINTER_STALL_QUIET,
    POINTER_STALLED_STEPS,
    POINTER_STALL_MINIMUM_STEP,
    POINTER_STEERING_STEPS,
)
from .vm_config import (
    POINTER_DEVICE_DISPLAY,
    POINTER_DEVICE_HEAD,
)


class _PointerDiagnostics:
    """Bounded navigation diagnostics that must not become helper spans."""

    @staticmethod
    def add(guest: Guest, name: str, value: int = 1) -> None:
        metrics = getattr(guest, "transport_metrics", None)
        current = getattr(metrics, name, None)
        if isinstance(current, int) and not isinstance(current, bool):
            setattr(metrics, name, current + value)

    @staticmethod
    def span(guest: Guest, purpose: str):
        args = getattr(guest, "args", None)
        return guest_control_span(
            getattr(args, "mode", "full"),
            "state_observation_wait",
            purpose=purpose,
        )

    @staticmethod
    def record(guest: Guest, phase: str, **fields: object) -> None:
        if not callable(getattr(type(guest), "observe_desktop", None)):
            return
        print("Mutator navigation: " + json.dumps({
            "phase": phase, "monotonic": time.monotonic(), **fields,
        }, sort_keys=True), flush=True)


def move_pointer_and_wait_for_frame(
    guest: Guest, name: str, baseline: Path, delta_x: int, delta_y: int,
) -> Path:
    send_pointer_motion(guest, delta_x, delta_y)
    return settle_frame(
        guest, name,
        lambda frame: frames_differ_beyond_the_caret_and_clock(baseline, frame),
    )


def settle_full_vm_pointer_after_resume(
    guest: Guest,
    name: str,
    baseline: Path,
    targets: tuple[tuple[int, int], ...],
    pointer_bounds: tuple[int, int, int, int],
) -> Path:
    """Draw an addressed pointer position after VT resume using two distinct targets: Linux input
    core drops an absolute coordinate equal to the device's last report even if the relative mouse
    moved the desktop pointer.
    """
    if not targets:
        raise ValueError("a resumed pointer probe needs an addressed position")
    # A position the device already holds is a no-op report that can never
    # change the frame, and a loaded host pays this probe's whole budget for
    # each attempt: address every other position first, and that one last.
    held = getattr(guest, "absolute_pointer_target", None)
    ordered = tuple(target for target in targets if target != held) + tuple(
        target for target in targets if target == held)
    baseline_region = full_vm_pointer_region(baseline)
    deadline = 10.0
    for attempt, target in enumerate(ordered):
        place_pointer_absolutely(guest, target, pointer_bounds)
        try:
            return settle_frame(
                guest,
                f"{name}-{attempt}",
                lambda frame: full_vm_pointer_region(frame) != baseline_region,
                deadline_seconds=deadline,
            )
        except ConditionExpired:
            # An unchanged absolute report can be a device no-op. Only this
            # bounded alternate-position probe may recover from that deadline;
            # a transport failure or an unchanged final frame remains fatal.
            if attempt + 1 == len(ordered):
                raise

def move_mouse_relative(
    guest: Guest,
    delta_x: int,
    delta_y: int,
    *,
    maximum_step: int | None = None,
    packet_gap: float = 0.005,
    settle: float = 0.2,
    clock: Clock = SYSTEM_CLOCK,
) -> None:
    """Move the virtio relative mouse via QMP and wait for evdev to count the exact raw delta (one
    signed 32-bit packet unless maximum_step is set); unaddressed QMP buttons share this stream and
    stay ordered after motion. Kernel delivery proves neither client consumption nor scanout, so use
    settle=0 only when observing the next ordered event/frame.
    """
    if delta_x == 0 and delta_y == 0:
        if settle:
            clock.sleep(settle)
        return
    requested_delta = delta_x, delta_y
    wait_method = getattr(type(guest), "wait_for_relative_pointer_delivery", None)
    steps: list[tuple[int, int]] = []
    if maximum_step is None:
        steps.append((delta_x, delta_y))
    else:
        while delta_x != 0 or delta_y != 0:
            step_x = max(-maximum_step, min(maximum_step, delta_x))
            step_y = max(-maximum_step, min(maximum_step, delta_y))
            steps.append((step_x, step_y))
            delta_x -= step_x
            delta_y -= step_y
    if len(steps) == 1:
        send_pointer_motion(guest, steps[0][0], steps[0][1])
    else:
        qmp_many = getattr(type(guest), "qmp_many", None)
        if callable(qmp_many):
            commands = [
                ("input-send-event", _relative_motion_packet(step_x, step_y))
                for step_x, step_y in steps
            ]
            responses = guest.qmp_many(commands, _packet_gap=packet_gap)
            require(
                all("error" not in response for response in responses),
                f"QEMU refused a batched relative pointer movement: {responses}",
                "keep every virtio relative pointer packet accepted",
                "inspect the retained QEMU serial log",
            )
        else:
            for step_x, step_y in steps:
                send_pointer_motion(guest, step_x, step_y)
                if packet_gap:
                    clock.sleep(packet_gap)
    if callable(wait_method):
        budget = dilated(RELATIVE_DELIVERY_SECONDS)
        available, reached = guest.wait_for_relative_pointer_delivery(budget)
        require(
            available and reached,
            "the guest kernel did not acknowledge the complete relative-mouse "
            f"movement {requested_delta} within {budget:g} seconds",
            "keep the harness's QMP motion and buttons on one observable virtio "
            "relative device and wait for every raw delta before acting",
            "inspect input-state-stream.log and the retained QEMU serial log",
        )
    if settle:
        clock.sleep(settle)


RELATIVE_MOUSE_HANDLER = "QEMU Virtio Mouse"

#: How long one relative walk may take to be counted by the guest kernel,
#: before host-pressure dilation; only a device that stopped delivering
#: trips it.
RELATIVE_DELIVERY_SECONDS = 10.0

#: How far the corner clamp moves on each axis to clamp the pointer into the
#: primary display's top-left corner from anywhere on the desktop, both
#: displays included.
CORNER_CLAMP_DISTANCE = 2800


def clamp_pointer_into_the_primary_corner(
    guest: Guest,
    step_out: tuple[int, int] | None = (80, 50),
    *,
    settle: float = 0.5,
    clock: Clock = SYSTEM_CLOCK,
) -> None:
    """Clamp the pointer into the primary display's top-left corner via move_mouse_relative, then
    step out by step_out (or stay in the corner if None). Sending step_out as one packet mimics a
    flick so the full cursor arrow renders clear of both edges.
    """
    move_mouse_relative(
        guest,
        -CORNER_CLAMP_DISTANCE,
        -CORNER_CLAMP_DISTANCE,
        settle=0 if step_out is not None else settle,
        clock=clock,
    )
    if step_out is not None:
        move_mouse_relative(
            guest,
            *step_out,
            settle=settle,
            clock=clock,
        )


def bind_monitor_buttons_to_relative_mouse(guest: Guest) -> None:
    """Select QEMU's virtio relative mouse when another pointer handler leads QEMU's handler list so
    unaddressed motion and buttons stay on one ordered stream. Leaves an already-current mouse alone
    and ignores unqueryable monitors (press failures log the active handlers).
    """
    qmp = getattr(guest, "qmp", None)
    hmp = getattr(guest, "hmp", None)
    if not callable(qmp) or not callable(hmp):
        return
    try:
        mice = qmp("query-mice").get("return", [])
    except Exception:  # routing stays as it was; the press's evidence names it
        return
    relative = [mouse for mouse in mice
                if isinstance(mouse, dict) and mouse.get("name") == RELATIVE_MOUSE_HANDLER
                and not mouse.get("absolute")]
    if len(relative) != 1 or relative[0].get("current") or "index" not in relative[0]:
        return
    hmp(f"mouse_set {relative[0]['index']}")


def click_left(guest: Guest, *, clock: Clock = SYSTEM_CLOCK) -> None:
    resource = (id(guest), "pointer_buttons")

    def release():
        set_pointer_button(guest, 1, False)
        release_resource(resource)

    own_resource(resource, release)
    with cleanup_on_failure(release):
        bind_monitor_buttons_to_relative_mouse(guest)
        set_pointer_button(guest, 1, True)
        clock.sleep(bounded_seconds(0.08, "pointer press"))
        set_pointer_button(guest, 1, False)
        release_resource(resource)


def qemu_mouse_handlers(guest: Guest) -> str:
    """List QEMU's mouse handlers with the current one marked to distinguish a dropped
    emulated-device report from QEMU routing an unaddressed press to an unwatched handler.
    """
    qmp = getattr(guest, "qmp", None)
    if not callable(qmp):
        return "unavailable"
    try:
        mice = qmp("query-mice").get("return", [])
    except Exception as error:  # the failure being reported matters more
        return f"unavailable ({error})"
    return ", ".join(
        f"{mouse.get('name')}"
        + (" (current)" if mouse.get("current") else "")
        + (" [absolute]" if mouse.get("absolute") else "")
        for mouse in mice
    ) or "none"


# Undilated 10.0s default budget for a guest kernel button report; must be dilated via
# button_acknowledgement_budget() so it stays longer than the dilated recovery interval before
# resetting the mouse (otherwise an expired literal 10s fails before the reset runs).
BUTTON_ACKNOWLEDGEMENT_SECONDS = 10.0


def button_acknowledgement_budget(deadline_seconds: float | None) -> float:
    if deadline_seconds is None:
        return dilated(BUTTON_ACKNOWLEDGEMENT_SECONDS)
    return deadline_seconds


def wait_for_guest_pointer_button_state(
    guest: Guest,
    evdev_code: int,
    evdev_name: str,
    held: bool,
    *,
    deadline_seconds: float | None = None,
) -> None:
    deadline_seconds = button_acknowledgement_budget(deadline_seconds)
    expected = "held" if held else "released"

    def handlers_when(reached: bool) -> str:
        return "" if reached or not held else f"; QEMU's mouse handlers then: {qemu_mouse_handlers(guest)}"

    event_wait = getattr(guest, "wait_for_input_state", None)
    if callable(event_wait) and getattr(guest, "input_state_follower", None) is not None:
        available, reached = event_wait(evdev_code, held, deadline_seconds)
        require(
            available,
            f"the guest exposes no input device advertising {evdev_name}",
            "restore the QEMU virtio mouse and the guest's Linux input devices",
            "grep -A8 -B2 -F 'Handlers=' /proc/bus/input/devices",
        )
        require(
            reached,
            f"the guest kernel never reported {evdev_name} {expected} within "
            f"{deadline_seconds:g} seconds{handlers_when(reached)}",
            "inspect the guest's virtio button delivery and the host load the run "
            "held its acceptance slot under; SeedDesk has not received this click"
            if held
            else "inspect the guest's virtio button delivery and the host load the run "
            "held its acceptance slot under; another click cannot begin until this release arrives",
            "inspect the retained QEMU serial log and /proc/bus/input/devices",
        )
        return
    button = guest.ssh(
        "sudo python3 -c "
        f"{shlex.quote(GUEST_BUTTON_PROBE)} {deadline_seconds!r} {evdev_code} {expected}",
        check=False,
    )
    require(
        button.returncode in (0, 1, 2),
        f"the guest input-state probe failed with exit status {button.returncode}",
        "restore SSH access and the guest's Python input-state probe",
        "inspect the retained QEMU serial log and test sudo python3 in the guest",
    )
    require(
        button.returncode != 2,
        f"the guest exposes no input device advertising {evdev_name}",
        "restore the QEMU virtio mouse and the guest's Linux input devices",
        "grep -A8 -B2 -F 'Handlers=' /proc/bus/input/devices",
    )
    require(
        button.returncode == 0,
        f"the guest kernel never reported {evdev_name} {expected} within "
        f"{deadline_seconds:g} seconds{handlers_when(button.returncode == 0)}",
        "inspect the guest's virtio button delivery and the host load the run "
        "held its acceptance slot under; SeedDesk has not received this click"
        if held
        else "inspect the guest's virtio button delivery and the host load the run "
        "held its acceptance slot under; another click cannot begin until this release arrives",
        "inspect the retained QEMU serial log and /proc/bus/input/devices",
    )


def release_pointer_button_after_guest_acknowledges(
    guest: Guest,
    evdev_code: int,
    evdev_name: str,
    *,
    deadline_seconds: float | None = None,
) -> None:
    deadline_seconds = button_acknowledgement_budget(deadline_seconds)
    with cleanup_on_failure(lambda: _release_pointer_buttons(guest, evdev_code)):
        bind_monitor_buttons_to_relative_mouse(guest)
        _release_pointer_buttons(guest, evdev_code)
        wait_for_guest_pointer_button_state(
            guest,
            evdev_code,
            evdev_name,
            False,
            deadline_seconds=deadline_seconds,
        )
        release_resource((id(guest), "pointer_buttons"))


#: The side button mask, kept distinct from the primary button bits (1, 2, 4).
SIDE_BUTTON_MASK = 0x100


def set_pointer_button(guest: Guest, qemu_mask: int, down: bool) -> None:
    response = guest.qmp(
        "input-send-event",
        {
            "events": [
                {
                    "type": "btn",
                    "data": {
                        "down": down,
                        "button": POINTER_BUTTON_EVENT_NAMES[qemu_mask],
                    },
                }
            ]
        },
    )
    if isinstance(response, dict):
        require(
            "error" not in response,
            f"QEMU refused a pointer button event: {response}",
            "keep the virtio relative mouse this guest declares",
            "inspect the retained QEMU serial log",
        )


def _release_pointer_buttons(guest: Guest, evdev_code: int) -> None:
    buttons = ["left", "right", "middle"]
    qemu_mask = qemu_mask_for(evdev_code)
    extra = POINTER_BUTTON_EVENT_NAMES.get(qemu_mask)
    if extra is not None and extra not in buttons:
        buttons.append(extra)
    response = guest.qmp(
        "input-send-event",
        {
            "events": [
                {"type": "btn", "data": {"down": False, "button": button}}
                for button in buttons
            ]
        },
    )
    if isinstance(response, dict):
        require(
            "error" not in response,
            f"QEMU refused releasing pointer buttons: {response}",
            "keep the virtio relative mouse this guest declares",
            "inspect the retained QEMU serial log",
        )


POINTER_BUTTON_EVENT_NAMES = {1: "left", 2: "right", 4: "middle", SIDE_BUTTON_MASK: "side"}
POINTER_BUTTON_EVDEV_CODES = {1: 0x110, 2: 0x111, 4: 0x112, SIDE_BUTTON_MASK: 0x113}
POINTER_PRESS_EARLY_RETRY_SECONDS = 0.2
#: Minimum 50 ms gap (2x libinput's 25 ms DEBOUNCE_TIMEOUT_BOUNCE in evdev-debounce.c) between
#: release and re-press so libinput does not drop both as switch bounce while the kernel still
#: reports the press; undilated because it enforces a guest-kernel floor.
BUTTON_REPRESS_SECONDS = 0.05


def qemu_mask_for(evdev_code: int) -> int | None:
    return next((mask for mask, code in POINTER_BUTTON_EVDEV_CODES.items() if code == evdev_code), None)


def resubmit_pointer_button(guest: Guest, qemu_mask: int, down: bool) -> None:
    set_pointer_button(guest, qemu_mask, down)


def resubmit_pointer_press(guest: Guest, qemu_mask: int) -> None:
    resubmit_pointer_button(guest, qemu_mask, True)


def _await_button_or_recover(
    guest: Guest,
    qemu_mask: int | None,
    evdev_code: int,
    held: bool,
    deadline_seconds: float,
    *,
    stages: tuple[float, ...],
) -> tuple[bool, float]:
    event_wait = getattr(guest, "wait_for_input_state", None)
    if (not callable(event_wait) or getattr(guest, "input_state_follower", None) is None
            or qemu_mask not in POINTER_BUTTON_EVENT_NAMES):
        return False, deadline_seconds
    for window in stages:
        wait = min(deadline_seconds, window)
        available, reached = event_wait(evdev_code, held, wait)
        if not available or reached:
            return available and reached, deadline_seconds
        deadline_seconds -= wait
        if deadline_seconds <= 0:
            return False, 0.0
        _PointerDiagnostics.add(guest, "pointer_press_resubmitted")
        resubmit_pointer_button(guest, qemu_mask, held)
    return False, deadline_seconds


def outlast_button_bounce(guest: Guest, evdev_code: int) -> None:
    """Wait out BUTTON_REPRESS_SECONDS from when the follower received the last release (after the
    guest kernel stamped it) to guarantee that much guest time before pressing; no-op without a
    follower.
    """
    follower = getattr(guest, "input_state_follower", None)
    received = getattr(follower, "release_received_at", None)
    released = received(evdev_code) if callable(received) else None
    if not isinstance(released, float):
        return
    remaining = released + BUTTON_REPRESS_SECONDS - time.monotonic()
    if remaining > 0:
        _PointerDiagnostics.add(guest, "pointer_press_bounce_waits")
        time.sleep(remaining)


def hold_pointer_button_after_guest_acknowledges(
    guest: Guest,
    qemu_mask: int,
    evdev_code: int,
    evdev_name: str,
    *,
    deadline_seconds: float | None = None,
) -> None:
    deadline_seconds = button_acknowledgement_budget(deadline_seconds)
    # Recover a prior short pulse whose release the guest has not sampled yet,
    # and establish the only state from which a new press can be distinct.
    release_is_acknowledged = getattr(
        guest, "pointer_button_release_is_acknowledged", None
    )
    if callable(release_is_acknowledged) and release_is_acknowledged(evdev_code):
        _PointerDiagnostics.add(guest, "pointer_redundant_releases_skipped")
    else:
        release_pointer_button_after_guest_acknowledges(
            guest,
            evdev_code,
            evdev_name,
            deadline_seconds=deadline_seconds,
        )
    # Once sent, the press may have taken effect even if its monitor reply is
    # lost. Arm cleanup before dispatch, and give release its own bounded scope.
    def cleanup() -> None:
        release_pointer_button_after_guest_acknowledges(guest, evdev_code, evdev_name)

    own_resource((id(guest), "pointer_buttons"), cleanup)
    with cleanup_on_failure(cleanup):
        bind_monitor_buttons_to_relative_mouse(guest)
        outlast_button_bounce(guest, evdev_code)
        set_pointer_button(guest, qemu_mask, True)
        acknowledged, deadline_seconds = _await_button_or_recover(
            guest, qemu_mask, evdev_code, True, deadline_seconds,
            stages=(POINTER_PRESS_EARLY_RETRY_SECONDS,))
        if not acknowledged:
            wait_for_guest_pointer_button_state(
                guest,
                evdev_code,
                evdev_name,
                True,
                deadline_seconds=deadline_seconds,
            )


def click_pointer_button_after_guest_acknowledges(
    guest: Guest,
    qemu_mask: int,
    evdev_code: int,
    evdev_name: str,
    *,
    deadline_seconds: float | None = None,
) -> None:
    hold_pointer_button_after_guest_acknowledges(
        guest,
        qemu_mask,
        evdev_code,
        evdev_name,
        deadline_seconds=deadline_seconds,
    )
    release_pointer_button_after_guest_acknowledges(
        guest,
        evdev_code,
        evdev_name,
        deadline_seconds=deadline_seconds,
    )


def hold_left_after_guest_acknowledges(
    guest: Guest, *, deadline_seconds: float | None = None
) -> None:
    hold_pointer_button_after_guest_acknowledges(
        guest,
        1,
        0x110,
        "BTN_LEFT",
        deadline_seconds=deadline_seconds,
    )


def release_left_after_guest_acknowledges(
    guest: Guest, *, deadline_seconds: float | None = None
) -> None:
    release_pointer_button_after_guest_acknowledges(
        guest,
        0x110,
        "BTN_LEFT",
        deadline_seconds=deadline_seconds,
    )


def click_left_after_guest_acknowledges(
    guest: Guest, *, deadline_seconds: float | None = None
) -> None:
    hold_left_after_guest_acknowledges(guest, deadline_seconds=deadline_seconds)
    release_left_after_guest_acknowledges(guest, deadline_seconds=deadline_seconds)


def click_left_until_window_menu_closes(
    guest: Guest,
    panel: tuple[int, int, int, int],
    name: str,
    *,
    deadline_seconds: float = 10.0,
) -> Path:
    """Hold a window-menu press until acknowledged in the guest evdev queue, then release; the menu
    closing proves the release-activated click arrived without repeating its action.
    """
    click_left_after_guest_acknowledges(guest, deadline_seconds=deadline_seconds)

    sample = 0
    last_frame = guest.work / f"{name}-released-0.ppm"
    with bounded_wait(MarginKind.FRAME_UPDATE, deadline_seconds) as wait:
        while True:
            last_frame = guest.work / f"{name}-released-{sample}.ppm"
            guest.hmp(f"screendump {last_frame}")
            observed = window_menu_panel(last_frame)
            if observed is None:
                wait.matched = True
                return last_frame
            require(
                observed == panel,
                f"the window menu moved from {panel} to {observed} after its row was released",
                "keep one window menu in place until its row click either closes it or does nothing",
                f"open {last_frame}",
            )
            if wait.expired:
                break
            sample += 1
            time.sleep(0.1)
    require(
        False,
        f"the window menu stayed open through {sample + 1} scanned frames after "
        "the guest kernel acknowledged the press and QEMU released BTN_LEFT",
        "inspect the generation's window-menu release handling",
        f"open {last_frame}",
    )
    return last_frame


def double_click_left(guest: Guest) -> float:
    """Submit a double-click via the persistent uinput mouse (ordinary kernel/libinput/broker path,
    not QEMU transport) and validate its receipt; does not certify app readiness, and a missing
    response is unknown delivery (never retried).
    """
    from closed_gesture import validate_receipt
    from uuid import uuid4
    from .operation import check_operation
    from .scenario_transport import check_business_input
    from .scheduling import jitter_pause

    check_business_input(guest)
    check_operation("submitting a mouse gesture")
    jitter_pause()
    nonce = uuid4().hex
    response = guest.ssh("sudo -- /opt/seeddesk/interactive-input double-click " + nonce)
    check_operation("observing the mouse gesture result")
    if response.returncode != 0 or len(response.stdout.encode()) > 2048:
        raise RuntimeError("the guest did not return a bounded mouse gesture receipt")
    answer = json.loads(response.stdout)
    if not isinstance(answer, dict) or set(answer) != {"ok", "sequence"} or answer["ok"] is not True:
        raise RuntimeError("the guest refused the mouse gesture")
    interval = validate_receipt(answer["sequence"], nonce)
    print("mouse_gesture_produced " + json.dumps(answer["sequence"], separators=(",", ":")), flush=True)
    return interval


def click_right(guest: Guest) -> None:
    # QEMU's button mask names the right button 2; the desktop's own drag,
    # resize, and shell actions all sit on the left one.
    click_pointer_button_after_guest_acknowledges(
        guest,
        2,
        0x111,
        "BTN_RIGHT",
    )


OutputSpaces = dict[int, dict[str, tuple[int, int, int, int]]]
PointerSpace = tuple[OutputSpaces, tuple[int, int, int, int]]


def guest_pointer_space(guest: Guest, journal: str | None = None) -> PointerSpace:
    """Read each output's pixel grid, logical rectangle, and union from desktop geometry (emulator
    display order cannot be assumed, and absolute devices address a fraction of the combined
    desktop). A synchronized journal's layout-event count acts as a cache key so routine clicks skip
    SSH queries until layout changes.
    """
    layout_generation = (
        (guest.observations.history_generation(journal),
         journal.count('"event":"wayland_socket_exposed"'),
         journal.count('"event":"output_layout_changed"'))
        if journal is not None
        else None
    )
    cached = (guest.observations.lookup(EvidenceSlot.OUTPUT_SPACE, layout_generation)
              if layout_generation is not None else None)
    if cached is not None:
        _PointerDiagnostics.add(guest, "mutator_pointer_geometry_cache_hits")
        return cached
    if layout_generation is not None and guest.observations.contains(EvidenceSlot.OUTPUT_SPACE):
        _PointerDiagnostics.add(guest, "mutator_pointer_geometry_invalidations")
    _PointerDiagnostics.add(guest, "mutator_pointer_geometry_queries")
    # The geometry itself is asked for fresh below; only the socket to ask it
    # on comes from the journal, and every session names the same one
    # (`latest_wayland_socket`), so no barrier is crossed to find it.
    socket_path = latest_wayland_socket(guest, journal, synchronized=False)
    answer = guest.ssh(
        f"XDG_RUNTIME_DIR={shlex.quote(str(socket_path.parent))} "
        f"WAYLAND_DISPLAY={shlex.quote(socket_path.name)} "
        "/opt/seeddesk/seeddesk-wayland-probe --output-layout"
    )
    try:
        report = json.loads(answer.stdout)
        described = report["outputs"]
    except (json.JSONDecodeError, KeyError, TypeError) as error:
        require(
            False,
            f"the public output probe returned no usable geometry: {error}: {answer.stdout!r}",
            "report every visible output's current pixel grid and logical rectangle",
            "/opt/seeddesk/seeddesk-wayland-probe --output-layout",
        )
        raise AssertionError("require did not raise")
    outputs: OutputSpaces = {}
    for output in described:
        card, _, _ = str(output["name"]).removeprefix("card").partition("-")
        rectangle = output["guest_rectangle"]
        snapshot = output["snapshot"]
        outputs[int(card)] = {
            "guest_rectangle": (
                rectangle["x"],
                rectangle["y"],
                rectangle["width"],
                rectangle["height"],
            ),
            "snapshot": (0, 0, snapshot["width"], snapshot["height"]),
        }
    require(
        bool(outputs),
        "the desktop published no output rectangle to place a pointer against",
        "report the visible outputs' public logical rectangles",
        "/opt/seeddesk/seeddesk-wayland-probe --output-layout",
    )
    left = min(space["guest_rectangle"][0] for space in outputs.values())
    top = min(space["guest_rectangle"][1] for space in outputs.values())
    right = max(
        space["guest_rectangle"][0] + space["guest_rectangle"][2]
        for space in outputs.values()
    )
    bottom = max(
        space["guest_rectangle"][1] + space["guest_rectangle"][3]
        for space in outputs.values()
    )
    result = outputs, (left, top, right - left, bottom - top)
    if layout_generation is not None:
        guest.observations.remember(EvidenceSlot.OUTPUT_SPACE, layout_generation, result)
    return result


def desktop_point(
    outputs: OutputSpaces, output: int, point: tuple[int, int]
) -> tuple[int, int]:
    space = outputs[output]
    x, y, width, height = space["guest_rectangle"]
    _, _, grid_width, grid_height = space["snapshot"]
    return (
        x + point[0] * width // max(grid_width, 1),
        y + point[1] * height // max(grid_height, 1),
    )


def place_pointer_absolutely(
    guest: Guest,
    point: tuple[int, int],
    bounds: tuple[int, int, int, int],
    *,
    settle: float = 0.2,
    clock: Clock = SYSTEM_CLOCK,
) -> None:
    """Move the pointer to an exact desktop pixel via the absolute device, addressed by its bound
    display so unaddressed QMP motion and buttons continue reaching the relative mouse.
    """
    left, top, width, height = bounds
    response = guest.qmp(
        "input-send-event",
        {
            "device": POINTER_DEVICE_DISPLAY,
            "head": POINTER_DEVICE_HEAD,
            "events": [
                {
                    "type": "abs",
                    "data": {"axis": "x", "value": absolute_axis(point[0] - left, width)},
                },
                {
                    "type": "abs",
                    "data": {"axis": "y", "value": absolute_axis(point[1] - top, height)},
                },
            ]
        },
    )
    require(
        "error" not in response,
        f"QEMU refused an absolute pointer position: {response}",
        "keep the absolute pointing device this guest declares",
        "inspect the retained QEMU serial log",
    )
    # The device suppresses a report equal to its last one, so the position it
    # now holds is the one a later probe must not lead with.
    guest.absolute_pointer_target = point
    clock.sleep(settle)


ABSOLUTE_POINTER_POSITION = """
import json
from evdev import InputDevice, ecodes, list_devices
positions = []
for path in list_devices():
    device = InputDevice(path)
    try:
        if device.name != 'QEMU Virtio Tablet' or device.info.bustype != ecodes.BUS_VIRTUAL:
            continue
        axes = [device.absinfo(code) for code in (ecodes.ABS_X, ecodes.ABS_Y)]
        if any(axis is None or axis.max <= axis.min for axis in axes):
            raise RuntimeError('the VM tablet has no bounded absolute axes')
        positions.append([round((axis.value - axis.min) * 32767 / (axis.max - axis.min))
                          for axis in axes])
    finally:
        device.close()
print(json.dumps(positions))
"""


def absolute_pointer_position(guest: Guest) -> tuple[int, int]:
    follower = getattr(guest, "input_state_follower", None)
    position = getattr(follower, "absolute_position", lambda: None)()
    if (isinstance(position, tuple) and len(position) == 2
            and all(type(value) is int for value in position)):
        return position
    records = json.loads(guest.ssh("sudo python3 -c " + shlex.quote(ABSOLUTE_POINTER_POSITION)).stdout)
    require(isinstance(records, list) and len(records) == 1
            and isinstance(records[0], list) and len(records[0]) == 2
            and all(type(value) is int and 0 <= value <= 32767 for value in records[0]),
            "the VM has no unique readable absolute tablet position",
            "retain the declared QEMU virtio tablet with both absolute axes",
            "inspect the guest's input devices")
    return tuple(records[0])


def prepare_pointer_at(guest: Guest, point: tuple[int, int],
                       bounds: tuple[int, int, int, int]) -> None:
    """Fence delivery of a distinct corner position before targeting so Linux input core does not
    drop or coalesce an unchanged absolute report after relative motion; kernel axes normalize to
    QEMU's 0..32767 range within +/-1 unit. Proves device delivery only, not compositor or app
    readiness.
    """
    deadline = current_deadline() or Deadline.after(ACTION_OUTCOME_TIMEOUT)
    with operation_scope(deadline, guest=guest) as deadline:
        clock = deadline.clock.monotonic
        started = clock()
        previous = absolute_pointer_position(guest)
        # Double one kernel read's duration as a variance floor so an imminent timeout fails at this
        # boundary with existing evidence instead of as a transport timeout.
        read_floor = 2 * max(0.0, clock() - started)
        left, top, width, height = bounds
        corners = ((left, top), (left + max(0, width - 1), top + max(0, height - 1)))
        alternate = corners[0 if any(value > 1 for value in previous) else 1]
        expected = (absolute_axis(alternate[0] - left, width),
                    absolute_axis(alternate[1] - top, height))
        boundary = "the tablet delivering the distinct preparation position"
        reported = previous

        def delivered(actual: tuple[int, int]) -> bool:
            return all(abs(value - wanted) <= 1
                       for value, wanted in zip(actual, expected))

        def observe() -> tuple[int, int]:
            nonlocal reported
            if deadline.remaining < read_floor:
                raise ConditionExpired(boundary, reported)
            reported = absolute_pointer_position(guest)
            return reported

        place_pointer_absolutely(guest, alternate, bounds, settle=0)
        try:
            if deadline.remaining <= 0:
                raise ConditionExpired(boundary, reported)
            await_condition(observe, delivered, boundary=boundary, seconds=deadline.remaining,
                            clock=clock, sleep=deadline.clock.sleep)
        except ConditionExpired as expired:
            raise ConditionExpired(
                f"{boundary}; expected {expected}, "
                f"the kernel last reported {expired.last}; QEMU's mouse handlers: "
                f"{qemu_mouse_handlers(guest)}",
                expired.last) from expired
        place_pointer_absolutely(guest, point, bounds, settle=0)


def aim_pointer_at(guest: Guest, point: tuple[int, int],
                   bounds: tuple[int, int, int, int]) -> None:
    """Fence a distinct position via prepare_pointer_at, move to target, and wait until the tablet's
    kernel axes report arrival; because buttons use the separate relative mouse, this wait is what
    orders positioning before a button click.
    """
    prepare_pointer_at(guest, point, bounds)
    left, top, width, height = bounds
    expected = (absolute_axis(point[0] - left, width), absolute_axis(point[1] - top, height))
    deadline = current_deadline() or Deadline.after(ACTION_OUTCOME_TIMEOUT)
    with operation_scope(deadline, guest=guest) as deadline:
        await_condition(
            lambda: absolute_pointer_position(guest),
            # Kernel axes normalize to the device's range with at most one
            # unit of rounding, as `prepare_pointer_at` allows as well.
            lambda actual: all(abs(value - wanted) <= 1 for value, wanted in zip(actual, expected)),
            boundary="the tablet delivering the position of the control about to be pressed",
            seconds=deadline.remaining,
            clock=deadline.clock.monotonic,
            sleep=deadline.clock.sleep,
        )


def _relative_motion_packet(delta_x: int, delta_y: int) -> dict[str, object]:
    events = []
    if delta_x:
        events.append({"type": "rel", "data": {"axis": "x", "value": delta_x}})
    if delta_y:
        events.append({"type": "rel", "data": {"axis": "y", "value": delta_y}})
    return {"events": events}


def send_pointer_motion(guest: Guest, delta_x: int, delta_y: int) -> None:
    """Send both axes in one QMP exchange with exact signed values so the guest observes a single
    diagonal relative movement rather than sequential X and Y moves.
    """
    packet = _relative_motion_packet(delta_x, delta_y)
    if not packet["events"]:
        return
    response = guest.qmp("input-send-event", packet)
    if isinstance(response, dict):
        require(
            "error" not in response,
            f"QEMU refused a movement of the relative pointing device: {response}",
            "keep the virtio relative pointing device this guest declares",
            "inspect the retained QEMU serial log",
        )


def place_pointer_with_relative_mouse(
    guest: Guest,
    point: tuple[int, int],
    bounds: tuple[int, int, int, int],
    *,
    settle: float = 0.0,
    packet_gap: float = 0.005,
    clock: Clock = SYSTEM_CLOCK,
) -> None:
    """Clamp the button-carrying relative mouse to the top-left edge and walk it to target so
    subsequent buttons stay ordered on the same input stream (tablet and relative mouse are
    independent). Keep settle=0 for normal navigation unless a single-frame or dwell test needs
    pacing.
    """

    left, top, width, height = bounds
    step = 70
    clamp_packets = max(
        1,
        (max(width, 1) + step - 1) // step + 1,
        (max(height, 1) + step - 1) // step + 1,
    )
    move_mouse_relative(
        guest,
        -step * clamp_packets,
        -step * clamp_packets,
        settle=settle,
        clock=clock,
    )
    move_mouse_relative(
        guest,
        max(0, min(max(width - 1, 0), point[0] - left)),
        max(0, min(max(height - 1, 0), point[1] - top)),
        maximum_step=step,
        packet_gap=packet_gap,
        settle=settle,
        clock=clock,
    )


def steer_pointer(
    guest: Guest,
    name: str,
    area: tuple[int, int, int, int],
    target: tuple[int, int],
    tolerance: int = 24,
    *,
    observed_position: tuple[int, int] | None = None,
) -> tuple[int, int]:
    """Closed-loop relative mouse steering reading back scanned cursor/resize-arrow positions to
    compensate for unknown libinput acceleration/resolution. Steps blind past unreadable cursors
    (edges or app-specific cursors) once positioned, and attributes zero movement after a large step
    to input-device stall (POINTER_STALLED_STEPS) rather than the compositor.
    """
    position = observed_position
    movement = None
    unreadable = 0
    stalled = 0
    # Preserve whether this walk ever saw a commanded movement arrive. That
    # distinguishes a device lost mid-walk from one already gone at the first
    # packet in the retained diagnostic.
    moved = False

    def step(delta: int) -> int:
        # A third of the remaining distance converges through any plausible
        # packet-to-pixel scale without circling the target, and an axis still
        # out of tolerance always moves, so a blind step is never a still one.
        correction = max(-60, min(60, round(delta / 3)))
        if correction == 0 and abs(delta) > tolerance:
            correction = 1 if delta > 0 else -1
        return correction

    for attempt in range(POINTER_STEERING_STEPS):
        frame = guest.work / f"{name}-{attempt}.ppm"
        guest.hmp(f"screendump {frame}")
        found = cursor_tip(frame, area)
        if found is None:
            # On a window border the compositor draws a resize arrow instead of the regular cursor;
            # fall back to resize_arrow_tip so the walk tracks it rather than treating it as lost.
            found = resize_arrow_tip(frame, area)
        if found is None:
            # If neither cursor shape is readable (screen edge, hidden affordance, or custom app
            # cursor), step blind toward target—only after an initial position has already been
            # observed.
            if movement is None and position is not None:
                movement = (step(target[0] - position[0]), step(target[1] - position[1]))
            require(
                movement is not None,
                f"the drawn pointer is nowhere inside {area} on {frame.name}"
                + (
                    f" after {unreadable} steps off a cursor this cannot read"
                    if movement is not None
                    else ""
                ),
                "inspect broker cursor rendering and the mirrored cursor shape; a walk "
                "that begins here must begin where the desktop's own arrow is drawn, "
                "because a program the pointer is already standing on may have named a "
                "cursor of its own or taken it away entirely",
                f"open {frame}",
            )
            unreadable += 1
            move_mouse_relative(guest, *movement)
            continue
        unreadable = 0
        # A step the device took always shows. One it swallowed leaves the
        # pointer exactly where it was, and only a step large enough to show
        # under any packet-to-pixel scale is allowed to say so.
        commanded = 0 if movement is None else max(abs(movement[0]), abs(movement[1]))
        if found == position and commanded >= POINTER_STALL_MINIMUM_STEP:
            stalled += 1
            if stalled > POINTER_STALLED_STEPS:
                require(
                    False,
                    f"the emulated mouse stopped moving the pointer: {stalled} commanded "
                    f"movements in a row left it on {found} while walking to {target}, the "
                    f"last of them {movement} after {POINTER_STALL_QUIET * (stalled - 1):.2f}s "
                    "of quiet, the longest this walk gave it. "
                    + (
                        "The walk had moved it before that, so the device was answering "
                        "packets and stopped"
                        if moved
                        else "The walk never moved it once, so the device was already gone "
                        "when this steering began rather than lost during it"
                    ),
                    "inspect the guest's relative input paths and the host load the run "
                    "held its acceptance slot under; SeedDesk never saw these packets",
                    f"ls {guest.work}/{name}-*.ppm",
                )
        else:
            if position is not None and found != position:
                moved = True
            stalled = 0
        position = found
        delta_x, delta_y = target[0] - position[0], target[1] - position[1]
        if abs(delta_x) <= tolerance and abs(delta_y) <= tolerance:
            return position
        movement = (step(delta_x), step(delta_y))
        if stalled:
            time.sleep(POINTER_STALL_QUIET * stalled)
            move_mouse_relative(guest, *movement, settle=0.3)
        else:
            move_mouse_relative(guest, *movement)
    if unreadable:
        raise RuntimeError(
            f"the drawn pointer never returned inside {area} after {unreadable} "
            f"blind steps from its last readable position {position} while walking "
            f"to {target}. Repair: inspect the client cursor surface along the route "
            "and ensure a readable cursor returns before the target; use absolute "
            "placement when the scenario does not need to exercise relative motion. "
            f"Verify: ls {guest.work}/{name}-*.ppm"
        )
    raise RuntimeError(
        f"the pointer stopped at {position} instead of reaching {target}, while still "
        "answering the packets it was sent. "
        "Repair: inspect the pointer acceleration policy and the VM mouse injection. "
        f"Verify: ls {guest.work}/{name}-*.ppm"
    )


def absolute_axis(coordinate: int, extent: int) -> int:
    """The centre of one pixel on QEMU's absolute input axis."""
    return min(((coordinate * 2 + 1) * 0x7FFF) // (max(extent, 1) * 2), 0x7FFF)


@operation_step
def latest_wayland_socket(guest: Guest, journal: str | None = None, *, synchronized: bool = True) -> Path:
    """Return the latest broker's Wayland socket without caching across operations (callers still
    owe broker-start readiness). With synchronized=False, reads the follower's cached journal
    without a barrier—safe because systemd recreates the unit's runtime directory empty on each
    start, so every session exposes /run/seeddesk/wayland-1.
    """
    if journal is None:
        check_transport(guest)
        journal = journal_snapshot(guest, synchronized=synchronized)
    for line in reversed(journal.splitlines()):
        record = journal_record(line)
        if record is None:
            continue
        fields = record.get("fields")
        if not isinstance(fields, dict):
            continue
        if fields.get("event") == "wayland_socket_exposed":
            path = fields.get("path")
            if isinstance(path, str) and path.startswith("/run/"):
                return Path(path)
    require(
        False,
        "the running broker recorded no exposed Wayland socket",
        "expose the broker-owned socket to the desktop user before accepting clients",
        "journalctl -t seeddesk -o cat | grep wayland_socket_exposed",
    )
    raise AssertionError("require did not raise")
