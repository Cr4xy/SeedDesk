"""`session-ready` proves the drawn shell bar via `require_a_drawn_shell_bar` before later cases;
`shell-input` uses an owned relative report, consumed frame receipt (ordering consumption before
composition), and arrow pixels (screendumps lack DRM frame identity) alongside QEMU USB/virtio
checks.
"""
from __future__ import annotations

import json
import math

from .causal_wait import await_condition
from .core import require
from .frame_observation import OutputFrameObserver
from .input_receipts import OwnedInputJoin, consumed_device_removal
from .operation import StaleObservation, operation_scope
from .physical_input import PhysicalInputProducer
from .pointer import send_pointer_motion
from .ui_outcomes import Observation
from .visual import bar_clock_is_drawn, cursor_tip, ppm_color_count, ppm_image, settle_frame
from .visual_constants import ACTION_OUTCOME_TIMEOUT, CURSOR_TOP_ROW, MENU_BAR_COLOR
from .vm_config import POINTER_DEVICE_DISPLAY


# The provisioned graphics guest binds display0 to this DRM connector (also
# used by its touchscreen rule). This smoke starts before any layout changes.
OUTPUT = "card0-Virtual-1"


def _scanout_output(desktop, dimensions):
    outputs = desktop.get("outputs")
    if type(outputs) is not list or not 0 < len(outputs) <= 64:
        raise ValueError("shell input needs a complete bounded output set")
    matching = [output for output in outputs
                if type(output) is dict and output.get("name") == OUTPUT]
    if len(matching) != 1:
        raise StaleObservation("shell input lost its exact display0 output")
    output = matching[0]
    geometry = output.get("geometry")
    if (type(output.get("index")) is not int or output["index"] != 0
            or type(output.get("scale_percent")) is not int or output["scale_percent"] != 100
            or output.get("primary") is not True or type(geometry) is not dict
            or set(geometry) != {"x", "y", "width", "height"}
            or any(type(value) is not int for value in geometry.values())
            or (geometry["x"], geometry["y"]) != (0, 0)
            or (geometry["width"], geometry["height"]) != dimensions):
        raise ValueError("shell input needs its unchanged unscaled primary scanout")
    return output


def pointer_target(completed, previous, movement, dimensions):
    """Compute pixel target only after both pointer consumers agree and match; input deltas are not
    pixel distances (libinput owns mapping), though nonzero displacement is required on both axes.
    """
    if (completed.generation_motion_pending
            or completed.pointer != completed.dispatched_pointer):
        raise RuntimeError("the consumed shell motion has not reached both pointer consumers")
    # Match OutputGrid's scene-unit rounding and scene_device_pixel at 100 %.
    # Coordinates on this primary output are nonnegative.
    target = tuple((math.floor(value * 1024 + .5) + 512) // 1024
                   for value in completed.pointer)
    if (any((new - old) * delta <= 0 for new, old, delta in zip(target, previous, movement))
            or not (1 <= target[0] < dimensions[0] - 13
                    and 0 <= target[1] < dimensions[1] - 12)):
        raise RuntimeError("the consumed relative report did not move the arrow within its output")
    return target


def arrow_at(frame, target, dimensions):
    width, height, _pixels = ppm_image(frame)
    if width <= 0 or height <= 0 or len(_pixels) != width * height * 3:
        raise RuntimeError("shell pointer observation needs a complete PPM frame")
    if (width, height) != dimensions:
        raise StaleObservation("shell pointer pixels changed output dimensions")
    x, y = target
    # cursor_tip's search area names the first widening row, not the hotspot.
    return cursor_tip(frame, (x, y + CURSOR_TOP_ROW, x, y + CURSOR_TOP_ROW)) == target


def require_a_drawn_shell_bar(guest, name, *, deadline):
    with operation_scope(deadline, guest=guest) as bound:
        frame = settle_frame(
            guest,
            name,
            bar_clock_is_drawn,
            interval=0.25,
            deadline_seconds=min(ACTION_OUTCOME_TIMEOUT, bound.remaining),
        )
        require(
            bar_clock_is_drawn(frame)
            and ppm_color_count(frame, MENU_BAR_COLOR, tolerance=2) > 5_000,
            "the focused desktop layer drew no usable shell bar",
            "inspect generation scene composition and scanout",
            f"open {frame}",
        )
        return frame


