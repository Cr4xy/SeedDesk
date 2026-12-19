"""Deterministic scanout fixtures shared by visual equivalence and CPU checks."""

from dataclasses import dataclass
from pathlib import Path

from vm_acceptance import visual_constants as colors
import atomic_file

#: The neutral desktop-like fill every fixture starts from.
FRAME_BACKGROUND = (55, 59, 73)


@dataclass
class Frame:
    width: int
    height: int
    background: tuple[int, int, int] = FRAME_BACKGROUND

    def __post_init__(self) -> None:
        self.pixels = bytearray(bytes(self.background) * self.width * self.height)

    def pixel(self, x: int, y: int, color: tuple[int, int, int]) -> None:
        if 0 <= x < self.width and 0 <= y < self.height:
            offset = (y * self.width + x) * 3
            self.pixels[offset : offset + 3] = bytes(color)

    def rectangle(self, left: int, top: int, width: int, height: int, color) -> None:
        for y in range(top, top + height):
            for x in range(left, left + width):
                self.pixel(x, y, color)

    def arrow(
        self,
        x: int,
        y: int,
        *,
        outline=colors.CURSOR_OUTLINE_COLOR,
        fill=colors.CURSOR_FILL_COLOR,
        base=colors.CURSOR_BOTTOM_ROW,
    ) -> None:
        for row in range(colors.CURSOR_TOP_ROW, base + 1):
            self.pixel(x - 1, y + row, outline)
            self.pixel(x + row + 1, y + row, outline)
            for column in range(row):
                self.pixel(x + column, y + row, fill)

    def write(self, path: Path) -> Path:
        atomic_file.write_bytes(path,
            f"P6\n{self.width} {self.height}\n255\n".encode("ascii") + self.pixels
        )
        return path


def representative_frames(
    directory: Path, sizes=((800, 600), (1600, 900))
) -> list[Path]:
    paths = []
    for width, height in sizes:
        frame = Frame(width, height)
        # Deterministic short glyph-like runs, including near-outline pixels.
        for y in range(30, height - 80, 25):
            for x in range(50, width - 80, 41):
                frame.rectangle(x, y, 7, 2, (242, 241, 242))
                frame.rectangle(x, y + 2, 2, 5, (226, 228, 236))
        for y in (35, 51, 67):
            frame.rectangle(12, y, 5, 5, colors.MUTATOR_CARET_COLOR)
        for state in ("visible", "hidden", "ambiguous"):
            sample = Frame(width, height)
            sample.pixels[:] = frame.pixels
            if state != "hidden":
                sample.rectangle(width - 150, height - 65, 2, 24, (154, 119, 254))
            if state == "ambiguous":
                sample.rectangle(75, height - 65, 2, 24, colors.MUTATOR_CARET_COLOR)
            sample.arrow(width - 90, height - 120)
            paths.append(sample.write(directory / f"{width}x{height}-{state}.ppm"))
    # Dense masks and absent shapes are deliberately included: the rare-color
    # shortcut must also behave correctly when the color is not rare at all.
    for name, color in (("dense-accent", colors.MUTATOR_CARET_COLOR),
                        ("dense-outline", colors.CURSOR_OUTLINE_COLOR),
                        ("dense-fill", colors.CURSOR_FILL_COLOR)):
        paths.append(Frame(160, 120, color).write(directory / f"{name}.ppm"))
    return paths
