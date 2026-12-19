from .visual import ppm_image
from .visual_constants import (
    MENU_BAR_HEIGHT, BAR_CLOCK_BOX_WIDTH, BAR_CLOCK_TEXT_MIN_CHANNEL,
    SHELL_TEXT_COLOR,
)


def bar_clock_glyph_signature(path) -> bytes:
    """One bit per clock-box pixel matching neutral glyph coverage (with blended edges) via the
    clock-presence witness thresholds, excluding the brighter cursor. Comparing coverage instead of
    raw RGB ignores bar tint and background changes.
    """
    width, height, pixels = ppm_image(path)
    signature = bytearray()
    for y in range(max(height - MENU_BAR_HEIGHT, 0), height):
        for x in range(max(width - BAR_CLOCK_BOX_WIDTH, 0), width):
            offset = (y * width + x) * 3
            color = pixels[offset:offset + 3]
            signature.append(int(max(color) - min(color) <= 2
                and min(color) >= BAR_CLOCK_TEXT_MIN_CHANNEL
                and max(color) <= SHELL_TEXT_COLOR[0] + 2))
    return bytes(signature)
