from __future__ import annotations

from collections.abc import Callable, Iterator
from functools import lru_cache
import os
from pathlib import Path
import time
from typing import TYPE_CHECKING

import atomic_file

from .configuration import (
    Clock,
    SCREENDUMP_READY_POLL_SECONDS,
    SYSTEM_CLOCK,
)
from .core import require
from .margins import MarginKind, bounded_wait

if TYPE_CHECKING:
    from .guest import Guest
from .visual_constants import (
    ACTION_OUTCOME_TIMEOUT,
    APP_SURFACE_COLORS,
    BAR_CLOCK_BOX_WIDTH,
    BAR_CLOCK_MINIMUM_VISIBLE_PIXELS,
    BAR_CLOCK_TEXT_MIN_CHANNEL,
    BAR_FRAME_RATE_BOX_LEFT,
    BAR_FRAME_RATE_BOX_RIGHT,
    BAR_FRAME_RATE_COLOR,
    BAR_READINGS_BOX_WIDTH,
    BAR_WINDOW_STRIP_LEFT,
    CURSOR_BOTTOM_ROW,
    CURSOR_FILL_COLOR,
    CURSOR_OUTLINE_COLOR,
    CURSOR_TOP_ROW,
    DESKTOP_ACTIVE_BUTTON_COLOR,
    DESKTOP_BACKGROUND_COLOR,
    DESKTOP_BUTTON_GAP,
    DESKTOP_BUTTON_MARGIN,
    DESKTOP_BUTTON_WIDTH,
    DESKTOP_SELECTOR_LEFT,
    FOCUS_BORDER_COLOR,
    FULL_VM_POINTER_REGION_MINIMUM_Y,
    MENU_BAR_HEIGHT,
    MENU_MARK_COLUMNS,
    MENU_MARK_CURSOR_ROWS,
    MUTATOR_CARD_FILL_COLOR,
    MUTATOR_AGENT_STOP_COLOR,
    MUTATOR_AGENT_STOP_MIN_PIXELS,
    MUTATOR_CARET_COLOR,
    MUTATOR_CARET_HEIGHT,
    MUTATOR_CARET_SETTLE_SECONDS,
    MUTATOR_CARET_WIDTH,
    MUTATOR_MODAL_SHADE_ALPHA,
    MUTATOR_MODAL_SHADE_COLOR,
    MUTATOR_NEW_APP_CARET_COLOR,
    MUTATOR_NEW_APP_CARET_HEIGHT,
    MUTATOR_NEW_APP_CARET_WIDTH,
    PROVIDER_ACTIVITY_TOGGLE_COLOR,
    PROVIDER_ACTIVITY_TOGGLE_HEIGHT,
    PROVIDER_ACTIVITY_TOGGLE_WIDTH,
    RESIZE_ARROW_REACH,
    SHELL_TEXT_COLOR,
    SNIP_OUTLINE_COLOR,
    WINDOW_FOCUSED_BUTTON_COLOR,
    WINDOW_FOCUSED_BUTTON_EDGE_COLOR,
    WINDOW_FRAME_SEARCH,
    WINDOW_MENU_PADDING,
    WINDOW_MENU_PANEL_COLOR,
    WINDOW_MENU_ROW_HEIGHT,
    WINDOW_MENU_SEPARATOR_HEIGHT,
    WINDOW_TITLE_BAR_PROBE,
    WIDGET_PICK_CAPTION_EDGE_COLOR,
    WIDGET_PICK_CAPTION_MAX_HEIGHT,
)

def ppm_summary(path: Path) -> tuple[int, int, int]:
    data = path.read_bytes()
    header, pixels = data.split(b"\n255\n", 1)
    dimensions = header.splitlines()[-1].split()
    width, height = int(dimensions[0]), int(dimensions[1])
    dark = 0
    foreground = 0
    for offset in range(0, len(pixels), 3):
        red, green, blue = pixels[offset : offset + 3]
        is_background = 20 <= red <= 45 and 20 <= green <= 45 and 20 <= blue <= 45
        dark += int(is_background)
        foreground += int(not is_background)
    return width * height, dark, foreground


def ppm_region(path: Path, *, minimum_y: int) -> bytes:
    data = path.read_bytes()
    header, pixels = data.split(b"\n255\n", 1)
    dimensions = header.splitlines()[-1].split()
    width, height = int(dimensions[0]), int(dimensions[1])
    require(
        0 <= minimum_y < height,
        f"PPM crop row {minimum_y} is outside {width}x{height}",
        "restore the full-VM display geometry contract",
        f"inspect {path}",
    )
    return pixels[minimum_y * width * 3 :]


def ppm_color_count(path: Path, color: tuple[int, int, int], tolerance: int = 0) -> int:
    """Count whole pixels matching `color` within `tolerance`; `_match_mask` emits 0/1 bytes so
    `bit_count()` counts matches without per-pixel Python loops.
    """
    data = path.read_bytes()
    _, pixels = data.split(b"\n255\n", 1)
    tables = tuple(_channel_membership(value, tolerance) for value in color)
    whole = len(pixels) // 3
    count = _match_mask(pixels, 0, whole * 3, tables).bit_count()
    # A frame QEMU has not finished writing can end mid-pixel, and the scan
    # this replaces then compared only the channels that had arrived. Keep
    # that answer: the trailing bytes are a pixel of their own to `zip`.
    remainder = pixels[whole * 3 :]
    if remainder and all(
        abs(actual - expected) <= tolerance
        for actual, expected in zip(remainder, color)
    ):
        count += 1
    return count


def ppm_region_color_count(
    path: Path,
    color: tuple[int, int, int],
    *,
    left: int,
    top: int,
    right: int,
    bottom: int,
    tolerance: int = 0,
) -> int:
    width, height, pixels = ppm_image(path)
    left = max(0, min(left, width))
    right = max(left, min(right, width))
    top = max(0, min(top, height))
    bottom = max(top, min(bottom, height))
    return sum(
        all(
            abs(actual - expected) <= tolerance
            for actual, expected in zip(
                pixels[(y * width + x) * 3 : (y * width + x + 1) * 3], color
            )
        )
        for y in range(top, bottom)
        for x in range(left, right)
    )


def ppm_box_color_count(
    path: Path,
    box: tuple[int, int, int, int],
    color: tuple[int, int, int],
    tolerance: int = 0,
) -> int:
    width, height, pixels = ppm_image(path)
    left, top, right, bottom = box
    count = 0
    for y in range(max(top, 0), min(bottom + 1, height)):
        for x in range(max(left, 0), min(right + 1, width)):
            offset = (y * width + x) * 3
            if all(
                abs(pixels[offset + channel] - expected) <= tolerance
                for channel, expected in enumerate(color)
            ):
                count += 1
    return count


