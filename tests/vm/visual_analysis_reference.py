"""
Independent reference pixel scanners for differential tests and the local diagnostic benchmark;
keep separate from the optimized implementation.
"""

from pathlib import Path

from vm_acceptance.visual_constants import (
    CURSOR_TOP_ROW, CURSOR_BOTTOM_ROW, CURSOR_OUTLINE_COLOR, CURSOR_FILL_COLOR,
)

def ppm_image(path: Path) -> tuple[int, int, bytes]:
    data = path.read_bytes()
    header, pixels = data.split(b"\n255\n", 1)
    width, height = (int(value) for value in header.splitlines()[-1].split())
    return width, height, pixels


def cursor_tip(path: Path, area: tuple[int, int, int, int]) -> tuple[int, int] | None:
    """
    Finds the pointer hotspot in `area`, or None. Matches the two-color widening cursor geometry
    (avoiding glyph/window false positives and light/dark hiding) and lifts by `CURSOR_TOP_ROW`.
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

    red, green, blue = CURSOR_OUTLINE_COLOR
    left, top, right, bottom = area
    for y in range(max(top, 0), min(bottom, height - 1) + 1):
        # Scans from `max(left, 1)` keying on the outline column at `x - 1` (rarest pixel in row 0);
        # a cursor whose outline column is off the left edge lacks complete shape rows anyway.
        for x in range(max(left, 1), min(right, width - 1) + 1):
            offset = (y * width + x - 1) * 3
            if (
                abs(pixels[offset] - red) <= 2
                and abs(pixels[offset + 1] - green) <= 2
                and abs(pixels[offset + 2] - blue) <= 2
                and is_cursor(x, y)
            ):
                return x, y - CURSOR_TOP_ROW
    return None


def solid_component_bounds(
    path: Path,
    color: tuple[int, int, int],
    component_width: int,
    component_height: int,
    rows: tuple[int, int] | None = None,
) -> tuple[int, int, int, int] | None:
    """One unambiguous solid component of the declared color and dimensions."""

    width, height, pixels = ppm_image(path)
    first_row, last_row = rows if rows else (0, height - 1)
    matching: set[tuple[int, int]] = set()
    for y in range(max(first_row, 0), min(last_row, height - 1) + 1):
        for x in range(width):
            offset = (y * width + x) * 3
            if all(
                abs(actual - expected) <= 1
                for actual, expected in zip(pixels[offset : offset + 3], color)
            ):
                matching.add((x, y))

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


def ppm_color_count(path: Path, color: tuple[int, int, int], tolerance: int = 0) -> int:
    data = path.read_bytes()
    _, pixels = data.split(b"\n255\n", 1)
    return sum(
        all(abs(actual - expected) <= tolerance for actual, expected in zip(pixels[offset : offset + 3], color))
        for offset in range(0, len(pixels), 3)
    )
