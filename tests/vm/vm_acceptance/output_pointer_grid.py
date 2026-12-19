"""Each output's snapshot pixel grid bound to the public logical rectangle an
absolute pointer is transformed through.
"""

from __future__ import annotations

import json
import shlex
from typing import TYPE_CHECKING

if TYPE_CHECKING:
    from .guest import Guest

from .core import require
from .pointer import latest_wayland_socket
from .visual import ppm_image


def verify_each_snapshot_grid_has_one_public_pointer_rectangle(guest: Guest) -> None:
    """Verifies in a two-output guest that each `wl_output` mode (QEMU snapshot pixel grid) maps to
    its own logical rectangle (absolute pointer transform), proving the probe does not mismatch
    displays.
    """
    socket_path = latest_wayland_socket(guest)
    answer = guest.ssh(
        f"XDG_RUNTIME_DIR={shlex.quote(str(socket_path.parent))} "
        f"WAYLAND_DISPLAY={shlex.quote(socket_path.name)} "
        "/opt/seeddesk/seeddesk-wayland-probe --output-layout"
    )
    try:
        report = json.loads(answer.stdout)
    except json.JSONDecodeError as error:
        require(
            False,
            f"the public output probe returned no JSON geometry: {error}: {answer.stdout!r}",
            "report every visible output's current pixel grid and logical rectangle",
            "/opt/seeddesk/seeddesk-wayland-probe --output-layout",
        )
        raise AssertionError("require did not raise")
    outputs = report.get("outputs") if isinstance(report, dict) else None
    require(
        isinstance(report, dict)
        and report.get("schema") == 1
        and isinstance(outputs, list)
        and len(outputs) == 2,
        f"the full guest's output mapping is not a two-output schema-1 document: {report!r}",
        "report exactly the supervisor-visible outputs through the public Wayland protocol",
        "/opt/seeddesk/seeddesk-wayland-probe --output-layout",
    )
    assert isinstance(outputs, list)

    rectangles: list[tuple[int, int, int, int]] = []
    for output_index in range(2):
        matching = [
            output
            for output in outputs
            if isinstance(output, dict)
            and isinstance(output.get("name"), str)
            and output["name"].startswith(f"card{output_index}-")
        ]
        frame = guest.work / f"pointer-space-output-{output_index}.ppm"
        guest.hmp(f"screendump {frame} display{output_index}")
        width, height, _ = ppm_image(frame)
        require(
            len(matching) == 1,
            f"display{output_index} has {len(matching)} matching public output descriptions",
            "keep DRM-card output names aligned with the pinned QEMU display order",
            f"open {frame}; /opt/seeddesk/seeddesk-wayland-probe --output-layout",
        )
        description = matching[0]
        snapshot = description.get("snapshot")
        rectangle = description.get("guest_rectangle")
        require(
            isinstance(snapshot, dict)
            and (snapshot.get("width"), snapshot.get("height")) == (width, height),
            f"output {output_index} describes snapshot {snapshot!r}, not its {width}x{height} screendump",
            "derive each pointer coordinate grid from the same current mode the scanout uses",
            f"open {frame}; /opt/seeddesk/seeddesk-wayland-probe --output-layout",
        )
        require(
            isinstance(rectangle, dict)
            and all(isinstance(rectangle.get(field), int) for field in ("x", "y", "width", "height"))
            and rectangle["width"] > 0
            and rectangle["height"] > 0,
            f"output {output_index} has no usable guest pointer rectangle: {rectangle!r}",
            "report the output's positive public logical rectangle",
            "/opt/seeddesk/seeddesk-wayland-probe --output-layout",
        )
        rectangles.append(
            (
                rectangle["x"],
                rectangle["y"],
                rectangle["width"],
                rectangle["height"],
            )
        )

    left, right = rectangles
    left_right, left_bottom = left[0] + left[2], left[1] + left[3]
    right_right, right_bottom = right[0] + right[2], right[1] + right[3]
    vertical_overlap = left[1] < right_bottom and right[1] < left_bottom
    horizontal_overlap = left[0] < right_right and right[0] < left_right
    touches = (
        (left_right == right[0] or right_right == left[0]) and vertical_overlap
    ) or ((left_bottom == right[1] or right_bottom == left[1]) and horizontal_overlap)
    require(
        touches,
        f"the full guest's public pointer rectangles do not share an edge: {rectangles!r}",
        "publish the connected output layout the absolute input stack uses",
        "/opt/seeddesk/seeddesk-wayland-probe --output-layout",
    )