def ppm_color_components(
    path: Path,
    color: tuple[int, int, int],
    *,
    left: int = 0,
    top: int = 0,
    right: int | None = None,
    bottom: int | None = None,
) -> list[tuple[int, int, int, int, int]]:
    """Connected exact-color regions as left, top, right, bottom, and pixels."""
    width, height, pixels = ppm_image(path)
    left = max(0, min(left, width))
    right = width if right is None else max(left, min(right, width))
    top = max(0, min(top, height))
    bottom = height if bottom is None else max(top, min(bottom, height))
    needle = bytes(color)
    remaining: set[int] = set()
    for y in range(top, bottom):
        row = pixels[(y * width + left) * 3 : (y * width + right) * 3]
        start = 0
        while True:
            offset = row.find(needle, start)
            if offset < 0:
                break
            start = offset + 1
            if offset % 3 == 0:
                remaining.add(y * width + left + offset // 3)

    components: list[tuple[int, int, int, int, int]] = []
    while remaining:
        seed = remaining.pop()
        stack = [seed]
        minimum_x = maximum_x = seed % width
        minimum_y = maximum_y = seed // width
        count = 0
        while stack:
            pixel = stack.pop()
            x, y = pixel % width, pixel // width
            count += 1
            minimum_x = min(minimum_x, x)
            maximum_x = max(maximum_x, x)
            minimum_y = min(minimum_y, y)
            maximum_y = max(maximum_y, y)
            neighbours = []
            if x > left:
                neighbours.append(pixel - 1)
            if x + 1 < right:
                neighbours.append(pixel + 1)
            if y > top:
                neighbours.append(pixel - width)
            if y + 1 < bottom:
                neighbours.append(pixel + width)
            for neighbour in neighbours:
                if neighbour in remaining:
                    remaining.remove(neighbour)
                    stack.append(neighbour)
        components.append((minimum_x, minimum_y, maximum_x, maximum_y, count))
    return sorted(components, key=lambda component: (component[1], component[0]))


def provider_activity_toggle_boxes(path: Path) -> list[tuple[int, int, int, int]]:
    width, height, _ = ppm_image(path)
    boxes = []
    for left, top, right, bottom, pixels in ppm_color_components(
        path,
        PROVIDER_ACTIVITY_TOGGLE_COLOR,
        left=width // 2,
        bottom=height - MENU_BAR_HEIGHT,
    ):
        component_width = right - left + 1
        component_height = bottom - top + 1
        if (
            abs(component_width - PROVIDER_ACTIVITY_TOGGLE_WIDTH) <= 2
            and abs(component_height - PROVIDER_ACTIVITY_TOGGLE_HEIGHT) <= 2
            and pixels >= 500
        ):
            boxes.append((left, top, right, bottom))
    return boxes


def mutator_agent_stop_is_visible(path: Path) -> bool:
    return (
        ppm_color_count(path, MUTATOR_AGENT_STOP_COLOR, tolerance=2)
        >= MUTATOR_AGENT_STOP_MIN_PIXELS
    )


def ppm_image(path: Path) -> tuple[int, int, bytes]:
    data = path.read_bytes()
    header, pixels = data.split(b"\n255\n", 1)
    width, height = (int(value) for value in header.splitlines()[-1].split())
    return width, height, pixels


@lru_cache(maxsize=32)
def _channel_membership(value: int, tolerance: int) -> bytes:
    """A pure color predicate table; never cache frame or geometry evidence."""
    return bytes(abs(channel - value) <= tolerance for channel in range(256))


def _match_mask(
    pixels: bytes, start: int, stop: int, tables: tuple[bytes, ...]
) -> int:
    """Return an int whose byte `i` is 1 where pixel `i` matches; ANDing 0/1-byte planes avoids
    carries. Callers must bounds-clip and pixel-align `start`/`stop` (`% 3`) or planes silently
    misalign.
    """
    red, green, blue = (
        int.from_bytes(pixels[start + channel : stop : 3].translate(table), "little")
        for channel, table in enumerate(tables)
    )
    return red & green & blue


def _matching_color_pixels(
    pixels: bytes,
    width: int,
    color: tuple[int, int, int],
    tolerance: int,
    area: tuple[int, int, int, int],
) -> Iterator[tuple[int, int]]:
    """Yield RGB matches row-by-row inside a pre-clipped area so narrow/early cursor searches avoid
    full-frame scans. Callers hold immutable bytes; reused screendump paths are always re-read.
    """
    left, top, right, bottom = area
    if left > right or top > bottom:
        return
    tables = tuple(_channel_membership(value, tolerance) for value in color)
    count = right - left + 1
    for y in range(top, bottom + 1):
        start = (y * width + left) * 3
        mask = _match_mask(pixels, start, start + count * 3, tables).to_bytes(
            count, "little"
        )
        column = mask.find(b"\x01")
        while column >= 0:
            yield left + column, y
            column = mask.find(b"\x01", column + 1)


def complete_screendump(path: Path) -> bool:
    try:
        with path.open("rb") as image:
            header = image.read(256)
            separator = header.find(b"\n255\n")
            if not header.startswith(b"P6\n") or separator < 0:
                return False
            width, height = (
                int(value)
                for value in header[:separator].splitlines()[-1].split()
            )
            if width <= 0 or height <= 0:
                return False
            expected = separator + len(b"\n255\n") + width * height * 3
            return os.fstat(image.fileno()).st_size == expected
    except (OSError, ValueError):
        return False


def wait_for_complete_screendump(
    path: Path,
    *,
    seconds: float,
    clock: Clock = SYSTEM_CLOCK,
) -> bool:
    """Wait on QEMU's acknowledged but asynchronously written screen frame."""
    with bounded_wait(
        MarginKind.SCREEN_FRAME, seconds, clock=clock.monotonic
    ) as wait:
        while not complete_screendump(path):
            remaining = wait.remaining
            if remaining <= 0:
                return False
            clock.sleep(min(SCREENDUMP_READY_POLL_SECONDS, remaining))
        wait.matched = True
        return True


def ppm_pixel(pixels: bytes, width: int, x: int, y: int) -> tuple[int, int, int]:
    offset = (y * width + x) * 3
    return (pixels[offset], pixels[offset + 1], pixels[offset + 2])


def wears_color(pixel: tuple[int, int, int], color: tuple[int, int, int]) -> bool:
    """Whether one pixel carries `color`, within scanout rounding."""
    return all(abs(actual - expected) <= 2 for actual, expected in zip(pixel, color))


def client_ink(pixel: tuple[int, int, int]) -> bool:
    """True if pixel is client content: desktop background and drop shadows are gray and <=
    DESKTOP_BACKGROUND_COLOR[0] + 6, whereas client pixels are brighter or non-gray. Excludes
    FOCUS_BORDER_COLOR so window measurements are not shifted by a border width.
    """
    if wears_color(pixel, FOCUS_BORDER_COLOR):
        return False
    return max(pixel) > DESKTOP_BACKGROUND_COLOR[0] + 6 or max(pixel) - min(pixel) > 6


def window_frame_bounds(
    path: Path, window: tuple[int, int, int, int]
) -> tuple[int, int, int] | None:
    """Return (top_row, left_col, right_col) of the client's drawn frame, or None. Probes the middle
    column to avoid rounded corners, then spans the full-width title bar.
    """
    x, y, width, _ = window
    screen_width, screen_height, pixels = ppm_image(path)
    column = x + width // 2
    if not (0 <= column < screen_width and 0 <= y < screen_height):
        return None
    top = next(
        (
            row
            for row in range(y, min(y + WINDOW_FRAME_SEARCH, screen_height))
            if client_ink(ppm_pixel(pixels, screen_width, column, row))
        ),
        None,
    )
    if top is None:
        return None
    row = top + WINDOW_TITLE_BAR_PROBE
    if row >= screen_height:
        return None
    columns = [
        probe
        for probe in range(
            max(x - WINDOW_FRAME_SEARCH, 0),
            min(x + width + WINDOW_FRAME_SEARCH, screen_width),
        )
        if client_ink(ppm_pixel(pixels, screen_width, probe, row))
    ]
    if not columns:
        return None
    return top, columns[0], columns[-1]


def ppm_region_beyond_the_bar_readings(path: Path, *, minimum_y: int) -> bytes:
    """`ppm_region` with only the clock/FPS box blanked: those repaint every second, whereas
    dropping the whole bottom bar strip would hide a pointer pushed against the bottom edge.
    """
    width, height, _ = ppm_image(path)
    region = ppm_region(path, minimum_y=minimum_y)
    box = (
        max(width - BAR_READINGS_BOX_WIDTH, 0),
        max(height - MENU_BAR_HEIGHT - minimum_y, 0),
        width - 1,
        height - 1 - minimum_y,
    )
    return blank_rect(width, region, box)


def full_vm_pointer_region(path: Path) -> bytes:
    return ppm_region_beyond_the_bar_readings(
        path, minimum_y=FULL_VM_POINTER_REGION_MINIMUM_Y
    )


def bar_strip(path: Path) -> bytes:
    width, height, pixels = ppm_image(path)
    return pixels[max(height - MENU_BAR_HEIGHT, 0) * width * 3 :]


def active_desktop_number(path: Path) -> int | None:
    width, height, pixels = ppm_image(path)
    y = height - MENU_BAR_HEIGHT + DESKTOP_BUTTON_MARGIN + 1
    active = []
    for desktop in range(4):
        x = (
            DESKTOP_SELECTOR_LEFT
            + desktop * (DESKTOP_BUTTON_WIDTH + DESKTOP_BUTTON_GAP)
            + 1
        )
        if 0 <= x < width and 0 <= y < height and wears_color(
            ppm_pixel(pixels, width, x, y), DESKTOP_ACTIVE_BUTTON_COLOR
        ):
            active.append(desktop + 1)
    return active[0] if len(active) == 1 else None


def pixel_matches(path: Path, x: int, y: int, color: tuple[int, int, int]) -> bool:
    width, height, pixels = ppm_image(path)
    if not (0 <= x < width and 0 <= y < height):
        return False
    return wears_color(ppm_pixel(pixels, width, x, y), color)


def color_bounds(
    path: Path,
    color: tuple[int, int, int],
    *,
    top: int | None = None,
    bottom: int | None = None,
    left: int = 0,
) -> tuple[int, int, int, int] | None:
    """Bounding box of all pixels matching exact `color`, or None; locates shell controls by unique
    color without assuming desktop layout.
    """
    width, height, pixels = ppm_image(path)
    needle = bytes(color)
    first_row = 0 if top is None else max(top, 0)
    last_row = height if bottom is None else min(bottom, height)
    minimum_x = minimum_y = maximum_x = maximum_y = None
    for y in range(first_row, last_row):
        row = pixels[y * width * 3 : (y + 1) * width * 3]
        start = 0
        while True:
            index = row.find(needle, start)
            if index < 0:
                break
            start = index + 1
            if index % 3 or index // 3 < left:
                continue
            x = index // 3
            minimum_x = x if minimum_x is None else min(minimum_x, x)
            maximum_x = x if maximum_x is None else max(maximum_x, x)
            minimum_y = y if minimum_y is None else min(minimum_y, y)
            maximum_y = y
    if minimum_x is None:
        return None
    return minimum_x, minimum_y, maximum_x, maximum_y


def mutator_shaded(color: tuple[int, int, int]) -> tuple[int, int, int]:
    """Compute `color` after the permission card's near-opaque full-window shade is blended over it
    (affecting sidebar markers and everything behind the card).
    """
    return tuple(
        (shade * MUTATOR_MODAL_SHADE_ALPHA + channel * (255 - MUTATOR_MODAL_SHADE_ALPHA))
        // 255
        for shade, channel in zip(MUTATOR_MODAL_SHADE_COLOR, color)
    )


def mutator_window_origin(
    path: Path, card: tuple[int, int, int, int]
) -> tuple[int, int] | None:
    """Locate the Mutator window's (0,0) on screen from a raised permission card: its fill color is
    unique while no picker/menu is open and sits 1px inside the expected rect; size mismatches are
    rejected.
    """
    x, y, width, height = card
    box = color_bounds(path, MUTATOR_CARD_FILL_COLOR)
    if box is None:
        return None
    left, top, right, bottom = box
    if (
        abs(right - left + 1 - (width - 2)) > 2
        or abs(bottom - top + 1 - (height - 2)) > 2
    ):
        return None
    return left - x - 1, top - y - 1


def focused_bar_button(path: Path) -> tuple[int, int, int, int] | None:
    """Return the focused window's bar button box by requiring both the inner armed fill and outer
    green outline; fill alone is 2px narrower/shorter and neither alone proves focus.
    """
    _, height, _ = ppm_image(path)
    boxes = [
        color_bounds(
            path,
            color,
            top=height - MENU_BAR_HEIGHT,
            left=BAR_WINDOW_STRIP_LEFT,
        )
        for color in (WINDOW_FOCUSED_BUTTON_COLOR, WINDOW_FOCUSED_BUTTON_EDGE_COLOR)
    ]
    if any(box is None for box in boxes):
        return None
    return (
        min(box[0] for box in boxes),
        min(box[1] for box in boxes),
        max(box[2] for box in boxes),
        max(box[3] for box in boxes),
    )


def window_menu_panel(path: Path) -> tuple[int, int, int, int] | None:
    _, height, _ = ppm_image(path)
    return color_bounds(
        path, WINDOW_MENU_PANEL_COLOR, bottom=height - MENU_BAR_HEIGHT
    )


def window_menu_row_center(panel: tuple[int, int, int, int], row: tuple[int, int]) -> int:
    """Center y of a window menu entry; `row` is (entries_above, dividers_above), and `panel` is the
    interior starting 1px below the panel's top edge.
    """
    rows_above, dividers_above = row
    top = (
        panel[1]
        - 1
        + WINDOW_MENU_PADDING
        + rows_above * WINDOW_MENU_ROW_HEIGHT
        + dividers_above * WINDOW_MENU_SEPARATOR_HEIGHT
    )
    return top + WINDOW_MENU_ROW_HEIGHT // 2


def window_menu_row_pixels(path: Path, panel: tuple[int, int, int, int], row: tuple[int, int]) -> bytes:
    width, _, pixels = ppm_image(path)
    center = window_menu_row_center(panel, row)
    left, _, right, _ = panel
    top = center - WINDOW_MENU_ROW_HEIGHT // 2
    return b"".join(
        pixels[(y * width + left) * 3 : (y * width + right + 1) * 3]
        for y in range(top, top + WINDOW_MENU_ROW_HEIGHT)
    )


def bar_strip_color_pixels(
    path: Path, color: tuple[int, int, int], left: int, right: int
) -> int:
    """Count exact `color` pixels in the bar strip; `left` and `right` are offsets from the right
    edge because status readouts are right-aligned across resolutions.
    """
    width, height, pixels = ppm_image(path)
    count = 0
    for y in range(max(height - MENU_BAR_HEIGHT, 0), height):
        for x in range(max(width - left, 0), max(width - right, 0)):
            offset = (y * width + x) * 3
            if all(
                abs(pixels[offset + channel] - expected) <= 2
                for channel, expected in enumerate(color)
            ):
                count += 1
    return count


def bar_clock_pixels(path: Path) -> int:
    """Count neutral/antialiased clock-glyph pixels inside BAR_CLOCK_BOX_WIDTH; excludes brighter
    pointer pixels and stops before the left-adjacent FPS readout so FPS cannot mask a missing
    clock.
    """
    width, height, pixels = ppm_image(path)
    count = 0
    for y in range(max(height - MENU_BAR_HEIGHT, 0), height):
        for x in range(max(width - BAR_CLOCK_BOX_WIDTH, 0), width):
            offset = (y * width + x) * 3
            color = pixels[offset : offset + 3]
            if (
                max(color) - min(color) <= 2
                and min(color) >= BAR_CLOCK_TEXT_MIN_CHANNEL
                and max(color) <= SHELL_TEXT_COLOR[0] + 2
            ):
                count += 1
    return count


def bar_clock_is_drawn(path: Path) -> bool:
    """True if clock coverage exceeds BAR_CLOCK_MINIMUM_VISIBLE_PIXELS; cursor is excluded and the
    small threshold is independent of which digits are shown.
    """
    return bar_clock_pixels(path) > BAR_CLOCK_MINIMUM_VISIBLE_PIXELS


def bar_frame_rate_pixels(path: Path) -> int:
    """Count exact BAR_FRAME_RATE_COLOR pixels in the FPS box; nothing else is drawn there, so a
    drawn readout yields exact pixels and a missing one zero.
    """
    return bar_strip_color_pixels(
        path,
        BAR_FRAME_RATE_COLOR,
        BAR_FRAME_RATE_BOX_LEFT,
        BAR_FRAME_RATE_BOX_RIGHT,
    )


# TEXT_BEAM_STEM_* mirror `text_beam_ink` in `crates/seeddesk-desktop/src/main.rs`
# (`the_text_beams_stem_reads_the_same_however_it_is_drawn`: 2 fill + 2 outline cols for 10 rows,
# unique vs arrow). CURSOR_PROBE_WINDOW_COLOR reads `WINDOW_PIXEL` (`tests/vm/cursor_probe.rs`,
# wl_shm BGRA -> RGB).
CURSOR_PROBE_WINDOW_COLOR = (44, 96, 154)
# And of the submenu that fixture opens on its own menu, which is what says
# where the desktop put a menu positioned against another menu.
# `SUBMENU_PIXEL` in the same file.
POPUP_PROBE_SUBMENU_COLOR = (196, 63, 152)
# The same, for the pointer-lock probe's own window. `WINDOW_PIXEL` in
# `tests/vm/pointer_lock_probe.rs`.
POINTER_LOCK_PROBE_WINDOW_COLOR = (154, 44, 96)
# And of the second window it opens for the keyboard to go to.
POINTER_LOCK_COMPANION_WINDOW_COLOR = (96, 154, 44)
# Mirrored from `CURSOR_POSITION_HINT` in `tests/vm/pointer_lock_probe.rs` (window-local coords):
# the desktop restores the pointer here when reclaiming it.
POINTER_LOCK_CURSOR_HINT = (40, 32)
TEXT_BEAM_STEM_TOP = 5
TEXT_BEAM_STEM_ROWS = 10
# Mirrors generation-owned pointing-hand solid regions (4-col index finger for 5 rows + wider palm),
# uniquely distinguishing it from other cursors/text without relying on anti-aliased fringes.
POINTING_HAND_STEM_TOP = 1
POINTING_HAND_STEM_ROWS = 5
POINTING_HAND_PALM_ROW = 12


def text_beam_tip(path: Path, area: tuple[int, int, int, int]) -> tuple[int, int] | None:
    """Locate the text beam's hotspot inside `area`, or None; shifts back from the stem top to the
    middle hotspot so positions compare directly with `cursor_tip`.
    """
    width, height, pixels = ppm_image(path)

    def is_color(x: int, y: int, color: tuple[int, int, int]) -> bool:
        if not (0 <= x < width and 0 <= y < height):
            return False
        offset = (y * width + x) * 3
        return all(
            abs(pixels[offset + channel] - value) <= 2
            for channel, value in enumerate(color)
        )

    def is_stem(x: int, y: int) -> bool:
        for row in range(TEXT_BEAM_STEM_ROWS):
            line = y + row
            if not (
                is_color(x - 2, line, CURSOR_OUTLINE_COLOR)
                and is_color(x - 1, line, CURSOR_FILL_COLOR)
                and is_color(x, line, CURSOR_FILL_COLOR)
                and is_color(x + 1, line, CURSOR_OUTLINE_COLOR)
            ):
                return False
        return True

    left, top, right, bottom = area
    for y in range(max(top, 0), min(bottom, height - 1) + 1):
        for x in range(max(left, 2), min(right, width - 2) + 1):
            if is_stem(x, y):
                return x, y + TEXT_BEAM_STEM_TOP
    return None


def pointing_hand_tip(
    path: Path, area: tuple[int, int, int, int]
) -> tuple[int, int] | None:
    width, height, pixels = ppm_image(path)

    def is_dark(x: int, y: int) -> bool:
        if not (0 <= x < width and 0 <= y < height):
            return False
        offset = (y * width + x) * 3
        return max(pixels[offset : offset + 3]) <= 35

    def is_gray_outline(x: int, y: int) -> bool:
        if not (0 <= x < width and 0 <= y < height):
            return False
        offset = (y * width + x) * 3
        color = pixels[offset : offset + 3]
        return max(color) - min(color) <= 2 and 170 <= color[0] <= 245

    def is_hand(x: int, y: int) -> bool:
        for row in range(
            POINTING_HAND_STEM_TOP,
            POINTING_HAND_STEM_TOP + POINTING_HAND_STEM_ROWS,
        ):
            line = y + row
            if not (
                is_gray_outline(x - 2, line)
                and is_dark(x - 1, line)
                and is_dark(x, line)
                and is_gray_outline(x + 1, line)
            ):
                return False
        palm = y + POINTING_HAND_PALM_ROW
        return (
            is_gray_outline(x - 6, palm)
            and all(is_dark(column, palm) for column in range(x - 5, x + 10))
            and is_gray_outline(x + 10, palm)
        )

    left, top, right, bottom = area
    for y in range(max(top, 0), min(bottom, height - 1) + 1):
        for x in range(max(left, 6), min(right, width - 11) + 1):
            if is_hand(x, y):
                return x, y
    return None


def cursor_tip(path: Path, area: tuple[int, int, int, int]) -> tuple[int, int] | None:
    """Locate pointer hotspot in `area` by matching the full two-color widening arrow silhouette
    (rejects glyphs/solid fills on light or dark windows) and offsetting by CURSOR_TOP_ROW to get
    the compositor hotspot.
    """
    width, height, pixels = ppm_image(path)

    def is_color(x: int, y: int, color: tuple[int, int, int]) -> bool:
        if not (0 <= x < width and 0 <= y < height):
            return False
        offset = (y * width + x) * 3
        return all(
            abs(pixels[offset + channel] - value) <= 2
            for channel, value in enumerate(color)
        )

    def is_cursor(x: int, y: int) -> bool:
        for row in range(CURSOR_TOP_ROW, CURSOR_BOTTOM_ROW + 1):
            line = y + row - CURSOR_TOP_ROW
            if not is_color(x - 1, line, CURSOR_OUTLINE_COLOR):
                return False
            if not is_color(x + row + 1, line, CURSOR_OUTLINE_COLOR):
                return False
            if not all(
                is_color(x + column, line, CURSOR_FILL_COLOR) for column in range(row)
            ):
                return False
        return True

    left, top, right, bottom = area
    # Candidate coordinates name the outline column, one pixel left of x.
    # Keep the original area's inclusive first-row bounds: the remaining
    # shape may extend outside that area, but must still fit on the scanout.
    fill_red, fill_green, fill_blue = CURSOR_FILL_COLOR
    for outline_x, y in _matching_color_pixels(
        pixels,
        width,
        CURSOR_OUTLINE_COLOR,
        2,
        (
            max(left, 1) - 1,
            max(top, 0),
            min(right, width - 1) - 1,
            min(bottom, height - 1),
        ),
    ):
        x = outline_x + 1
        # The first widening row must also begin with fill. Reject glyphs and
        # solid outline-colored areas before walking the complete silhouette.
        offset = (y * width + x) * 3
        if (
            abs(pixels[offset] - fill_red) <= 2
            and abs(pixels[offset + 1] - fill_green) <= 2
            and abs(pixels[offset + 2] - fill_blue) <= 2
            and is_cursor(x, y)
        ):
            return x, y - CURSOR_TOP_ROW
    return None


def resize_arrow_tip(path: Path, area: tuple[int, int, int, int]) -> tuple[int, int] | None:
    """Locate pointer hotspot during a border resize cursor (which replaces the normal arrow). All 8
    resize arrows are symmetric around the hotspot in a desktop-unique outline color, so the bbox
    midpoint gives the hotspot unless wider than RESIZE_ARROW_REACH or clipped.
    """
    width, height, pixels = ppm_image(path)
    left, top, right, bottom = area
    left, top = max(left, 0), max(top, 0)
    right, bottom = min(right, width - 1), min(bottom, height - 1)
    columns: list[int] = []
    rows: list[int] = []
    for y in range(top, bottom + 1):
        for x in range(left, right + 1):
            offset = (y * width + x) * 3
            if tuple(pixels[offset : offset + 3]) == CURSOR_OUTLINE_COLOR:
                columns.append(x)
                rows.append(y)
    if not columns:
        return None
    box = (min(columns), min(rows), max(columns), max(rows))
    if max(box[2] - box[0], box[3] - box[1]) > RESIZE_ARROW_REACH:
        # Wider than any zone's arrow is drawn at any scale, so these pixels are
        # not one shape centered on anything. Their middle would name a position
        # the pointer is not at, and a reading that cannot be trusted is none.
        return None
    if box[0] <= left or box[1] <= top or box[2] >= right or box[3] >= bottom:
        # Cut off by the screen or by the area asked about, and the middle of
        # what survived is not the middle of the shape.
        return None
    return (box[0] + box[2]) // 2, (box[1] + box[3]) // 2


def solid_component_bounds(
    path: Path,
    color: tuple[int, int, int],
    component_width: int,
    component_height: int,
    rows: tuple[int, int] | None = None,
) -> tuple[int, int, int, int] | None:

    width, height, pixels = ppm_image(path)
    first_row, last_row = rows if rows else (0, height - 1)
    matching = set(
        _matching_color_pixels(
            pixels,
            width,
            color,
            1,
            (0, max(first_row, 0), width - 1, min(last_row, height - 1)),
        )
    )

    components: list[tuple[int, int, int, int]] = []
    while matching:
        pending = [matching.pop()]
        component: list[tuple[int, int]] = []
        while pending:
            pixel = pending.pop()
            component.append(pixel)
            x, y = pixel
            for neighbour in ((x - 1, y), (x + 1, y), (x, y - 1), (x, y + 1)):
                if neighbour in matching:
                    matching.remove(neighbour)
                    pending.append(neighbour)
        left = min(x for x, _ in component)
        top = min(y for _, y in component)
        right = max(x for x, _ in component)
        bottom = max(y for _, y in component)
        if (
            right - left + 1 == component_width
            and bottom - top + 1 == component_height
            and len(component) == component_width * component_height
        ):
            components.append((left, top, right, bottom))
    return components[0] if len(components) == 1 else None


def caret_bounds(
    path: Path, rows: tuple[int, int] | None = None
) -> tuple[int, int, int, int] | None:
    """Locate the message-field caret (None during blink off-phase); exact dimensions disambiguate
    it from other accent marks sharing MUTATOR_CARET_COLOR, and `rows` keeps blink polling cheap.
    """
    return solid_component_bounds(
        path,
        MUTATOR_CARET_COLOR,
        MUTATOR_CARET_WIDTH,
        MUTATOR_CARET_HEIGHT,
        rows,
    )


def new_app_caret_bounds(
    path: Path, rows: tuple[int, int] | None = None
) -> tuple[int, int, int, int] | None:
    return solid_component_bounds(
        path,
        MUTATOR_NEW_APP_CARET_COLOR,
        MUTATOR_NEW_APP_CARET_WIDTH,
        MUTATOR_NEW_APP_CARET_HEIGHT,
        rows,
    )


def message_text_right_edge(path: Path, caret: tuple[int, int, int, int], span: int = 240) -> int | None:
    width, _, pixels = ppm_image(path)
    left, top, _, bottom = caret
    for x in range(left - 1, max(left - span, 0) - 1, -1):
        for y in range(top, bottom + 1):
            offset = (y * width + x) * 3
            if all(channel >= 120 for channel in pixels[offset : offset + 3]):
                return x
    return None


def distinct_colors(path: Path, rect: tuple[int, int, int, int]) -> int:
    """Count distinct RGB colors in `rect` to detect whether a thumbnail was rendered (empty field
    is 1 flat fill, whereas downscaling averages away bright text so brightness checks fail).
    """
    width, _, pixels = ppm_image(path)
    left, top, right, bottom = rect
    colors = set()
    for y in range(top, bottom + 1):
        row = (y * width + left) * 3
        for x in range(right - left + 1):
            colors.add(pixels[row + x * 3 : row + x * 3 + 3])
    return len(colors)


def blank_rect(width: int, pixels: bytes, rect: tuple[int, int, int, int]) -> bytes:
    left, top, right, bottom = rect
    blanked = bytearray(pixels)
    for y in range(top, bottom + 1):
        blanked[(y * width + left) * 3 : (y * width + right + 1) * 3] = bytes((right - left + 1) * 3)
    return bytes(blanked)


def solid_color_marks(
    frame: Path, color: tuple[int, int, int]
) -> tuple[tuple[int, int, int, int] | None, int]:
    """Return (bbox, count) of exact `color` pixels above the bar strip; excludes the bar because
    bar art reuses these shades, and pairing bbox with count distinguishes hollow vs filled shapes.
    """
    width, height, pixels = ppm_image(frame)
    needle = bytes(color)
    limit = max(height - MENU_BAR_HEIGHT, 0) * width * 3
    left, top, right, bottom = width, height, -1, -1
    painted = 0
    offset = pixels.find(needle, 0, limit)
    while offset != -1:
        # A three-byte match that does not start on a pixel boundary is the
        # tail of one pixel and the head of the next, not a pixel wearing this
        # color, so it is stepped over rather than counted.
        if offset % 3 == 0:
            x, y = (offset // 3) % width, (offset // 3) // width
            left, top = min(left, x), min(top, y)
            right, bottom = max(right, x), max(bottom, y)
            painted += 1
        offset = pixels.find(needle, offset + 1, limit)
    if right < left or bottom < top:
        return None, 0
    return (left, top, right, bottom), painted


def selection_outline_size(frame: Path) -> tuple[int, int] | None:
    """Width/height of the snipping tool's green selection outline (drawn just inside selection
    edges); scans above the bar because the Menu button's sprout uses the same green.
    """
    box = selection_outline_box(frame)
    if box is None:
        return None
    left, top, right, bottom = box
    return (right - left + 1, bottom - top + 1)


def selection_outline_box(frame: Path) -> tuple[int, int, int, int] | None:
    """Bounding box of the drawn snipping selection outline (drawn just inside its edges), measuring
    the actual dragged rectangle rather than assumed pointer travel.
    """
    return solid_color_marks(frame, SNIP_OUTLINE_COLOR)[0]


def selection_outline_is_unbroken(frame: Path) -> bool:
    """True if the entire outer perimeter of the selection box is green; bbox alone misses visible
    gaps where the corner drag cursor overwrites outline pixels.
    """
    box = selection_outline_box(frame)
    if box is None:
        return False
    width, height, pixels = ppm_image(frame)
    left, top, right, bottom = box

    def is_green(x: int, y: int) -> bool:
        if not (0 <= x < width and 0 <= y < height):
            return False
        offset = (y * width + x) * 3
        return tuple(pixels[offset : offset + 3]) == SNIP_OUTLINE_COLOR

    return all(is_green(x, top) and is_green(x, bottom) for x in range(left, right + 1)) and all(
        is_green(left, y) and is_green(right, y) for y in range(top, bottom + 1)
    )


def complete_selection_outline_box(frame: Path) -> tuple[int, int, int, int] | None:
    """Return selection bbox only if its outline is unbroken: the broker can move the green cursor
    dot ahead of the redrawn outline, causing bbox alone to combine the old rect and new dot.
    """
    return selection_outline_box(frame) if selection_outline_is_unbroken(frame) else None


def menu_mark_strip(frame: Path) -> bytes:
    """Crop only the Menu mark's column strip in the bar so frame equality tests whether the mark
    moved without false diffs from the clock, FPS readout, or clients.
    """
    width, height, pixels = ppm_image(frame)
    left, right = MENU_MARK_COLUMNS
    require(
        right <= width and height > MENU_BAR_HEIGHT,
        f"a {width}x{height} screendump has no room for the bar's mark",
        "restore the full-VM display geometry contract",
        f"open {frame}",
    )
    rows = range(height - MENU_BAR_HEIGHT, height - MENU_MARK_CURSOR_ROWS)
    return b"".join(
        pixels[(row * width + left) * 3 : (row * width + right) * 3] for row in rows
    )


def scanout_area_above_the_bar(frame: Path) -> int:
    """Total pixel count compared by `changed_pixels_above_the_bar` (display area minus the excluded
    bar strip) for normalizing changed-pixel counts.
    """
    width, height, _ = ppm_image(frame)
    return max(height - MENU_BAR_HEIGHT, 0) * width


def changed_pixels_above_the_bar(first: Path, second: Path) -> int:
    """Count differing pixels between two frames above the bottom bar, excluding the bar's
    per-second wall clock (an idle terminal above it changes only its blinking cursor).
    """
    first_width, first_height, first_pixels = ppm_image(first)
    second_width, second_height, second_pixels = ppm_image(second)
    require(
        (first_width, first_height) == (second_width, second_height),
        "compared screendumps do not share one display geometry",
        "restore the full-VM display geometry contract",
        f"open {first}; open {second}",
    )
    above_the_bar = max(first_height - MENU_BAR_HEIGHT, 0) * first_width * 3
    first_region = first_pixels[:above_the_bar]
    second_region = second_pixels[:above_the_bar]
    if first_region == second_region:
        return 0
    difference = (
        int.from_bytes(first_region, "big") ^ int.from_bytes(second_region, "big")
    ).to_bytes(above_the_bar, "big")
    return sum(
        1
        for offset in range(0, above_the_bar, 3)
        if difference[offset] or difference[offset + 1] or difference[offset + 2]
    )


def _comparable_pixels(
    first: Path,
    second: Path,
    known_caret: tuple[int, int, int, int] | None,
) -> tuple[int, bytes, bytes] | None:
    """Return (width, first_bytes, second_bytes) with bar strip and caret-union blanked, or None on
    geometry mismatch (which callers treat as a rendered difference).
    """
    first_width, first_height, first_pixels = ppm_image(first)
    second_width, second_height, second_pixels = ppm_image(second)
    if (first_width, first_height) != (second_width, second_height):
        return None
    bar = (0, max(first_height - MENU_BAR_HEIGHT, 0), first_width - 1, first_height - 1)
    first_pixels = blank_rect(first_width, first_pixels, bar)
    second_pixels = blank_rect(second_width, second_pixels, bar)
    carets = [
        bounds
        for bounds in (known_caret, caret_bounds(first), caret_bounds(second))
        if bounds
    ]
    if carets:
        union = (
            min(bounds[0] for bounds in carets),
            min(bounds[1] for bounds in carets),
            max(bounds[2] for bounds in carets),
            max(bounds[3] for bounds in carets),
        )
        first_pixels = blank_rect(first_width, first_pixels, union)
        second_pixels = blank_rect(second_width, second_pixels, union)
    return first_width, first_pixels, second_pixels


def widget_picker_caption(frame: Path) -> tuple[int, int, int, int] | None:
    """Locate the widget picker's caption box via WIDGET_PICK_CAPTION_EDGE_COLOR (the picker's veil
    dims everything else out of that shade). Rejects boxes taller than
    WIDGET_PICK_CAPTION_MAX_HEIGHT because unveiled focused-window borders share that shade.
    """
    box = color_bounds(frame, WIDGET_PICK_CAPTION_EDGE_COLOR)
    if box is None or box[3] - box[1] + 1 > WIDGET_PICK_CAPTION_MAX_HEIGHT:
        return None
    return box


def widget_picker_selection_changed(first: Path, second: Path) -> bool:
    """Whether the picker's caption says something else than it did.

    Everything outside that panel is left out on purpose. The desktop under
    the veil keeps redrawing chrome of its own — the Merge Manager's sidebar
    row names the phase it is in, and that phase changes on its own poll — and
    a reading nobody pressed a key for must not be able to answer for the
    picker, in either direction: it must not stand in for feedback that has
    not been drawn yet, and it must not veto feedback that has.
    """
    before = widget_picker_caption(first)
    after = widget_picker_caption(second)
    if before is None or after is None:
        return before is not after
    if before != after:
        return True
    return not frames_match_within(first, second, before)


def frames_match_within(
    first: Path,
    second: Path,
    region: tuple[int, int, int, int],
    *,
    known_caret: tuple[int, int, int, int] | None = None,
) -> bool:
    """True if two frames match inside one box, blanking the bar and caret union via
    `_comparable_pixels` so a blinking caret inside the box does not register as a diff.
    """
    prepared = _comparable_pixels(first, second, known_caret)
    if prepared is None:
        return False
    width, first_pixels, second_pixels = prepared
    left, top, right, bottom = region
    for y in range(top, bottom + 1):
        start = (y * width + left) * 3
        end = (y * width + right + 1) * 3
        if first_pixels[start:end] != second_pixels[start:end]:
            return False
    return True


def frames_differ_beyond_the_caret_and_clock(
    first: Path,
    second: Path,
    *,
    known_caret: tuple[int, int, int, int] | None = None,
) -> bool:
    """True if frames differ beyond self-animating chrome (blanks bar clock/FPS and caret union).
    `known_caret` from an unveiled frame is needed when a picker/snipper veil dims the caret color
    and hides it from detection.
    """
    prepared = _comparable_pixels(first, second, known_caret)
    if prepared is None:
        return True
    _, first_pixels, second_pixels = prepared
    return first_pixels != second_pixels


SETTLE_FIRST_INTERVAL_SECONDS = 0.05

# One initial frame and the three most recent samples explain a failed wait
# without storing a full-display image on every poll for its entire budget.
SETTLE_RETAINED_FRAMES = 4


def settle_frame(
    guest: Guest,
    name: str,
    shows_update: Callable[[Path], bool],
    interval: float = 0.5,
    deadline_seconds: float = ACTION_OUTCOME_TIMEOUT,
    device: str | None = None,
    first_interval: float | None = SETTLE_FIRST_INTERVAL_SECONDS,
) -> Path:
    """Poll screendumps (`device` for non-primary QEMU output) because a journal log precedes
    scanout commit. Backs off from `first_interval` to `interval` (default 0.5s) to catch fast draws
    quickly while keeping heavy captures from starving workers.
    """
    from .causal_wait import await_condition
    from vm_transport import timed_step
    index = 0
    retained: list[Path] = []
    retention_noted = False
    def capture() -> Path:
        nonlocal index, retention_noted
        frame = guest.work / f"{name}-{index}.ppm"
        device_argument = f" {device}" if device is not None else ""
        with timed_step(guest, "settle_frame_capture"):
            guest.hmp(f"screendump {frame}{device_argument}")
        index += 1
        retained.append(frame)
        if len(retained) > SETTLE_RETAINED_FRAMES:
            # Every earlier sample has already been judged. A matching frame
            # returns immediately, so this can retire only an earlier miss;
            # the initial, current and latest failure evidence stay readable.
            retired = retained.pop(1)
            retired.unlink(missing_ok=True)
            if not retention_noted and frame.is_file():
                atomic_file.write_text(
                    guest.work / f"{name}-frame-retention.txt",
                    "Frame history is bounded: the first and three most recent "
                    "samples are retained. Older misses were checked and removed; "
                    "numbered frame names preserve their sample order.\n",
                    encoding="utf-8",
                )
                retention_noted = True
        return frame

    def check(frame: Path) -> bool:
        with timed_step(guest, "settle_frame_check"):
            return shows_update(frame)
    return await_condition(capture, check, boundary=f"frame update {name}",
                           seconds=deadline_seconds,
                           interval=interval if first_interval is None else min(first_interval, interval),
                           max_interval=None if first_interval is None else interval)


# The rim of a window that the veil may not cover: the desktop's focus
# outline round it and its title bar, both drawn above the window's content.
_WINDOW_RIM = 8
_WINDOW_TITLE = 40
# How much of a window's content shows the app's own surfaces, unveiled, for
# the window to count as drawn without its settling veil: a dialog fills most
# of itself with them, and under the veil not one of their pixels remains.
UNSHADED_WINDOW_SURFACE_SHARE = 0.2


def window_drawn_unshaded(frame: Path, geometry: dict) -> bool:
    """Whether `frame` shows the window at `geometry` without the settling
    veil a file dialog stands under until it takes input, judged by the
    app's own surfaces showing in their exact colours inside its rim."""
    width, height, pixels = ppm_image(frame)
    x, y = int(geometry["x"]), int(geometry["y"])
    left = max(0, min(x + _WINDOW_RIM, width))
    right = max(left, min(x + int(geometry["width"]) - _WINDOW_RIM, width))
    top = max(0, min(y + _WINDOW_TITLE, height))
    bottom = max(top, min(y + int(geometry["height"]) - _WINDOW_RIM, height))
    area = (right - left) * (bottom - top)
    if area <= 0:
        return False
    surfaces = 0
    for row in range(top, bottom):
        line = pixels[(row * width + left) * 3 : (row * width + right) * 3]
        for at in range(0, len(line), 3):
            if tuple(line[at : at + 3]) in APP_SURFACE_COLORS:
                surfaces += 1
    return surfaces >= area * UNSHADED_WINDOW_SURFACE_SHARE


def await_window_drawn_unshaded(
    guest: Guest,
    window: int,
    name: str,
    *,
    settles: bool = False,
    deadline_seconds: float = ACTION_OUTCOME_TIMEOUT,
) -> Path:
    """Wait until `window` is unshaded (file dialogs ignore input until then). When `settles=True`
    (regaining focus), requires seeing a shaded frame first so a pre-settle frame is not mistaken
    for settle completion.
    """
    seen_shaded = not settles

    def unshaded(frame: Path) -> bool:
        nonlocal seen_shaded
        observed = next(
            (
                item
                for item in guest.observe_desktop().get("windows", [])
                if str(item.get("id", "")).lstrip("-").isdigit() and int(item["id"]) == window
            ),
            None,
        )
        if observed is None or not observed.get("shown"):
            return False
        if not window_drawn_unshaded(frame, observed["geometry"]):
            seen_shaded = True
            return False
        return seen_shaded

    return settle_frame(guest, name, unshaded, deadline_seconds=deadline_seconds)


def await_dialog_settled_after_pick(
    guest: Guest,
    window: int,
    name: str,
    *,
    deadline_seconds: float = ACTION_OUTCOME_TIMEOUT,
) -> Path:
    """Wait for a file dialog to take input after a point pick: ignores frames while the picker
    caption is still visible, because focus-return and settling arm only on the first frame without
    the caption.
    """
    picker_gone = False

    def settled(frame: Path) -> bool:
        nonlocal picker_gone
        if not picker_gone:
            if widget_picker_caption(frame) is not None:
                return False
            picker_gone = True
        observed = next(
            (
                item
                for item in guest.observe_desktop().get("windows", [])
                if str(item.get("id", "")).lstrip("-").isdigit() and int(item["id"]) == window
            ),
            None,
        )
        if observed is None or not observed.get("shown"):
            return False
        return window_drawn_unshaded(frame, observed["geometry"])

    return settle_frame(guest, name, settled, deadline_seconds=deadline_seconds,
                        first_interval=0.05)


def settle_frame_or_evidence(
    guest: Guest,
    name: str,
    shows_update: Callable[[Path], bool],
    interval: float = 0.5,
    deadline_seconds: float = ACTION_OUTCOME_TIMEOUT,
    device: str | None = None,
) -> Path:
    """Like `settle_frame`, but catches `ConditionExpired` and returns the last frame so the
    caller's `require` can report domain-specific claim, repair, and evidence instead of a generic
    timeout.
    """
    from .causal_wait import ConditionExpired
    try:
        return settle_frame(guest, name, shows_update, interval, deadline_seconds, device)
    except ConditionExpired as expired:
        last = expired.last
        if isinstance(last, Path):
            return last
        raise


def settle_caret(
    guest: Guest,
    name: str,
    rows: tuple[int, int] | None = None,
    interval: float = 0.2,
    deadline_seconds: float = MUTATOR_CARET_SETTLE_SECONDS,
    locate_caret: Callable[
        [Path, tuple[int, int] | None], tuple[int, int, int, int] | None
    ]
    | None = None,
    accepts: Callable[[tuple[int, int, int, int]], bool] | None = None,
) -> tuple[Path, tuple[int, int, int, int] | None]:
    """Wait for the caret to match `accepts` and hold column across two sightings (ignoring
    blink-off frames). Keys apply one redraw at a time; `accepts` prevents pre-input stable frames
    from passing early.
    """
    previous = None
    index = 0
    frame = guest.work / f"{name}-0.ppm"
    locator = locate_caret or caret_bounds
    with bounded_wait(MarginKind.CARET, deadline_seconds) as margin:
        while True:
            frame = guest.work / f"{name}-{index}.ppm"
            guest.hmp(f"screendump {frame}")
            index += 1
            caret = locator(frame, rows)
            accepted = caret is not None and (accepts is None or accepts(caret))
            if accepted:
                if previous and caret[0] == previous[0]:
                    margin.matched = True
                    return frame, caret
                previous = caret
            # Clamp sleep to `remaining` so the final sample before the deadline still runs instead
            # of oversleeping the budget on a loaded host.
            remaining = margin.remaining
            if remaining <= 0:
                return frame, None
            time.sleep(min(interval, remaining))


def settle_message_field(
    guest: Guest,
    name: str,
    rows: tuple[int, int],
    column: int,
    deadline_seconds: float = MUTATOR_CARET_SETTLE_SECONDS,
) -> tuple[Path, tuple[int, int, int, int] | None]:
    """Wait until caret reaches `column` (returning last frame/caret on timeout for caller's
    `require`). Needed when a final key leaves the caret stationary (e.g. cancelled history walk),
    where `settle_caret` cannot distinguish pre-input from applied.
    """
    frame = guest.work / f"{name}-0.ppm"
    seen = None
    index = 0
    with bounded_wait(MarginKind.CARET, deadline_seconds) as margin:
        while True:
            frame = guest.work / f"{name}-{index}.ppm"
            guest.hmp(f"screendump {frame}")
            index += 1
            caret = caret_bounds(frame, rows=rows)
            if caret is not None:
                seen = caret
                if abs(caret[0] - column) <= 1:
                    margin.matched = True
                    return frame, caret
            remaining = margin.remaining
            if remaining <= 0:
                return frame, seen
            time.sleep(min(0.2, remaining))


def settle_caret_departure(
    guest: Guest,
    name: str,
    rows: tuple[int, int] | None,
    column: int,
    deadline_seconds: float = MUTATOR_CARET_SETTLE_SECONDS,
    locate_caret: Callable[
        [Path, tuple[int, int] | None], tuple[int, int, int, int] | None
    ]
    | None = None,
) -> tuple[Path, tuple[int, int, int, int] | None]:
    """Wait until caret leaves `column` (returning last frame/caret on timeout for caller's
    `require`). Unchanged frames happen while Mutator drains earlier queued keys under load; first
    departure orders the action without guessing delays.
    """
    frame = guest.work / f"{name}-0.ppm"
    seen = None
    index = 0
    locator = locate_caret or caret_bounds
    with bounded_wait(MarginKind.CARET, deadline_seconds) as margin:
        while True:
            frame = guest.work / f"{name}-{index}.ppm"
            guest.hmp(f"screendump {frame}")
            index += 1
            caret = locator(frame, rows)
            if caret is not None:
                seen = caret
                if abs(caret[0] - column) > 1:
                    margin.matched = True
                    return frame, caret
            remaining = margin.remaining
            if remaining <= 0:
                return frame, seen
            time.sleep(min(0.2, remaining))


def band_probe(rectangle: tuple[int, int, int, int], side: str) -> tuple[int, int]:
    x, y, width, height = rectangle
    return {
        "above": (x + width // 2, y - 1),
        "below": (x + width // 2, y + height),
        "left": (x - 1, y + height // 2),
        "right": (x + width, y + height // 2),
    }[side]


def wears_border_bands(
    path: Path, rectangle: tuple[int, int, int, int], sides: tuple[str, ...]
) -> bool:
    width, height, pixels = ppm_image(path)
    for side in sides:
        x, y = band_probe(rectangle, side)
        if not (0 <= x < width and 0 <= y < height):
            return False
        if not wears_color(ppm_pixel(pixels, width, x, y), FOCUS_BORDER_COLOR):
            return False
    return True
