"""Shared by the runner and public portal client to render a random token as opaque terminal-cell
backgrounds, proving a capture came after an action (unlike consumer timestamps or stale queued
buffers).
"""
from __future__ import annotations

from dataclasses import dataclass
import shlex


@dataclass(frozen=True)
class CaptureMarker:
    token: str

    def __post_init__(self):
        if (type(self.token) is not str or len(self.token) != 32
                or any(character not in "0123456789abcdef" for character in self.token)):
            raise ValueError("capture marker requires its fresh 128-bit token")

    @property
    def colors(self):
        return ((3, 71, 139, 255),
                *((value, 255 - value, 32 + index * 13, 255)
                  for index, value in enumerate(bytes.fromhex(self.token))),
                (241, 187, 5, 255))

    def terminal_command(self):
        row = "".join(f"\033[48;2;{r};{g};{b}m  " for r, g, b, _ in self.colors)
        # Reset both attributes and background; three full rows leave a solid
        # barcode despite the caret or a glyph in an adjacent prompt row.
        return "printf %s " + shlex.quote("\033[0m\n" + (row + "\033[0m\n") * 3)

    def matches_rgba(self, pixels: bytes, width: int, height: int) -> bool:
        if (type(width) is not int or type(height) is not int or width <= 0 or height <= 0
                or width * height > 32 * 1024 * 1024 or len(pixels) != width * height * 4):
            raise ValueError("marker inspection requires one complete tightly packed RGBA sample")
        colors = tuple(bytes(color) for color in self.colors)
        first, stride = colors[0], width * 4
        position = 0
        while True:
            position = pixels.find(first, position)
            if position < 0:
                return False
            if position % 4 == 0:
                x = (position % stride) // 4
                end = position + 4
                # All swatches occupy the same two terminal cells. Reject
                # partial runs, row wrap and even a single damaged swatch.
                while end < min(position + 512, position - position % stride + stride) \
                        and pixels[end:end + 4] == first:
                    end += 4
                run = (end - position) // 4
                if (run >= 2 and x + len(colors) * run <= width
                        and (x == 0 or pixels[position - 4:position] != first)):
                    expected = b"".join(color * run for color in colors)
                    # Two adjacent complete rows exclude isolated colors or
                    # one-pixel accidental patterns in unrelated application UI.
                    if (pixels[position:position + len(expected)] == expected
                            and pixels[position + stride:position + stride + len(expected)] == expected):
                        return True
            position += 4 if position % 4 == 0 else 1


class MarkerScanner:

    def __init__(self):
        self.marker = None
        self.pending = False
        self.seen = set()

    def arm(self, token):
        marker = CaptureMarker(token)
        if self.marker == marker:
            return False
        if self.pending:
            raise RuntimeError("a new marker would abandon an unobserved capture")
        if token in self.seen or len(self.seen) >= 64:
            raise ValueError("capture markers must be fresh and bounded")
        self.marker, self.pending = marker, True
        self.seen.add(token)
        return True

    def inspect(self, pixels, width, height):
        if self.pending and self.marker.matches_rgba(pixels, width, height):
            self.pending = False
            return self.marker.token
        return None
