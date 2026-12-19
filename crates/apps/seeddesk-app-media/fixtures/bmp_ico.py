#!/usr/bin/env python3
"""Writes deterministic BMP and ICO fixtures via Pillow (external encoder) and prints 64-bit FNV-1a
hashes for src/picture/{bmp,ico}.rs tests. Pillow covers uncompressed 1/8/24/32-bit BMP and PNG/BMP
ICO; other reader formats are built by hand in tests.
"""

from __future__ import annotations

import io
import struct
from pathlib import Path

from PIL import Image
from PIL.IcoImagePlugin import IcoFile

HERE = Path(__file__).resolve().parent




def colour(x: int, y: int) -> tuple[int, int, int]:
    return ((x * 17 + y * 3) & 0xFF, (y * 31 + x * 5) & 0xFF, (x * y * 7 + 64) & 0xFF)


def alpha(x: int, y: int) -> int:
    return (x * 23 + y * 41) & 0xFF


def grey(x: int, y: int) -> int:
    return (x * 13 + y * 29) & 0xFF


def lit(x: int, y: int) -> bool:
    return (x + 2 * y) % 3 == 0


PALETTE = [(255, 0, 0), (0, 160, 0), (0, 0, 255), (255, 255, 0), (0, 255, 255), (40, 40, 40)]


def index(x: int, y: int) -> int:
    return (x + 2 * y) % len(PALETTE)


def masked(x: int, y: int) -> bool:
    """Where the AND mask written into the masked icon makes it transparent."""
    return (x * 3 + y) % 5 == 0




def drawn(mode: str, width: int, height: int) -> Image.Image:
    if mode == "P":
        picture = Image.new("P", (width, height))
        picture.putpalette([channel for entry in PALETTE for channel in entry])
    else:
        picture = Image.new(mode, (width, height))
    for y in range(height):
        for x in range(width):
            if mode == "RGB":
                value = colour(x, y)
            elif mode == "RGBA":
                value = colour(x, y) + (alpha(x, y),)
            elif mode == "L":
                value = grey(x, y)
            elif mode == "1":
                value = 255 if lit(x, y) else 0
            else:
                value = index(x, y)
            picture.putpixel((x, y), value)
    return picture


def argb(picture: Image.Image) -> list[int]:
    """Every pixel as `0xAARRGGBB`, row by row from the top left, the way a
    `Picture` holds them."""
    rgba = picture.convert("RGBA")
    width, height = rgba.size
    pixels = []
    for y in range(height):
        for x in range(width):
            red, green, blue, opacity = rgba.getpixel((x, y))
            pixels.append((opacity << 24) | (red << 16) | (green << 8) | blue)
    return pixels


def fnv(pixels: list[int]) -> int:
    value = 0xCBF29CE484222325
    for pixel in pixels:
        for byte in pixel.to_bytes(4, "big"):
            value ^= byte
            value = (value * 0x100000001B3) & 0xFFFFFFFFFFFFFFFF
    return value


def expected(mode: str, width: int, height: int, mask: bool = False) -> list[int]:
    pixels = []
    for y in range(height):
        for x in range(width):
            if mode == "RGB":
                red, green, blue = colour(x, y)
                opacity = 255
            elif mode == "RGBA":
                (red, green, blue), opacity = colour(x, y), alpha(x, y)
            elif mode == "RGBA-as-BMP":
                # A plain bitmap's fourth byte is not alpha.
                (red, green, blue), opacity = colour(x, y), 255
            elif mode == "L":
                red = green = blue = grey(x, y)
                opacity = 255
            elif mode == "1":
                red = green = blue = 255 if lit(x, y) else 0
                opacity = 255
            else:
                (red, green, blue), opacity = PALETTE[index(x, y)], 255
            if mask and masked(x, y):
                opacity = 0
            pixels.append((opacity << 24) | (red << 16) | (green << 8) | blue)
    return pixels


def report(name: str, pixels: list[int], width: int, height: int) -> None:
    size = (HERE / name).stat().st_size
    print(f"{name}: {width}x{height}, {size} bytes, fnv 0x{fnv(pixels):016x}")