def verify_qemu_pointer_motion(guest, before, *, deadline):
    """Verify QEMU pointer displacement independently without input replay; unlike the uinput path,
    QEMU pointer motion has no owned-source ACK.
    """
    with operation_scope(deadline, guest=guest):
        width, height, data = ppm_image(before)
        if width <= 0 or height <= 0 or len(data) != width * height * 3:
            raise RuntimeError("QEMU pointer baseline needs a complete PPM frame")
        area = (0, 0, width - 1, height - 1)
        previous = cursor_tip(before, area)
        if previous is None:
            raise RuntimeError("the shell baseline contains no readable arrow")

        def moved(frame):
            tip = cursor_tip(frame, area)
            return (tip is not None and tip[0] > previous[0] and tip[1] > previous[1]
                    and arrow_at(frame, tip, (width, height)))

        send_pointer_motion(guest, 80, 50)
        return settle_frame(guest, "desktop-focused-pointer", moved,
                            deadline_seconds=deadline.remaining, device=POINTER_DEVICE_DISPLAY)


def verify_owned_pointer_motion(guest, owners, before, *, deadline):
    """Submit once; retain owner custody for independent fixture cleanup."""
    token = guest.observation_authority.capture()

    def observe():
        token.check()
        return Observation(token, desktop=guest.observe_desktop())

    def await_value(reader, boundary):
        return await_condition(reader, lambda value: value is not None,
                               boundary=boundary, seconds=deadline.remaining)

    with operation_scope(deadline, guest=guest):
        width, height, _pixels = ppm_image(before)
        if width <= 0 or height <= 0 or len(_pixels) != width * height * 3:
            raise RuntimeError("owned pointer baseline needs a complete PPM frame")
        dimensions = width, height
        previous = cursor_tip(before, (0, 0, width - 1, height - 1))
        if previous is None:
            raise RuntimeError("the QEMU pointer witness contains no readable shell arrow")
        initial = observe().desktop
        output = _scanout_output(initial, dimensions)
        producer = PhysicalInputProducer(guest, kind="relative")
        owners.append(producer)  # custody precedes start, including a lost ready reply
        ready = producer.start(deadline=deadline)
        join = await_value(lambda: OwnedInputJoin.observe(ready, observe()),
                           "the shell's owned relative device arrival")
        producer.bind(join, deadline=deadline)
        binding = join.binding
        observer = OutputFrameObserver(guest, output["name"])
        baseline = observer.baseline(deadline)
        if baseline.session != initial["session_id"]:
            raise StaleObservation("shell input was armed across a broker restart")
        # Keep the old arrow visible before the sole report. Clock/scene changes
        # may continue: only the original frame baseline and input prefix order it.
        settle_frame(guest, "desktop-owned-pointer-before",
                     lambda frame: arrow_at(frame, previous, dimensions),
                     deadline_seconds=deadline.remaining, device=POINTER_DEVICE_DISPLAY)
        movement = tuple(delta if old < extent / 2 else -delta
                         for old, extent, delta in zip(previous, dimensions, (16, 11)))
        producer.emit(1, [[2, 0, movement[0]], [2, 1, movement[1]]], deadline=deadline)
        receipt = await_value(lambda: producer.consumed(observe()),
                              "the exact shell motion's broker and generation consumption")
        producer.acknowledge(receipt, deadline=deadline)
        completed = observer.await_consumed_input(baseline, receipt, deadline=deadline)
        target = pointer_target(completed, previous, movement, dimensions)
        moved = settle_frame(guest, "desktop-owned-pointer-after",
                             lambda frame: arrow_at(frame, target, dimensions),
                             deadline_seconds=deadline.remaining, device=POINTER_DEVICE_DISPLAY)
        after = observer.await_consumed_input(baseline, receipt, deadline=deadline)
        if (after.pointer != completed.pointer
                or pointer_target(after, previous, movement, dimensions) != target):
            raise StaleObservation("the shell pointer moved during its pixel observation")
        _scanout_output(observe().desktop, dimensions)
        producer.retire(deadline=deadline)
        removal = await_value(lambda: consumed_device_removal(observe(), receipt.device),
                              "the shell's exact owned relative device removal")
        # Successful guest work directories are temporary. Keep this bounded,
        # content-free summary in the normal retained job log as well.
        evidence = {"schema": 1, "stage": "pixels_and_removal", **binding,
                    "output": output["name"], "output_incarnation": baseline.incarnation,
                    "baseline_submission": baseline.submission,
                    "consumed_serial": receipt.serial, "device_serial": receipt.device_serial,
                    "submission": completed.submission, "presentation_sequence": completed.sequence,
                    "sampled_prefix": completed.consumed_input.serial,
                    "pointer_pixel": target, "removed_serial": removal.serial,
                    "removed_device_serial": removal.device_serial}
    print("shell_input_witness " + json.dumps(evidence, sort_keys=True), flush=True)
    return moved
