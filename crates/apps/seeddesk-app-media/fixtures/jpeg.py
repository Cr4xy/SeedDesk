#!/usr/bin/env python3
"""Writes arithmetic JPEG fixtures for src/picture/jpeg.rs (jpeg-art-*.jpg are pre-existing
read-only inputs) and prints size, RGB 64-bit FNV-1a, 8x8 block averages, and 1/2, 1/4, 1/8
libjpeg-scaled hashes. CMYK readings scale each colour channel by remaining black to match
SeedDesk's reader.
"""

from pathlib import Path

from PIL import Image


DIRECTORY = Path(__file__).resolve().parent


def gradient(width, height):
    picture = Image.new("RGB", (width, height))
    picture.putdata([(20 + 200 * x // (width - 1), 30 + 190 * y // (height - 1),
                      40 + 150 * (x + y) // (width + height - 2))
                     for y in range(height) for x in range(width)])
    return picture


def pattern(width, height):
    """Rings, stripes and hard-edged squares: something every part of a
    decoder has to get right to reproduce."""
    picture = Image.new("RGB", (width, height))
    pixels = []
    for y in range(height):
        for x in range(width):
            ring = ((x - width // 3) ** 2 + (y - height // 2) ** 2) // 40 % 2
            stripe = (x // 5) % 2
            square = x > width * 2 // 3 and y < height // 2
            pixels.append((230 if square else 40 + 180 * ring,
                           200 * stripe if not square else 30,
                           (x * 255 // width + y * 3) % 256))
    picture.putdata(pixels)
    return picture


def write():
    gradient(132, 196).save(DIRECTORY / "jpeg-gradient-420.jpg", quality=91, subsampling=2,
                            progressive=False, optimize=False)
    gradient(132, 196).save(DIRECTORY / "jpeg-gradient-422.jpg", quality=91, subsampling=1)
    pattern(75, 53).save(DIRECTORY / "jpeg-pattern-progressive.jpg", quality=88, subsampling=2,
                         progressive=True, optimize=True)
    pattern(75, 53).save(DIRECTORY / "jpeg-pattern-progressive-restart.jpg", quality=88,
                         subsampling=2, progressive=True, restart_marker_blocks=2)
    pattern(37, 29).convert("L").save(DIRECTORY / "jpeg-grey-progressive.jpg", quality=90,
                                      progressive=True)
    inks = Image.new("CMYK", (24, 16))
    inks.putdata([(255 - r, 255 - g, 255 - b, x * 10) for (x, (r, g, b)) in
                  ((index % 24, pixel) for index, pixel in enumerate(pattern(24, 16).getdata()))])
    inks.save(DIRECTORY / "jpeg-cmyk.jpg", quality=95)
    pattern(24, 16).save(DIRECTORY / "jpeg-rgb.jpg", quality=95, keep_rgb=True, subsampling=0)
    pattern(1, 1).save(DIRECTORY / "jpeg-one-pixel.jpg", quality=90, subsampling=2)
    pattern(3, 17).save(DIRECTORY / "jpeg-narrow-420.jpg", quality=90, subsampling=2)


def reading(path, divisor=1):
    picture = Image.open(path)
    if divisor > 1:
        width, height = picture.size
        picture.draft(picture.mode, (max(1, width // divisor), max(1, height // divisor)))
        if picture.decoderconfig[:1] != (divisor,):
            return None
    picture.load()
    if picture.mode == "CMYK":
        def scaled(value, by):
            product = value * by + 128
            return (product + (product >> 8)) >> 8
        # Pillow undoes Adobe's inversion; SeedDesk reads the inverted inks.
        return [tuple(scaled(255 - ink, 255 - k) for ink in (c, m, y))
                for (c, m, y, k) in picture.getdata()], picture.size
    picture = picture.convert("RGB")
    return list(picture.getdata()), picture.size


def fnv(pixels):
    value = 0xcbf29ce484222325
    for pixel in pixels:
        for channel in pixel:
            value = ((value ^ channel) * 0x100000001b3) & 0xffffffffffffffff
    return value


def report(path):
    pixels, (width, height) = reading(path)
    print(f"{path.name}: {width} by {height}, FNV-1a 0x{fnv(pixels):016x}")
    cells = []
    for row in range(8):
        for column in range(8):
            covered = [pixels[y * width + x]
                       for y in range(row * height // 8, (row + 1) * height // 8)
                       for x in range(column * width // 8, (column + 1) * width // 8)]
            if covered:
                cells.append([sum(pixel[channel] for pixel in covered) // len(covered)
                              for channel in range(3)])
    print("    " + ", ".join(str(cell) for cell in cells))
    for divisor in (2, 4, 8):
        reduced = reading(path, divisor)
        if reduced is not None:
            pixels, (across, down) = reduced
            print(f"    1/{divisor}: {across} by {down}, FNV-1a 0x{fnv(pixels):016x}")


def main():
    write()
    for path in sorted(DIRECTORY.glob("jpeg-*.jpg")):
        report(path)


if __name__ == "__main__":
    main()