def write_bmp(name: str, mode: str, width: int, height: int, wanted: str) -> None:
    drawn(mode, width, height).save(HERE / name, "BMP")
    with Image.open(HERE / name) as read:
        pixels = argb(read)
    assert pixels == expected(wanted, width, height), name
    report(name, pixels, width, height)




def patch_masks(data: bytearray) -> None:
    """Sets <32-bit bitmap entry AND masks to masked(); Pillow writes all-clear masks, which would
    not exercise whether a reader applies one.
    """
    count = struct.unpack_from("<H", data, 4)[0]
    for entry in range(count):
        at = 6 + 16 * entry
        bits, length, offset = struct.unpack_from("<HII", data, at + 6)
        if bits == 32 or data[offset : offset + 8] == b"\x89PNG\r\n\x1a\n":
            continue
        width, doubled = struct.unpack_from("<ii", data, offset + 4)
        height = doubled // 2
        row = (width + 31) // 32 * 4
        start = offset + length - row * height
        for stored in range(height):
            y = height - 1 - stored
            line = bytearray(row)
            for x in range(width):
                if masked(x, y):
                    line[x // 8] |= 0x80 >> (x % 8)
            data[start + stored * row : start + (stored + 1) * row] = line


def write_ico(name: str, frames: list[tuple[str, int]], bitmap: bool, mask: bool) -> None:
    """One frame per (mode, side) so no entry is resampled. Pillow 10.2 writes unpadded AND-mask
    rows sized from the last frame, so only 32x32 bitmap entries are well-formed; odd widths are
    hand-built in Rust tests.
    """
    pictures = [drawn(mode, side, side) for mode, side in frames]
    # Pillow saves the last frame and appends the others.
    saved = pictures[-1]
    buffer = io.BytesIO()
    saved.save(
        buffer,
        "ICO",
        sizes=sorted({(side, side) for _, side in frames}),
        append_images=pictures[:-1],
        **({"bitmap_format": "bmp"} if bitmap else {}),
    )
    data = bytearray(buffer.getvalue())
    if mask:
        patch_masks(data)
    (HERE / name).write_bytes(bytes(data))  # atomic-write: exempt a generator run by hand; nothing reads its output while it runs
    # The entry a reader chooses: the deepest, then the largest.
    mode, side = max(frames, key=lambda frame: (DEPTH[frame[0]], frame[1]))
    with open(HERE / name, "rb") as file:
        icon = IcoFile(file)
        assert sorted(icon.sizes()) == sorted({(s, s) for _, s in frames}), name
        pixels = argb(icon.getimage((side, side), DEPTH[mode]))
    assert pixels == expected(mode, side, side, mask and DEPTH[mode] < 32), name
    report(name, pixels, side, side)


DEPTH = {"1": 1, "P": 8, "L": 8, "RGB": 24, "RGBA": 32}


def main() -> None:
    write_bmp("bmp-1bit-13x7.bmp", "1", 13, 7, "1")
    write_bmp("bmp-8bit-grey-13x7.bmp", "L", 13, 7, "L")
    write_bmp("bmp-8bit-palette-13x7.bmp", "P", 13, 7, "P")
    write_bmp("bmp-24bit-13x7.bmp", "RGB", 13, 7, "RGB")
    write_bmp("bmp-32bit-13x7.bmp", "RGBA", 13, 7, "RGBA-as-BMP")

    write_ico(
        "ico-png-16-32-48.ico",
        [("RGBA", 16), ("RGBA", 32), ("RGBA", 48)],
        bitmap=False,
        mask=False,
    )
    write_ico("ico-bmp-24bit-masked.ico", [("RGB", 32)], bitmap=True, mask=True)
    write_ico(
        "ico-bmp-24-and-32bit.ico", [("RGB", 32), ("RGBA", 32)], bitmap=True, mask=True
    )
    write_ico("ico-bmp-8bit-palette.ico", [("P", 32)], bitmap=True, mask=True)
    write_ico("ico-bmp-1bit.ico", [("1", 32)], bitmap=True, mask=False)

if __name__ == "__main__":
    main()
