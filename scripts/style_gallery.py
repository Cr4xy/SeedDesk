#!/usr/bin/env python3
"""Render real headless painter fixtures and compare their exact PNG pixels.

Every run also writes the review pictures a person is sent: a fixed set of
key surfaces (`style_gallery_review.json`) cropped at full size and labelled,
and, with `--against`, the same surfaces beside an earlier revision's. The
`repositories` area pictures the apps of the asset repositories the trusted
host names to the run, each through its own `style_gallery` tests.

This is a diagnostic. Cargo's ordinary test runner owns every fixture run;
this program writes no proof or acceptance records. Before a repository
fleet run it reads first-build evidence to warn about clones needing a newer
SeedDesk, using the same compatibility check as gate-info.
"""
from __future__ import annotations

import argparse
from collections import Counter
from contextlib import contextmanager
from dataclasses import dataclass, field
import fnmatch
import hashlib
import html
import json
import os
from pathlib import Path
import re
import shutil
import struct
import subprocess
import sys
import tempfile
import time
import tomllib
import zlib

import app_location
import atomic_file
from process_scope import command_main
import repository_compatibility

ROOT = Path(__file__).resolve().parent.parent
# fixture-dependency: scripts/style_gallery_fixtures.json
# fixture-dependency: scripts/style_gallery_content.json
# fixture-dependency: scripts/style_gallery_review.json
# fixture-dependency: crates/seeddesk-appearance/themes/original.json
# The area holding the apps of the asset repositories the trusted host names to
# this run; SeedDesk's tree names none of them.
REPOSITORIES = "repositories"
AREAS = ("shell", "widgets", "apps", "mutator", REPOSITORIES)
# The surfaces of the review pictures a person is sent, with their crops.
REVIEW = Path("scripts/style_gallery_review.json")
PIXEL_LIMIT = 32 * 1024 * 1024
THEMES = Path("crates/seeddesk-appearance/themes")
# The generated theme that gives every colour role a colour Original never
# draws (`seeddesk_ui::appearance::theme::probe`). It is never shipped.
PROBE = "probe"
# The file every picture directory carries to name the theme its pictures
# are drawn under; the fixtures read it through `probe::style_gallery`.
SELECTION = "style-gallery-theme"
# File holding a draft theme byte-for-byte for fixtures (`probe::STYLE_GALLERY_DRAFT`), and the
# failure prefix when unrenderable (`probe::DRAFT_REFUSED`).
DRAFT = "style-gallery-theme.json"
DRAFT_REFUSED = "The style gallery's draft theme cannot be drawn:"
# The file beside it listing the profiles the fixtures draw, when a run
# wants only some (`probe::STYLE_GALLERY_PROFILES`), and how a picture's
# name says its profile.
PROFILES = "style-gallery-profiles"
# The file beside it listing the only pictures a fixture keeps, which the
# shell's fixture reads (`probe::STYLE_GALLERY_PICTURES`), since composing a
# whole screen is most of each of its pictures' cost.
PICTURES = "style-gallery-pictures"
PROFILE = re.compile(r"-(text-[0-9]+(?:-contrast)?)(?:[-.]|$)")
# What a theme name may be (`theme::is_file_name`).
THEME_NAME = re.compile(r"[a-z][a-z0-9-]{0,63}")
# Fixture lines that select the theme, which a baseline checkout predating
# themes cannot compile; a baseline draws Original without them.
THEME_SELECTION_MARKER = "// style-gallery: theme"
# A picture shows an Original-only colour once this many of its pixels are
# exactly that colour: fewer are the antialiased edge where two probe
# colours happen to blend into one.
ORIGINAL_COLOUR_PIXELS = 24
# Sidecar holding the pixel-exact TrustedSurface mask for a gallery picture,
# written whenever any pixel of that picture was drawn under TrustedSurface
# (`seeddesk_appearance::appearance::theme::probe::encode_trusted_mask`).
TRUSTED_MASK_SUFFIX = ".trusted-mask"
TRUSTED_MASK_MAGIC = b"SDTM\x01\x00\x00\x00"


def shipped_theme_path(name: str, root: Path = ROOT) -> Path | None:
    if not (name.replace("-", "").isalnum() and name[:1].isalpha()) or name in {"tjm", "order"}:
        return None
    flat = root / THEMES / f"{name}.json"
    if flat.is_file():
        return flat
    packaged = root / THEMES / name / "theme.json"
    if packaged.is_file():
        return packaged
    return None


def shipped_theme_names(root: Path = ROOT) -> list[str]:
    themes_dir = root / THEMES
    if not themes_dir.is_dir():
        return []
    names: set[str] = set()
    for entry in themes_dir.iterdir():
        if entry.name.startswith("."):
            continue
        if entry.is_dir() and (entry / "theme.json").is_file():
            names.add(entry.name)
        elif entry.is_file() and entry.suffix == ".json" and entry.stem not in {"tjm", "order"}:
            names.add(entry.stem)
    return sorted(names)


def select_theme(name: str, root: Path = ROOT) -> str:
    name = name.lower()
    if name == PROBE or shipped_theme_path(name, root) is not None:
        return name
    shipped = shipped_theme_names(root)
    raise ValueError(f"Unknown theme {name!r}; this revision provides {', '.join(shipped + [PROBE])}")


@dataclass(frozen=True)
class Choice:
    """Theme choice for gallery rendering: `name` for fixtures, human `label` for review headings,
    and raw `draft` theme bytes when not built-in.
    """
    name: str
    label: str
    draft: bytes | None = None


def chosen(name: str, root: Path = ROOT) -> Choice:
    """A theme the checkout provides (`select_theme`), with its label: a
    shipped file's own, and the probe's as `probe::theme` names it."""
    name = select_theme(name, root)
    if name == PROBE:
        return Choice(name, "Probe")
    theme_path = shipped_theme_path(name, root)
    try:
        label = json.loads(theme_path.read_text()).get("label") if theme_path is not None else None
    except (OSError, ValueError, AttributeError):
        label = None
    return Choice(name, label if isinstance(label, str) and label.strip() else name)


def drafted(path: Path) -> Choice:
    """Load an uncompiled draft theme file for runtime fixture validation; reads only name and
    label, rejecting reserved generated theme names.
    """
    try:
        written = path.read_bytes()
    except OSError as error:
        raise ValueError(f"The draft theme {path} could not be read: {error.strerror or error}") from None
    try:
        theme = json.loads(written)
    except ValueError as error:
        raise ValueError(f"The draft theme {path} is not JSON: {error}") from None
    name = theme.get("name") if isinstance(theme, dict) else None
    label = theme.get("label") if isinstance(theme, dict) else None
    if not isinstance(name, str) or not THEME_NAME.fullmatch(name):
        raise ValueError(f"The draft theme {path} needs a name of lowercase letters, digits and dashes.")
    if name == PROBE:
        raise ValueError(f"The draft theme {path} is called {name!r}, a name the gallery keeps for the theme it generates.")
    if not isinstance(label, str) or not label.strip():
        raise ValueError(f"The draft theme {path} needs a label to show.")
    return Choice(name, label, written)


def repository_choice(reference: str, candidates: Path) -> Choice:
    """Draw one explicit candidate theme without reading host configuration."""
    import theme_assets
    document = json.loads(theme_assets.read_bounded(candidates, theme_assets.MAX_CATALOGUE_BYTES))
    entries = document.get("themes") if isinstance(document, dict) else None
    if not isinstance(document, dict) or document.get("schema") != 1 or not isinstance(entries, list) or len(entries) > theme_assets.MAX_THEMES or not all(isinstance(entry, dict) for entry in entries):
        raise ValueError("The candidate theme catalogue is invalid or exceeds its bounds.")
    selected = [entry for entry in entries if f"repository:{entry.get('repository')}:{entry.get('id')}" == reference]
    if len(selected) != 1:
        raise ValueError("The requested repository theme is absent or repeated in the candidate catalogue.")
    entry = selected[0]
    theme = entry.get("theme")
    if not isinstance(theme, dict) or theme.get("name") != entry.get("id") or not theme_assets.THEME_ID.fullmatch(theme["name"]):
        raise ValueError("The candidate theme has an invalid source name.")
    written = json.dumps(theme).encode()
    if len(written) > theme_assets.MAX_THEME_BYTES:
        raise ValueError("The candidate theme exceeds its source size bound.")
    # Source drafts retain the local name; the output directory is qualified
    # separately so two repositories' equal local names cannot overwrite it.
    return Choice(theme["name"], f"{theme.get('label', theme['name'])} ({entry['repository']})", written)


NONZERO = re.compile(rb"[^\x00]")
SEVEN_BITS, HIGH_BITS = {}, {}


def bytewise_sum(first, second):
    """Two equally long byte strings added byte by byte, each sum modulo
    256, in a handful of whole-row integer operations."""
    width = len(first)
    if width not in SEVEN_BITS:
        SEVEN_BITS[width] = int.from_bytes(b"\x7f" * width, "little")
        HIGH_BITS[width] = int.from_bytes(b"\x80" * width, "little")
    low, high = SEVEN_BITS[width], HIGH_BITS[width]
    a, b = int.from_bytes(first, "little"), int.from_bytes(second, "little")
    return (((a & low) + (b & low)) ^ ((a ^ b) & high)).to_bytes(width, "little")


def zero_run_end(data, start, end):
    found = NONZERO.search(data, start, end)
    return found.start() if found else end


def unfiltered(kind, raw, above, channels):
    """Undo PNG scanline filter `kind` using whole-row Up sums and bulk-copying zero-residual
    Sub/Paeth runs when left/above pixels match.
    """
    if kind == 0:
        return raw
    if kind == 2:
        return bytewise_sum(raw, above)
    width = len(raw)
    row = bytearray(width)
    if kind == 4:
        moves = (int.from_bytes(above, "little") ^ int.from_bytes(bytes(channels) + above[:-channels], "little")).to_bytes(width, "little")
    x = 0
    while x < width:
        residual = raw[x]
        if residual == 0 and x >= channels:
            if kind == 4 and row[x - channels:x] == above[x - channels:x]:
                end = zero_run_end(raw, x, width)
                row[x:end] = above[x:end]
                x = end
                continue
            if kind == 1 or (kind == 4 and moves[x] == 0):
                end = zero_run_end(raw, x, width)
                if kind == 4:
                    end = zero_run_end(moves, x, end)
                pixel = bytes(row[x - channels:x])
                row[x:end] = (pixel * ((end - x) // channels + 1))[:end - x]
                x = end
                continue
        left = row[x - channels] if x >= channels else 0
        if kind == 1:
            row[x] = (residual + left) & 255
        elif kind == 3:
            row[x] = (residual + (left + above[x]) // 2) & 255
        else:
            up, corner = above[x], above[x - channels] if x >= channels else 0
            to_left, to_up, to_corner = abs(up - corner), abs(left - corner), abs(left + up - 2 * corner)
            row[x] = (residual + (left if to_left <= to_up and to_left <= to_corner else up if to_up <= to_corner else corner)) & 255
        x += 1
    return row


@dataclass
class Image:
    width: int
    height: int
    pixels: bytes | bytearray

    @classmethod
    def blank(cls, width, height):
        if width <= 0 or height <= 0 or width * height > PIXEL_LIMIT:
            raise ValueError("gallery image exceeds the pixel bound")
        return cls(width, height, bytes([24, 26, 30, 255]) * width * height)

    def write(self, path):
        def chunk(kind, payload):
            return struct.pack(">I", len(payload)) + kind + payload + struct.pack(">I", zlib.crc32(kind + payload))
        rows = b"".join(b"\0" + self.pixels[y * self.width * 4:(y + 1) * self.width * 4] for y in range(self.height))
        atomic_file.write_bytes(path, b"\x89PNG\r\n\x1a\n" + chunk(b"IHDR", struct.pack(">IIBBBBB", self.width, self.height, 8, 6, 0, 0, 0)) + chunk(b"IDAT", zlib.compress(rows)) + chunk(b"IEND", b""))

    @classmethod
    def read(cls, path):
        data = path.read_bytes()
        if not data.startswith(b"\x89PNG\r\n\x1a\n"):
            raise ValueError(f"{path}: not a PNG")
        pos, width, height, channels = 8, 0, 0, 0
        compressed = bytearray()
        while pos < len(data):
            if pos + 12 > len(data):
                raise ValueError("truncated PNG")
            length = int.from_bytes(data[pos:pos + 4], "big")
            kind = data[pos + 4:pos + 8]
            end = pos + 12 + length
            payload = data[pos + 8:end - 4]
            if end > len(data) or zlib.crc32(kind + payload) != int.from_bytes(data[end - 4:end], "big"):
                raise ValueError("invalid PNG chunk")
            if kind == b"IHDR":
                width, height, depth, color, compression, filtering, interlace = struct.unpack(">IIBBBBB", payload)
                if (depth, color, compression, filtering, interlace) not in [(8, 2, 0, 0, 0), (8, 6, 0, 0, 0)]:
                    raise ValueError("gallery accepts noninterlaced 8-bit RGB or RGBA PNGs")
                channels = 3 if color == 2 else 4
            elif kind == b"IDAT":
                compressed.extend(payload)
            elif kind == b"IEND":
                break
            pos = end
        if not channels or width <= 0 or height <= 0 or width * height > PIXEL_LIMIT:
            raise ValueError("invalid PNG dimensions")
        stride = width * channels
        expected = height * (stride + 1)
        inflater = zlib.decompressobj()
        rows = inflater.decompress(compressed, expected + 1)
        if len(rows) != expected or not inflater.eof:
            raise ValueError("invalid PNG pixel length")
        decoded = bytearray(height * stride)
        above = bytes(stride)
        for y in range(height):
            kind = rows[y * (stride + 1)]
            if kind > 4:
                raise ValueError("unknown PNG filter")
            row = unfiltered(kind, rows[y * (stride + 1) + 1:(y + 1) * (stride + 1)], above, channels)
            decoded[y * stride:(y + 1) * stride] = row
            above = bytes(row)
        if channels == 4:
            return cls(width, height, bytes(decoded))
        pixels = bytearray(b"\xff") * (width * height * 4)
        for channel in range(3):
            pixels[channel::4] = decoded[channel::3]
        return cls(width, height, bytes(pixels))

    def paste(self, other, x, y, width, height):
        scale = min(width / other.width, height / other.height, 1)
        across, down = max(1, int(other.width * scale)), max(1, int(other.height * scale))
        if not isinstance(self.pixels, bytearray):
            self.pixels = bytearray(self.pixels)
        pixels = self.pixels
        for row in range(down):
            source_row = int(row / scale) * other.width
            if scale == 1:
                source = source_row * 4
                target = ((y + row) * self.width + x) * 4
                pixels[target:target + across * 4] = other.pixels[source:source + across * 4]
                continue
            for col in range(across):
                source = (source_row + int(col / scale)) * 4
                target = ((y + row) * self.width + x + col) * 4
                pixels[target:target + 4] = other.pixels[source:source + 4]

    def crop(self, x, y, width, height):
        left, top = max(0, x), max(0, y)
        right, bottom = min(self.width, x + width), min(self.height, y + height)
        if right <= left or bottom <= top:
            return None
        rows = [self.pixels[(row * self.width + left) * 4:(row * self.width + right) * 4] for row in range(top, bottom)]
        return Image(right - left, bottom - top, b"".join(rows))

    def reduced(self, factor):
        """This picture at a whole fraction of its size, each pixel the mean
        of the `factor` × `factor` block it stands for."""
        if factor == 1:
            return self
        width, height = self.width // factor, self.height // factor
        if width <= 0 or height <= 0:
            raise ValueError("a picture cannot be reduced below one pixel")
        pixels, stride, block = bytearray(width * height * 4), self.width * 4, factor * factor
        for y in range(height):
            sums = [[0] * width for _ in range(4)]
            for down in range(factor):
                row = self.pixels[(y * factor + down) * stride:(y * factor + down) * stride + width * factor * 4]
                for across in range(factor):
                    for channel in range(4):
                        sums[channel] = list(map(int.__add__, sums[channel], row[across * 4 + channel::factor * 4]))
            for channel in range(4):
                pixels[y * width * 4 + channel:(y + 1) * width * 4:4] = bytes(value // block for value in sums[channel])
        return Image(width, height, bytes(pixels))

    def fill(self, x, y, width, height, colour):
        left, top = max(0, x), max(0, y)
        right, bottom = min(self.width, x + width), min(self.height, y + height)
        if right <= left or bottom <= top:
            return
        if not isinstance(self.pixels, bytearray):
            self.pixels = bytearray(self.pixels)
        run = bytes(colour) * (right - left)
        for row in range(top, bottom):
            self.pixels[(row * self.width + left) * 4:(row * self.width + right) * 4] = run


def difference(before, after):
    width, height = max(before.width, after.width), max(before.height, after.height)
    if width * height > PIXEL_LIMIT:
        raise ValueError("gallery difference exceeds the pixel bound")
    if (before.width, before.height, before.pixels) == (after.width, after.height, after.pixels):
        return 0, Image(width, height, bytes([0, 0, 0, 255]) * width * height)
    pixels = bytearray(width * height * 4)
    changed = 0
    for y in range(height):
        for x in range(width):
            start_a = (y * before.width + x) * 4
            start_b = (y * after.width + x) * 4
            a = before.pixels[start_a:start_a + 4] if x < before.width and y < before.height else None
            b = after.pixels[start_b:start_b + 4] if x < after.width and y < after.height else None
            at = (y * width + x) * 4
            if a != b:
                changed += 1
                pixels[at:at + 4] = bytes([255, 40, 140, 255]) if a is None or b is None else bytes([max(abs(a[c] - b[c]), 32) for c in range(3)] + [255])
            else:
                pixels[at:at + 4] = bytes([0, 0, 0, 255])
    return changed, Image(width, height, bytes(pixels))


def sheet(images, path):
    # Row-major tiles, with an exact filename legend beside the sheet.
    columns, cell_width, cell_height = 4, 320, 240
    rows = max(1, (len(images) + columns - 1) // columns)
    while columns * cell_width * rows * cell_height > PIXEL_LIMIT:
        cell_width, cell_height = cell_width // 2, cell_height // 2
        if cell_width < 16:
            raise ValueError("too many gallery fixtures for a contact sheet")
    picture = Image.blank(columns * cell_width, rows * cell_height)
    for index, (_, source) in enumerate(images):
        image = Image.read(source) if isinstance(source, Path) else source
        picture.paste(image, (index % columns) * cell_width + 4, (index // columns) * cell_height + 4, cell_width - 8, cell_height - 8)
    picture.write(path)
    atomic_file.write_text(path.with_suffix(".txt"), "\n".join(f"{i + 1}: {name}" for i, (name, _) in enumerate(images)) + "\n")


# 5x9 bitmap font (7 rows + 2 descender rows, MSB-leftmost, 2 hex digits/row) for ASCII plus "ō"
# (Kōhaku); unknown chars render as "?".
FONT_COLUMNS, FONT_ROWS = 5, 9
FONT = dict(zip(
    "".join(chr(code) for code in range(32, 127)),
    """
    00000000000000 04040404040004 0a0a0000000000 0a1f0a0a1f0a00 040f140e051e04 18190204081303 0814140815120d 04040000000000
    02040808080402 08040202020408 0004150e150400 0004041f040400 00000000060408 0000001f000000 00000000000c0c 01010204081010
    0e11131519110e 040c040404040e 0e11010204081f 1f02040201110e 02060a121f0202 1f101e0101110e 0608101e11110e 1f010204080808
    0e11110e11110e 0e11110f01020c 000c0c000c0c00 000c0c000c0408 02040810080402 00001f001f0000 08040201020408 0e110102040004
    0e11010d15150e 0e11111f111111 1e11111e11111e 0e11101010110e 1c12111111121c 1f10101e10101f 1f10101e101010 0e11101711110f
    1111111f111111 0e04040404040e 0702020202120c 11121418141211 1010101010101f 111b1515111111 11111915131111 0e11111111110e
    1e11111e101010 0e11111115120d 1e11111e141211 0f10100e01011e 1f040404040404 1111111111110e 11111111110a04 1111111515150a
    11110a040a1111 1111110a040404 1f01020408101f 0e08080808080e 10100804020101 0e02020202020e 040a1100000000 0000000000001f
    08040000000000 00000e010f110f 1010161911111e 00000e1010110e 01010d1311110f 00000e111f100e 0609081c080808 00000f1111110f010e
    10101619111111 04000c0404040e 02000602020202120c 10101214181412 0c04040404040e 00001a15151111 00001619111111 00000e1111110e
    00001e1111111e1010 00000f1111110f0101 00001619101010 00000e100e011e 08081c08080906 0000111111130d 00001111110a04 0000111115150a
    0000110a040a11 0000111111110f010e 00001f0204081f 02040408040402 04040404040404 08040402040408 00000815020000
    """.split(),
    strict=True,
))
FONT["ō"] = "0e" + FONT["o"][2:]
# The review pictures' own colours, which no theme changes: a neutral page
# that both dark and light themes stand out from.
REVIEW_PAGE = (32, 34, 38, 255)
REVIEW_TEXT = (232, 232, 232, 255)
REVIEW_FRAME = (104, 108, 116, 255)
REVIEW_MISSING = (72, 44, 50, 255)
REVIEW_MARGIN, REVIEW_GAP, LABEL_SCALE, TITLE_SCALE = 16, 16, 2, 3
LABEL_HEIGHT = FONT_ROWS * LABEL_SCALE + 10
TITLE_HEIGHT = FONT_ROWS * TITLE_SCALE + 24


def text_width(text, scale):
    return max(0, len(text) * (FONT_COLUMNS + 1) * scale - scale)


def fitted(text, width, scale):
    if text_width(text, scale) <= width:
        return text
    while text and text_width(text + "...", scale) > width:
        text = text[:-1]
    return text.rstrip() + "..." if text else ""


def draw_text(image, x, y, text, colour, scale):
    for index, character in enumerate(text):
        rows = FONT.get(character, FONT["?"])
        for row in range(len(rows) // 2):
            bits = int(rows[row * 2:row * 2 + 2], 16)
            for column in range(FONT_COLUMNS):
                if bits & (1 << (FONT_COLUMNS - 1 - column)):
                    image.fill(x + (index * (FONT_COLUMNS + 1) + column) * scale, y + row * scale, scale, scale, colour)


def load_review(root=ROOT):
    """Load schema-1 review registry (`page_width`, `pages` of tiles): each tile is a surface or
    `stack` (`picture`+`crop`/`reduce`, `parts`, or `repository_app`).
    """
    registry = json.loads((root / REVIEW).read_text())
    if registry.get("schema") != 1:
        raise ValueError(f"{REVIEW} is not a schema 1 review set")
    return registry


def review_surfaces(registry):
    for page in registry["pages"]:
        for tile in page["tiles"]:
            for surface in tile.get("stack", [tile]):
                yield page, surface


def find_picture(gallery, pattern):
    matches = sorted(path for path in gallery.glob(pattern) if path.is_file())
    if len(matches) == 1:
        return matches[0], None
    if not matches:
        return None, f"no picture matches {pattern}"
    return None, f"{len(matches)} pictures match {pattern}"


def repository_pictures(gallery):
    """The pictured apps of the asset repositories, as (repository, app, main
    picture), one app of each repository before a second of any."""
    by_repository = {}
    for picture in sorted((gallery / REPOSITORIES).glob("*/*/main-text-100.png")):
        by_repository.setdefault(picture.parent.parent.name, []).append(picture)
    found, round = [], 0
    while any(round < len(pictures) for pictures in by_repository.values()):
        found += [(name, pictures[round].parent.name, pictures[round]) for name, pictures in sorted(by_repository.items()) if round < len(pictures)]
        round += 1
    return found


def surface_content(gallery, surface, pictures=None):
    """What one surface shows: (label, picture, sources, note). The picture
    is `None` with a note saying why when the gallery has nothing to show.
    `pictures` keeps every picture read, so one read serves every crop."""
    pictures = {} if pictures is None else pictures

    def read(path):
        if path not in pictures:
            pictures[path] = Image.read(path)
        return pictures[path]

    label = surface["label"]
    if "repository_app" in surface:
        pictured = repository_pictures(gallery)
        number = surface["repository_app"]
        if len(pictured) < number:
            return label, None, [], "no asset repository's app was pictured in this run" if not pictured else f"only {len(pictured)} asset repository apps were pictured"
        repository, identifier, path = pictured[number - 1]
        return f"{label}: {identifier} ({repository})", read(path), [str(path.relative_to(gallery))], None
    images, sources = [], []
    for part in surface.get("parts", [surface]):
        path, note = find_picture(gallery, part["picture"])
        if path is None:
            return label, None, [], note
        image = read(path)
        if "crop" in part:
            image = image.crop(*part["crop"])
            if image is None:
                return label, None, [], f"the crop {part['crop']} lies outside {path.relative_to(gallery)}"
        images.append(image.reduced(part.get("reduce", 1)))
        sources.append(str(path.relative_to(gallery)))
    if len(images) == 1:
        return label, images[0], sources, None
    columns = surface.get("columns", 1)
    rows = [images[start:start + columns] for start in range(0, len(images), columns)]
    widths = [max(row[column].width for row in rows if column < len(row)) for column in range(columns)]
    heights = [max(image.height for image in row) for row in rows]
    grid = Image.blank(sum(widths) + 8 * (columns - 1), sum(heights) + 8 * (len(rows) - 1))
    grid.fill(0, 0, grid.width, grid.height, REVIEW_PAGE)
    for number, row in enumerate(rows):
        for column, image in enumerate(row):
            grid.paste(image, sum(widths[:column]) + 8 * column, sum(heights[:number]) + 8 * number, image.width, image.height)
    return label, grid, sources, None


def side_by_side(before, after):
    pair = Image.blank(before.width + 8 + after.width, max(before.height, after.height))
    pair.fill(0, 0, pair.width, pair.height, REVIEW_PAGE)
    pair.paste(before, 0, 0, before.width, before.height)
    pair.paste(after, before.width + 8, 0, after.width, after.height)
    return pair


def missing(note, width=480):
    lines, line = [], ""
    for word in f"Not shown: {note}".split():
        if line and text_width(f"{line} {word}", LABEL_SCALE) > width - 24:
            lines.append(line)
            line = word
        else:
            line = f"{line} {word}".strip()
    lines.append(line)
    image = Image.blank(width, len(lines) * (FONT_ROWS + 3) * LABEL_SCALE + 24)
    image.fill(0, 0, image.width, image.height, REVIEW_MISSING)
    for number, text in enumerate(lines):
        draw_text(image, 12, 12 + number * (FONT_ROWS + 3) * LABEL_SCALE, fitted(text, width - 24, LABEL_SCALE), REVIEW_TEXT, LABEL_SCALE)
    return image


def labelled(label, content, page_width):
    """A tile: its label above its content, framed, reduced by a whole factor
    when it would not fit on the page otherwise."""
    room = page_width - 2 * REVIEW_MARGIN - 2
    factor = 1
    while content.width // factor > room:
        factor += 1
    if factor > 1:
        content = content.reduced(factor)
        label = f"{label} (1/{factor} size)"
    width = max(content.width + 2, min(room + 2, text_width(label, LABEL_SCALE) + 2))
    tile = Image.blank(width, LABEL_HEIGHT + content.height + 2)
    tile.fill(0, 0, tile.width, tile.height, REVIEW_PAGE)
    draw_text(tile, 1, 2, fitted(label, width - 2, LABEL_SCALE), REVIEW_TEXT, LABEL_SCALE)
    tile.fill(0, LABEL_HEIGHT, content.width + 2, content.height + 2, REVIEW_FRAME)
    tile.paste(content, 1, LABEL_HEIGHT + 1, content.width, content.height)
    return tile


def stacked(tiles):
    stack = Image.blank(max(tile.width for tile in tiles), sum(tile.height for tile in tiles) + REVIEW_GAP * (len(tiles) - 1))
    stack.fill(0, 0, stack.width, stack.height, REVIEW_PAGE)
    y = 0
    for tile in tiles:
        stack.paste(tile, 0, y, tile.width, tile.height)
        y += tile.height + REVIEW_GAP
    return stack


def pack(sizes, page_width, top=TITLE_HEIGHT):
    positions, x, y, row = [], REVIEW_MARGIN, top, 0
    for width, height in sizes:
        if x > REVIEW_MARGIN and x + width > page_width - REVIEW_MARGIN:
            x, y, row = REVIEW_MARGIN, y + row + REVIEW_GAP, 0
        positions.append((x, y))
        x += width + REVIEW_GAP
        row = max(row, height)
    return positions, y + row + REVIEW_MARGIN


def review(gallery, theme, output=None, against=None, root=ROOT):
    """Write labelled full-size review page PNGs and `review.txt` (tile sources and missing
    surfaces); with `against`, renders before/after pairs. Returns written paths.
    """
    output = output or gallery
    registry = load_review(root)
    page_width = registry["page_width"]
    suffix = "-against" if against else ""
    comparison = {}
    if against and (gallery / "comparison.json").is_file():
        comparison = {f"{row['area']}/{row['surface']}": row for row in json.loads((gallery / "comparison.json").read_text())}
    title = theme.label
    lines = [f"Review pictures of the {title} style gallery{' (a draft)' if theme.draft is not None else ''}. Each tile is cropped at full size from the picture named here."]
    if against:
        lines.append(f"Against {against.name}: each tile shows that revision's drawing on the left and this checkout's on the right.")
    written, pictures = [], {}
    for page in registry["pages"]:
        tiles = []
        lines.append(f"review-{page['name']}{suffix}.png: {page['title']}")
        for tile in page["tiles"]:
            parts = []
            for surface in tile.get("stack", [tile]):
                label, content, sources, note = surface_content(gallery, surface, pictures)
                if content is not None and against:
                    if "repository_app" in surface:
                        content, note = None, "an asset repository's apps are drawn under this checkout alone"
                    else:
                        _, before, _, before_note = surface_content(against, surface, pictures)
                        if before is None:
                            content, note = None, f"the earlier revision has nothing to show: {before_note}"
                        else:
                            content = side_by_side(before, content)
                            changed = [comparison[source] for source in sources if source in comparison]
                            differing = sum(row["changed_pixels"] for row in changed if row["status"] != "identical")
                            label = f"{label}: {'identical' if changed and not differing else f'{differing} pixels differ' if changed else 'not compared'}"
                if content is None:
                    lines.append(f"  {label}: not shown, {note}")
                    parts.append(labelled(label, missing(note), page_width))
                else:
                    lines.append(f"  {label}: {', '.join(sources)}")
                    parts.append(labelled(label, content, page_width))
            tiles.append(parts[0] if len(parts) == 1 else stacked(parts))
        positions, height = pack([(tile.width, tile.height) for tile in tiles], page_width)
        picture = Image.blank(page_width, height)
        picture.fill(0, 0, page_width, height, REVIEW_PAGE)
        heading = f"{title}: {page['title']}" + (f", against {against.name[:12]} (left) and this checkout (right)" if against else "")
        draw_text(picture, REVIEW_MARGIN, 12, fitted(heading, page_width - 2 * REVIEW_MARGIN, TITLE_SCALE), REVIEW_TEXT, TITLE_SCALE)
        for tile, (x, y) in zip(tiles, positions):
            picture.paste(tile, x, y, tile.width, tile.height)
        path = output / f"review-{page['name']}{suffix}.png"
        picture.write(path)
        written.append(path)
    atomic_file.write_text(output / f"review{suffix}.txt", "\n".join(lines) + "\n")
    return written

class Timings:
    """Tracks per-step durations (Cargo compile vs test run, contact sheets, review pages), written
    to `timings.json` and printed last.
    """

    def __init__(self):
        self.steps = []
        self.started = time.monotonic()

    @contextmanager
    def step(self, name):
        record = {"step": name}
        start = time.monotonic()
        try:
            yield record
        finally:
            record["seconds"] = round(time.monotonic() - start, 1)
            self.steps.append(record)

    def write(self, output):
        total = round(time.monotonic() - self.started, 1)
        atomic_file.write_text(output / "timings.json", json.dumps({"schema": 1, "seconds": total, "steps": self.steps}, indent=2) + "\n")
        parts = []
        for record in self.steps:
            detail = [f"{phrase} {duration(record[key])}" for key, phrase in (("compiling", "compiled"), ("fixtures", "drew")) if record.get(key)]
            parts.append(f"{record['step']} {duration(record['seconds'])}" + (f" ({', '.join(detail)})" if detail else ""))
        return f"Style gallery took {duration(total)}: " + "; ".join(parts)


TIMINGS = Timings()


def duration(seconds):
    minutes, seconds = divmod(round(seconds), 60)
    return f"{minutes}m {seconds:02d}s" if minutes else f"{seconds}s"


COMPILED = re.compile(r"Finished `[^`]+` profile .* in (?:([0-9]+)m )?([0-9.]+)s")
RAN = re.compile(r"^test result: .* finished in ([0-9.]+)s")


def command(root, args, environment=None, step=None):
    status, printed = output_of(root, args, environment, step)
    if status:
        raise subprocess.CalledProcessError(status, args, output=printed)
    return printed


def choose(directory, theme, profiles=None, pictures=None):
    directory.mkdir(parents=True, exist_ok=True)
    atomic_file.write_text(directory / SELECTION, theme.name + "\n")
    listed = {name: None if names is None else "".join(f"{entry}\n" for entry in names).encode()
              for name, names in ((PROFILES, profiles), (PICTURES, pictures))}
    for name, written in ((DRAFT, theme.draft), *listed.items()):
        if written is None:
            (directory / name).unlink(missing_ok=True)
        else:
            atomic_file.write_bytes(directory / name, written)


# The name `seeddesk_app_commons::frame_png::keep` gives every frame a test
# window paints on its own while a picture directory is named. A repository
# app's fixture keeps its pictures by label, so these duplicates are dropped.
TEST_WINDOW_FRAME = re.compile(r".+-[0-9]{2,}-[0-9]+x[0-9]+@[0-9]+[.]png")


# What `scripts/rust_test_runtime.py` prints, and fails, for a test executable
# in which the filter selected no test; Cargo's line for every executable that
# failed; and the signs of a failure of the tests themselves or their build.
EMPTY_SELECTION = "The Rust job executed no test"
FAILED_EXECUTABLE = "process didn't exit successfully"
REAL_FAILURE = ("test result: FAILED", "panicked at", "could not compile", "error[E")


def output_of(root, args, environment, step=None):
    process = subprocess.Popen(args, cwd=root, env=environment, stdout=subprocess.PIPE, stderr=subprocess.STDOUT, text=True, errors="replace")
    lines = []
    for line in process.stdout:
        print(line, end="", flush=True)
        lines.append(line)
        if step is None:
            continue
        if match := COMPILED.search(line):
            step["compiling"] = round(step.get("compiling", 0) + int(match[1] or 0) * 60 + float(match[2]), 1)
        elif match := RAN.search(line.strip()):
            step["fixtures"] = round(step.get("fixtures", 0) + float(match[1]), 1)
    return process.wait(), "".join(lines)


def failed_only_where_nothing_was_selected(output):
    """True if all failed test executables failed solely from empty filter selection (expected when
    `--all-targets` runs targets without gallery tests).
    """
    return not any(sign in output for sign in REAL_FAILURE) and 0 < output.count(FAILED_EXECUTABLE) <= output.count(EMPTY_SELECTION)


def has_gallery_fixture(directory):
    return any("fn style_gallery" in path.read_text(errors="replace") for path in sorted((directory / "src").rglob("*.rs")))


def render_repositories(root, output, theme, environment, needs=None, app=None):
    """Render opt-in `style_gallery` repository apps (`SEEDDESK_APP_REPOSITORIES`); noninteractive,
    unpictured, or failing apps log to `notes.txt` without aborting. With `needs`, renders in
    `repository_pictures` order.
    """
    repositories = app_location.host_repositories()
    if not repositories:
        atomic_file.write_text(output / "notes.txt", "No asset repositories were named to this run, so no repository's app is pictured.\n")
        return []
    app_location.link_repositories(root, repositories)
    roots = app_location.AppRoots(root, repositories)
    notes = []
    if app is not None and (output / "notes.txt").is_file():
        notes = [line for line in (output / "notes.txt").read_text().splitlines()
                 if "/" in line.partition(":")[0] and not line.startswith(app + ":")]

    def draw(repository, identifier):
        if app is not None and app != f"{repository.name}/{identifier}":
            return False
        location = roots.locate(identifier)
        name = f"{repository.name}/{identifier}"
        catalog = tomllib.loads((location.directory / app_location.APP_MANIFEST).read_text())
        if catalog.get("noninteractive", False):
            notes.append(f"{name}: noninteractive, so it draws no main window.")
            return False
        if not has_gallery_fixture(location.directory):
            notes.append(f"{name}: not pictured, because its tests hold no style_gallery fixture "
                         "(docs/agents/reference/THEMING.md, \"Apps in asset repositories\", says how to add one).")
            return False
        app_output = output / repository.name / identifier
        choose(app_output, theme, None if needs is None else needs.profiles)
        app_env = dict(environment, SEEDDESK_APP_FRAME_DIR=str(app_output.resolve()))
        with TIMINGS.step(f"repositories/{name}") as step:
            status, printed = output_of(root, ["./scripts/cargo.sh", "--manifest-path", f"{location.path}/Cargo.toml", "test", "--release", "--all-targets", "--no-fail-fast", "--", "style_gallery"], app_env, step)
        if DRAFT_REFUSED in printed:
            raise DraftRefused(printed)
        for frame in app_output.glob("*.png"):
            if TEST_WINDOW_FRAME.fullmatch(frame.name):
                frame.unlink()
                frame.with_suffix(TRUSTED_MASK_SUFFIX).unlink(missing_ok=True)
        if status and not failed_only_where_nothing_was_selected(printed):
            notes.append(f"{name}: its style_gallery tests failed (exit status {status}); their output is above.")
        elif not list(app_output.glob("*.png")):
            notes.append(f"{name}: not pictured, because its style_gallery tests kept no picture.")
        else:
            return True
        return False

    if needs is None:
        for repository in repositories:
            for identifier in app_location.repository_apps(repository):
                draw(repository, identifier)
    else:
        waiting = {repository.name: sorted(app_location.repository_apps(repository)) for repository in repositories}
        pictured = 0
        while pictured < needs.apps and any(waiting.values()):
            for repository in sorted(repositories, key=lambda repository: repository.name):
                while pictured < needs.apps and waiting[repository.name]:
                    if draw(repository, waiting[repository.name].pop(0)):
                        pictured += 1
                        break
        undrawn = sum(len(apps) for apps in waiting.values())
        if undrawn:
            notes.append(f"{undrawn} more apps were not drawn, because this run draws only what the review pictures show.")
    complete = f"Selected app {app} is pictured.\n" if app is not None else "Every app of the named asset repositories is pictured.\n"
    atomic_file.write_text(output / "notes.txt", "".join(f"{note}\n" for note in notes) or complete)
    return notes


def own_areas(areas):
    """SeedDesk's own areas (excluding `repositories`): only these are baseline-compared and
    probe-checked, as repo apps build only against current SeedDesk and use `check-app` ratchets.
    """
    return tuple(area for area in areas if area != REPOSITORIES)


class DraftRefused(Exception):
    """The fixtures could not draw the draft theme, which every area would
    meet alike."""

    def __str__(self):
        printed = self.args[0]
        return next((line.strip() for line in printed.splitlines() if DRAFT_REFUSED in line), DRAFT_REFUSED)


@dataclass(frozen=True)
class Needs:
    """Subset needed for review-only rendering: per-area picture patterns, count of repository apps,
    and required profiles (`None` if any profile may match).
    """
    patterns: dict
    apps: int
    profiles: tuple | None


def review_needs(registry):
    """Compute `Needs` from review surfaces; `repository_app` entries require the `main-text-100`
    picture (`repository_pictures`).
    """
    patterns, apps, profiles = {}, 0, set()
    for _, surface in review_surfaces(registry):
        if "repository_app" in surface:
            apps = max(apps, surface["repository_app"])
            profiles.add("text-100")
            continue
        for part in surface.get("parts", [surface]):
            area, _, pattern = part["picture"].partition("/")
            patterns.setdefault(area, []).append(pattern)
            named = PROFILE.search(pattern)
            profiles.add(named[1] if named else None)
    if apps:
        patterns.setdefault(REPOSITORIES, [])
    return Needs(patterns, apps, None if None in profiles else tuple(sorted(profiles)))


def draw_area(root, destination, area, theme, needs=None, selected_app=None):
    """Draw one area's pictures into `destination/area` and its contact
    sheet. With `needs` (`review_needs`), draw only the commands whose
    pictures the review shows, and no contact sheet."""
    output = destination / area
    output.mkdir(parents=True, exist_ok=True)
    profiles = None if needs is None else needs.profiles
    wanted = None if needs is None else needs.patterns.get(area, [])
    # A fixture can skip a picture only by its whole name, so the area's
    # pictures are listed only while the review names each exactly.
    exact = wanted is not None and not any(set(pattern) & set("*?[/") for pattern in wanted)
    choose(output, theme, profiles, sorted(set(wanted)) if exact else None)
    environment = dict(os.environ, SEEDDESK_APP_FRAME_DIR=str(output.resolve()))

    def run(name, args, app_environment=environment, every_target=False):
        with TIMINGS.step(name) as step:
            try:
                command(root, args, app_environment, step=step)
            except subprocess.CalledProcessError as error:
                if DRAFT_REFUSED in (error.output or ""):
                    raise DraftRefused(error.output) from None
                if every_target and failed_only_where_nothing_was_selected(error.output or ""):
                    return
                raise

    if area == "shell":
        # Select only the picture-emitting shell gallery fixtures rather than
        # matching every test containing `style_gallery` (such as trusted-mask
        # unit tests that fail when baseline checkouts strip theme-selection
        # lines). libtest ORs positional filters and only errors if zero tests
        # match, so older baselines without `style_gallery_particles` still run
        # `style_gallery_shell`.
        run("shell", ["./scripts/cargo.sh", "test", "--release", "-p", "seeddesk-desktop", "--no-default-features", "--bin", "seeddesk-desktop", "--", "style_gallery_shell", "style_gallery_particles"])
    elif area == "widgets":
        if (root / "crates/apps/seeddesk-app-file-browser/Cargo.toml").is_file():
            # The controls' gallery draws the file chooser too, so it lives
            # with the browser, which only File Explorer builds; printing is
            # documents' optional part, which an app that prints switches on.
            run("widgets", ["./scripts/cargo.sh", "--manifest-path", "apps/file-explorer/Cargo.toml", "test", "--release", "-p", "seeddesk-app-file-browser", "--", "style_gallery"])
            documents = "crates/apps/seeddesk-app-documents/Cargo.toml"
            if "printing" in tomllib.loads((root / documents).read_text()).get("features", {}):
                # A shared package with dev dependencies is tested in its own
                # workspace, which takes no app's features: printing is
                # switched on there, as its own tests switch it on.
                run("widgets/printing", ["./scripts/cargo.sh", "--manifest-path", documents, "test", "--release", "--features", "printing", "--", "style_gallery"])
            else:
                run("widgets/printing", ["./scripts/cargo.sh", "--manifest-path", "apps/notepad/Cargo.toml", "test", "--release", "-p", "seeddesk-app-documents", "--", "style_gallery"])
        else:
            packages = ["-p", "seeddesk-app-toolkit"]
            # Older comparison checkouts keep printing in Toolkit. Later ones
            # exercise the same private print fixtures in their document owner.
            if (root / "crates/apps/seeddesk-app-documents/Cargo.toml").is_file():
                packages += ["-p", "seeddesk-app-documents"]
            run("widgets", ["./scripts/cargo.sh", "--manifest-path", "apps/calculator/Cargo.toml", "test", "--release", *packages, "--", "style_gallery"])
        # The Control UI's fixture draws its forms alone.
        if wanted is None or any(pattern.startswith("form") for pattern in wanted):
            run("widgets/forms", ["./scripts/cargo.sh", "--manifest-path", "apps/settings/Cargo.toml", "test", "--release", "-p", "seeddesk-control-ui", "--", "style_gallery"])
    elif area == "mutator":
        run("mutator", ["./scripts/cargo.sh", "test", "--release", "-p", "seeddesk-mutator", "--all-features", "--bin", "seeddesk-mutator", "--", "style_gallery"])
    elif area == REPOSITORIES:
        render_repositories(root, output, theme, environment, needs, selected_app)
    else:
        for app in sorted((root / "apps").iterdir()):
            if not (app / "Cargo.toml").is_file():
                continue
            if selected_app is not None and app.name != selected_app:
                continue
            if wanted is not None and not any(fnmatch.fnmatch(app.name, pattern.partition("/")[0]) for pattern in wanted):
                continue
            catalog = tomllib.loads((app / "seeddesk-app.toml").read_text())
            if catalog.get("noninteractive", False):
                atomic_file.write_text(output / f"{app.name}-no-window.txt", "This app is noninteractive and draws no main window.\n")
                continue
            app_output = output / app.name
            choose(app_output, theme, profiles)
            app_env = dict(environment, SEEDDESK_APP_FRAME_DIR=str(app_output.resolve()))
            run(f"apps/{app.name}", ["./scripts/cargo.sh", "--manifest-path", str(app.relative_to(root) / "Cargo.toml"), "test", "--release", "--all-targets", "--no-fail-fast", "--", "style_gallery"], app_env, every_target=True)
            if not list(app_output.glob("*.png")):
                raise RuntimeError(f"{app.name} has no style_gallery main-window fixture")
    files = sorted(output.rglob("*.png"))
    if files and needs is None:
        with TIMINGS.step(f"{area} contact sheet"):
            sheet([(str(p.relative_to(output)), p) for p in files], destination / f"{area}-contact.png")
    elif not files and area != REPOSITORIES:
        raise RuntimeError(f"{area} produced no pictures")


def render(root, destination, areas, theme, failed=None, needs=None, app=None):
    """Render `areas` (or `needs` subset); if `failed` is passed, record area errors and continue so
    partial galleries still build, whereas baselines and `DraftRefused` abort immediately.
    """
    for area in areas:
        if needs is not None and area not in needs.patterns:
            continue
        try:
            draw_area(root, destination, area, theme, needs, app)
        except (subprocess.CalledProcessError, RuntimeError) as error:
            if failed is None:
                raise
            failed.append(f"{area}: {error}")
            kept = sorted((destination / area).rglob("*.png"))
            if kept and needs is None:
                sheet([(str(p.relative_to(destination / area)), p) for p in kept], destination / f"{area}-contact.png")


def compare(before, after, output, areas, app=None):
    for crop in output.glob("comparison-*-crop.png"):
        crop.unlink()
    summary = []
    for area in areas:
        a, b = before / area, after / area
        if app is not None:
            a, b = a / app, b / app
        old = {str(p.relative_to(a)): p for p in a.rglob("*.png")}
        new = {str(p.relative_to(b)): p for p in b.rglob("*.png")}
        pairs, differences = [], []
        # Keep only one full-size pair in memory. Parts are disposable, while
        # the original PNGs, sheets and exact comparison records are retained.
        with tempfile.TemporaryDirectory(prefix=".comparison-parts-", dir=output) as temporary:
            parts = Path(temporary)
            for number, name in enumerate(sorted(old.keys() | new.keys())):
                left = Image.read(old[name]) if name in old else None
                right = Image.read(new[name]) if name in new else None
                if left is None or right is None:
                    present = right if left is None else left
                    count = present.width * present.height
                    diff = Image(present.width, present.height, bytes([255, 40, 140, 255]) * count)
                    status = "added" if left is None else "removed"
                    left = left or Image.blank(present.width, present.height)
                    right = right or Image.blank(present.width, present.height)
                else:
                    count, diff = difference(left, right)
                    status = "changed" if count else "identical"
                surface = f"{app}/{name}" if app is not None else name
                row = {"area": area, "surface": surface, "status": status, "changed_pixels": count}
                if count:
                    box = pixel_boxes(diff, lambda word: word != 0xff000000)[True]
                    crop_box = context_box(box, diff.width, diff.height)
                    token = hashlib.sha256(f"{area}/{surface}".encode()).hexdigest()[:16]
                    crops = {}
                    for side, image in (("before", left), ("after", right)):
                        path = output / f"comparison-{token}-{side}-crop.png"
                        # Equal crop dimensions keep resized/absent regions aligned.
                        crop = Image.blank(crop_box["width"], crop_box["height"])
                        part = image.crop(**crop_box)
                        if part is not None:
                            crop.paste(part, 0, 0, part.width, part.height)
                        crop.write(path)
                        crops[side] = path.name
                    row.update(box=box, crop_box=crop_box, crops=crops)
                summary.append(row)
                pair = Image.blank(left.width + right.width, max(left.height, right.height))
                pair.paste(left, 0, 0, left.width, left.height)
                pair.paste(right, left.width, 0, right.width, right.height)
                pair_path, diff_path = parts / f"{number}-pair.png", parts / f"{number}-diff.png"
                pair.write(pair_path)
                diff.write(diff_path)
                pairs.append((name, pair_path))
                differences.append((name, diff_path))
            if pairs:
                sheet(pairs, output / f"{area}-side-by-side.png")
                sheet(differences, output / f"{area}-difference.png")
    atomic_file.write_text(output / "comparison.json", json.dumps(summary, indent=2) + "\n")
    changed = [row for row in summary if row["status"] != "identical"]
    lines = [f"{len(summary) - len(changed)} identical; {len(changed)} differing surfaces."]
    lines += [f"{r['area']}/{r['surface']}: {r['status']}, {r['changed_pixels']} pixels, box {r['box']}; crops {r['crops']}" for r in changed]
    atomic_file.write_text(output / "comparison.txt", "\n".join(lines) + "\n")


def index(output, areas, review_pictures=(), theme=None, review_only=False):
    pictures = sorted(output.rglob("*.png"))
    figure = '<figure><a href="{0}"><img loading="lazy" width="{1}" src="{0}"></a><figcaption>{0}</figcaption></figure>'
    reviews = [figure.format(html.escape(str(p.relative_to(output))), 960) for p in review_pictures]
    entries = [figure.format(html.escape(str(p.relative_to(output))), 320) for p in pictures]
    reports = [f'<a href="{name}">{name}</a>' for name in ("captures.json", "failed.txt", "original-colours.txt", "original-colours.json", "comparison.txt", "comparison.json") if (output / name).is_file()]
    findings = []
    for report in ("original-colours.json", "comparison.json"):
        if not (output / report).is_file():
            continue
        for row in json.loads((output / report).read_text()):
            crops = [row["crop"]] if "crop" in row else list(row.get("crops", {}).values())
            description = html.escape(f"{row.get('area', '')}/{row['surface']}: {row.get('colour', row.get('status', ''))}; box {row.get('box')}")
            for crop in crops:
                escaped = html.escape(crop)
                findings.append(f'<figure><a href="{escaped}"><img loading="lazy" width="320" src="{escaped}"></a><figcaption>{description} ({escaped})</figcaption></figure>')
    body = ["<p>" + " · ".join(reports) + "</p>"]
    if (output / "captures.json").is_file():
        body.append("<p>Retained pictures may come from earlier code. captures.json names each capture's sources.</p>")
    body += (["<h2>Findings and their locations</h2>"] + findings if findings else [])
    body += (["<h2>Review pictures</h2>"] + reviews + ["<h2>Every picture</h2>"] if reviews else []) + entries
    atomic_file.write_text(output / "index.html", '<!doctype html><meta charset="utf-8"><title>SeedDesk style gallery</title><style>body{background:#181a1e;color:#eee;font:14px sans-serif}figure{display:inline-block;max-width:970px;vertical-align:top}figcaption{overflow-wrap:anywhere}</style>' + "\n".join(body))
    described = {"label": theme.label, "draft": theme.draft is not None} if theme is not None else {}
    atomic_file.write_text(output / "manifest.json", json.dumps({"schema": 1, "theme": output.name, **described, "review_only": review_only, "areas": list(areas), "review": [str(p.relative_to(output)) for p in review_pictures], "pictures": [str(p.relative_to(output)) for p in pictures]}, indent=2) + "\n")


def original_colours(root=ROOT):
    """Every opaque colour Original's roles name, as the little-endian RGBA
    word a picture holds, with the roles that name it."""
    found = {}

    def gather(value, path):
        if isinstance(value, dict):
            for key, inner in value.items():
                gather(inner, f"{path}.{key}" if path else key)
        elif isinstance(value, str) and value.startswith("#") and len(value) in (7, 9):
            if len(value) == 9 and value[7:] != "ff":
                return
            red, green, blue = (int(value[index:index + 2], 16) for index in (1, 3, 5))
            found.setdefault(red | green << 8 | blue << 16 | 255 << 24, []).append(path)

    gather(json.loads((root / THEMES / "original.json").read_text())["palette"], "")
    return found


def content_allowances(root=ROOT):
    """The colours pictures may show because they are content, by surface."""
    registry = json.loads((root / "scripts/style_gallery_content.json").read_text())
    return [(entry["surface"], int(entry["colour"].lstrip("#"), 16), entry["reason"]) for entry in registry["content"]]


def pixel_boxes(image, key):
    """Tight pixel rectangles, in source coordinates, grouped by a truthy key."""
    boxes = {}
    for offset, word in enumerate(memoryview(bytes(image.pixels)).cast("I")):
        group = key(word)
        if not group:
            continue
        x, y = offset % image.width, offset // image.width
        if group not in boxes:
            boxes[group] = [x, y, x + 1, y + 1]
        else:
            box = boxes[group]
            box[:] = min(box[0], x), min(box[1], y), max(box[2], x + 1), max(box[3], y + 1)
    return {group: dict(x=x, y=y, width=right - x, height=bottom - y)
            for group, (x, y, right, bottom) in boxes.items()}


def colour_box(image, word):
    """Locate a colour with row searches, without scanning every pixel in Python."""
    pixel = word.to_bytes(4, "little")
    left, top, right, bottom = image.width, image.height, 0, 0
    stride = image.width * 4
    for y in range(image.height):
        row = image.pixels[y * stride:(y + 1) * stride]
        first = row.find(pixel)
        while first >= 0 and first % 4:
            first = row.find(pixel, first + 1)
        if first < 0:
            continue
        last = row.rfind(pixel)
        while last % 4:
            last = row.rfind(pixel, 0, last)
        left, right = min(left, first // 4), max(right, last // 4 + 1)
        top, bottom = min(top, y), y + 1
    return dict(x=left, y=top, width=right - left, height=bottom - top)


def context_box(box, width, height):
    left, top = max(0, box["x"] - 12), max(0, box["y"] - 12)
    right = min(width, box["x"] + box["width"] + 12)
    bottom = min(height, box["y"] + box["height"] + 12)
    return dict(x=left, y=top, width=right - left, height=bottom - top)


def read_trusted_runs(picture, width, height):
    """Return `(start, end)` pixel runs painted under `TrustedSurface`, or
    `None` when `picture` has no trusted-mask sidecar."""
    mask_path = picture.with_suffix(TRUSTED_MASK_SUFFIX)
    if not mask_path.is_file():
        return None
    data = mask_path.read_bytes()
    if len(data) < 16 or data[:8] != TRUSTED_MASK_MAGIC or (len(data) - 16) % 4 != 0:
        raise ValueError(f"{mask_path}: invalid trusted-surface mask header")
    mask_width, mask_height = struct.unpack_from("<II", data, 8)
    if (mask_width, mask_height) != (width, height):
        raise ValueError(f"{mask_path}: trusted mask is {mask_width}x{mask_height}, expected {width}x{height}")
    expected = width * height
    runs = []
    cursor, trusted = 0, False
    for (length,) in struct.iter_unpack("<I", data[16:]):
        end = cursor + length
        if end > expected:
            raise ValueError(f"{mask_path}: trusted mask exceeds {width}x{height} pixels")
        if trusted and length:
            runs.append((cursor, end))
        cursor = end
        trusted = not trusted
    if cursor != expected:
        raise ValueError(f"{mask_path}: trusted mask covers {cursor} of {expected} pixels")
    return runs


def finding_summary(found):
    surfaces = len({row["surface"] for row in found})
    colours = "colour finding" if len(found) == 1 else "colour findings"
    pictures = "surface" if surfaces == 1 else "surfaces"
    return f"{len(found)} Original-only {colours} across {surfaces} {pictures}"


def check_original_colours(output, areas, root=ROOT, app=None):
    """Detect hardcoded Original-only colours in probe frames, excluding `.trusted-mask` pixels from
    counts/boxes so TrustedSurface never masks adjacent untrusted leaks; writes
    `original-colours.{json,txt}`.
    """
    known = original_colours(root)
    allowed = content_allowances(root)
    found = []
    masked_pictures = 0
    for crop in output.glob("original-colours-*-crop.png"):
        crop.unlink()
    for area in areas:
        directory = output / area / app if app is not None else output / area
        for picture in sorted(directory.rglob("*.png")):
            surface = f"{area}/{picture.relative_to(output / area)}"
            image = Image.read(picture)
            trusted_runs = read_trusted_runs(picture, image.width, image.height)
            if trusted_runs:
                masked_pictures += 1
                # Zero alpha on trusted pixels so they match no opaque Original
                # colour in either pixel counts or tight finding bounding boxes,
                # while keeping the real unmasked picture for context crops.
                untrusted_pixels = bytearray(image.pixels)
                for start, end in trusted_runs:
                    untrusted_pixels[start * 4:end * 4] = bytes((end - start) * 4)
                checked = Image(image.width, image.height, bytes(untrusted_pixels))
            else:
                checked = image
            counts = Counter(memoryview(bytes(checked.pixels)).cast("I"))
            for word, count in sorted(counts.items()):
                if count < ORIGINAL_COLOUR_PIXELS or word not in known:
                    continue
                colour = "#{:02x}{:02x}{:02x}".format(word & 255, word >> 8 & 255, word >> 16 & 255)
                rgb = int(colour[1:], 16)
                if any(fnmatch.fnmatch(surface, pattern) and rgb == allowed_rgb for pattern, allowed_rgb, _ in allowed):
                    continue
                box = colour_box(checked, word)
                crop_box = context_box(box, image.width, image.height)
                token = hashlib.sha256(surface.encode()).hexdigest()[:16]
                crop = output / f"original-colours-{token}-{colour[1:]}-crop.png"
                image.crop(**crop_box).write(crop)
                found.append({"surface": surface, "colour": colour, "pixels": count, "roles": known[word],
                              "box": box, "crop_box": crop_box, "crop": crop.name})
    atomic_file.write_text(output / "original-colours.json", json.dumps(found, indent=2) + "\n")
    lines = [f"{finding_summary(found)} under the probe theme."]
    lines.append("Checked kept pictures: " + ", ".join(f"{area}/{app}" if app else area for area in areas))
    if masked_pictures:
        lines.append(f"Excluded TrustedSurface pixels on {masked_pictures} {'picture' if masked_pictures == 1 else 'pictures'}.")
    lines += [f"{row['surface']}: {row['colour']} on {row['pixels']} pixels, box {row['box']}, crop {row['crop']}; Original's {', '.join(row['roles'][:4])}{' …' if len(row['roles']) > 4 else ''}" for row in found]
    atomic_file.write_text(output / "original-colours.txt", "\n".join(lines) + "\n")
    return found


def without_theme_selection(fixture):
    """A fixture as a baseline checkout compiles it: the lines that select
    the gallery's theme dropped, so it draws Original."""
    return "".join(line for line in fixture.splitlines(keepends=True) if THEME_SELECTION_MARKER not in line)


def fixture_body(fixture):
    """Replay test helpers without introducing new baseline dependencies."""
    body = (ROOT / fixture["fixture"]).read_text()
    for helper in fixture.get("inline_helpers", []):
        marker = helper["replace"]
        if marker not in body:
            raise RuntimeError(f"fixture {fixture['fixture']} has no helper import {marker!r}")
        body = body.replace(marker, (ROOT / helper["source"]).read_text(), 1)
    return without_theme_selection(body)


def install_fixtures(checkout):
    """Install declared test fixtures/hooks into an older baseline checkout without copying any
    production painter/runtime sources; fails explicitly on incompatible baselines.
    """
    registry = json.loads((ROOT / "scripts/style_gallery_fixtures.json").read_text())
    for fixture in registry["fixtures"]:
        locations = [fixture, *({**fixture, **old} for old in fixture.get("previous_locations", []))]
        located = next((location for location in locations
                        if (checkout / location["source"]).is_file()), None)
        if located is None:
            predecessor = fixture.get("owner_absent_before")
            if predecessor:
                old_owner = checkout / predecessor["source"]
                if old_owner.is_file() and predecessor["marker"] in old_owner.read_text():
                    continue
            raise RuntimeError(f"baseline has none of the fixture owners: {[location['source'] for location in locations]}")
        fixture = located
        source = checkout / fixture["source"]
        body = source.read_text()
        markers, hook = [fixture["marker"], *fixture.get("previous_markers", [])], fixture["hook"]
        if hook.strip() not in body:
            marker = next((marker for marker in markers if marker in body), None)
            if marker is None:
                raise RuntimeError(f"baseline {source} has no fixture insertion point in {markers!r}")
            atomic_file.write_text(source, body.replace(marker, marker + "\n" + hook, 1))
        if "fixture" in fixture:
            target = checkout / fixture["fixture"]
            target.parent.mkdir(parents=True, exist_ok=True)
            # A former location changes only where the fixture is installed;
            # its bytes always come from the current declared test source.
            atomic_file.write_text(target, fixture_body(locations[0]))
    rows = checkout / "crates/seeddesk-mutator/src/frontend/tests/chat_row_gallery.rs"
    body = rows.read_text()
    if "pub(super) fn gallery()" not in body:
        if "fn gallery()" not in body:
            raise RuntimeError("baseline has no chat-row gallery fixture")
        atomic_file.write_text(rows, body.replace("fn gallery()", "pub(super) fn gallery()", 1))


def render_baseline(checkout, destination, areas, app=None):
    # Sealed headless tests admit only their own checkout's .artifacts as a
    # picture output. Export after every renderer has finished, before the
    # disposable checkout is removed.
    local = checkout / ".artifacts" / "style-gallery"
    if app is None:
        render(checkout, local, areas, Choice("original", "Original"))
    else:
        render(checkout, local, areas, Choice("original", "Original"), app=app)
    destination.parent.mkdir(parents=True, exist_ok=True)
    shutil.move(str(local), str(destination))


def selected_app(identifier, root):
    """Resolve a built-in ID or an explicit repository/ID, without guessing paths."""
    if re.fullmatch(r"[a-z0-9][a-z0-9-]*", identifier) and (root / "apps" / identifier / "Cargo.toml").is_file():
        return "apps", identifier
    repositories = app_location.host_repositories()
    candidates = [(REPOSITORIES, f"{repository.name}/{app}")
                  for repository in repositories for app in app_location.repository_apps(repository)
                  if identifier in (app, f"{repository.name}/{app}")]
    if len(candidates) == 1:
        return candidates[0]
    if candidates:
        raise ValueError("APP is ambiguous; use repository/id: " + ", ".join(app for _, app in candidates))
    raise ValueError(f"Unknown gallery app {identifier!r}; use a built-in id or a configured repository/id")


def capture_source(root):
    """Record committed and dirty source identity without retaining source content."""
    revision = subprocess.check_output(["git", "rev-parse", "HEAD"], cwd=root, text=True).strip()
    digest = hashlib.sha256(subprocess.check_output(["git", "diff", "HEAD", "--binary"], cwd=root))
    for name in subprocess.check_output(["git", "ls-files", "--others", "--exclude-standard", "-z"], cwd=root).split(b"\0"):
        if name:
            path = root / os.fsdecode(name)
            digest.update(name + b"\0")
            if path.is_symlink():
                digest.update(b"link\0" + os.fsencode(os.readlink(path)) + b"\0")
            elif path.is_file():
                digest.update(path.stat().st_size.to_bytes(8, "little"))
                with path.open("rb") as source:
                    while chunk := source.read(1024 * 1024):
                        digest.update(chunk)
            else:
                digest.update(b"directory\0")
    return {"revision": revision, "worktree_sha256": digest.hexdigest()}


def capture_key(theme, review_only):
    theme_path = shipped_theme_path(theme.name, ROOT)
    source = theme.draft if theme.draft is not None else theme_path.read_bytes() if theme_path is not None else theme.name.encode()
    return {"theme": theme.name, "theme_sha256": hashlib.sha256(source).hexdigest(), "review_only": review_only}


def prepare_output(output, areas, theme, review_only, partial, app=None):
    """Replace selected scopes while keeping compatible captures (matching theme bytes and profiles,
    preserving per-capture source provenance); legacy galleries without provenance are replaced.
    """
    key = capture_key(theme, review_only)
    try:
        previous = json.loads((output / "captures.json").read_text())
    except (OSError, ValueError):
        previous = {}
    compatible = previous.get("schema") == 1 and previous.get("key") == key
    if output.exists() and not (partial and compatible):
        shutil.rmtree(output)
    output.mkdir(parents=True, exist_ok=True)
    captures = previous.get("scopes", {}) if partial and compatible else {}
    for area in areas:
        scope = f"{area}/{app}" if app is not None else area
        directory = output / scope
        if directory.exists():
            shutil.rmtree(directory)
        if app is None:
            captures = {name: value for name, value in captures.items() if name != area and not name.startswith(area + "/")}
        else:
            # A whole-apps capture must be split before one app is replaced,
            # so it cannot falsely claim that app still came from the old run.
            if area in captures:
                whole = captures.pop(area)
                children = (output / area).glob("*/*" if area == REPOSITORIES else "*")
                for child in children:
                    if child.is_dir():
                        captures[str(child.relative_to(output))] = whole
            captures.pop(scope, None)
            (output / area / f"{app}-no-window.txt").unlink(missing_ok=True)
        for suffix in ("contact.png", "contact.txt"):
            (output / f"{area}-{suffix}").unlink(missing_ok=True)
    # Derived reports describe this run; never leave an old comparison beside it.
    for pattern in ("index.html", "manifest.json", "failed.txt", "timings.*", "review*.png", "review*.txt", "comparison*", "*-difference.*", "*-side-by-side.*", "original-colours*"):
        for path in output.glob(pattern):
            path.unlink()
    shutil.rmtree(output / "against", ignore_errors=True)
    record = {"schema": 1, "key": key, "scopes": captures}
    atomic_file.write_text(output / "captures.json", json.dumps(record, indent=2) + "\n")
    return record


def recheck(output, areas, app=None):
    """Check retained probe frames using today's palette and content allowances."""
    try:
        manifest = json.loads((output / "manifest.json").read_text())
    except (OSError, ValueError):
        if os.environ.get("SEEDDESK_SDSCHEDULER_PLACED") or os.environ.get("SEEDDESK_JOB_ID"):
            raise SystemExit(
                f"No kept probe gallery at {output}; focused workers start from a Git snapshot without "
                ".artifacts/style-gallery/probe/. Run `make style-gallery CHECK_ONLY=1` directly in your "
                "checkout (without make focused) on the gallery exported by THEME=probe."
            ) from None
        raise SystemExit(
            f"No kept probe gallery at {output}; render it first with "
            "`make focused CMD='make style-gallery THEME=probe'`, then recheck directly in your checkout "
            "with `make style-gallery CHECK_ONLY=1`."
        ) from None
    if manifest.get("theme") != PROBE:
        raise SystemExit("CHECK_ONLY needs kept probe pictures")
    areas = tuple(area for area in own_areas(areas) if (output / area).is_dir())
    if not any(list((output / area / app if app else output / area).rglob("*.png")) for area in areas):
        raise SystemExit("No kept probe pictures in the selected areas or app")
    found = check_original_colours(output, areas, app=app)
    # Keep capture provenance, failures, timing and comparison evidence unchanged.
    index(output, manifest.get("areas", areas), [output / name for name in manifest.get("review", [])], Choice(PROBE, "Probe"), manifest.get("review_only", False))
    print(f"Rechecked kept probe pictures in {', '.join(areas)}; {finding_summary(found)}. See {output / 'original-colours.txt'}", flush=True)
    if found:
        raise SystemExit(1)


def main():
    parser = argparse.ArgumentParser(description=__doc__)
    chosen_theme = parser.add_mutually_exclusive_group()
    chosen_theme.add_argument("--theme", help="a theme this checkout provides; default original")
    chosen_theme.add_argument("--theme-file", type=Path, help="a draft theme file, drawn at run time without compiling anything")
    parser.add_argument("--theme-candidates", type=Path, help="explicit bounded candidate RepositoryThemes snapshot; --theme selects a qualified reference")
    parser.add_argument("--review-only", action="store_true", help="draw only what the review pictures show, with no contact sheets")
    parser.add_argument("--against")
    parser.add_argument("--area", choices=AREAS, action="append", help="diagnose one area; default is every area")
    parser.add_argument("--app", help="draw only this built-in id or configured repository/id")
    parser.add_argument("--check-only", action="store_true", help="recheck kept probe pictures with the current allow-list; render and compile nothing")
    args = parser.parse_args()
    try:
        theme = repository_choice(args.theme, args.theme_candidates) if args.theme_candidates else drafted(args.theme_file) if args.theme_file else chosen(args.theme or (PROBE if args.check_only else "original"))
    except ValueError as error:
        raise SystemExit(str(error)) from None
    if args.against and (theme.name != "original" or theme.draft is not None):
        raise SystemExit("AGAINST compares Original with a revision's Original; a baseline draws no other theme")
    if args.against and args.review_only:
        raise SystemExit("AGAINST compares every fixture in its selected areas; leave out REVIEW_ONLY")
    areas = tuple(dict.fromkeys(args.area or AREAS))
    app = None
    if args.app:
        try:
            if args.check_only:
                if not re.fullmatch(r"[a-z0-9][a-z0-9-]*", args.app):
                    raise ValueError("CHECK_ONLY checks SeedDesk's own pictures; APP needs a built-in id")
                area, app = "apps", args.app
            else:
                area, app = selected_app(args.app, ROOT)
        except ValueError as error:
            raise SystemExit(str(error)) from None
        if args.area and areas != (area,):
            raise SystemExit(f"APP={args.app} needs AREA={area}, or leave AREA out")
        areas = (area,)
        if args.review_only:
            raise SystemExit("APP draws an app's fixtures; leave out REVIEW_ONLY")
        if args.against and area == REPOSITORIES:
            raise SystemExit("AGAINST compares built-in apps; use app-frames for repository apps")
    if args.check_only and (theme.name != PROBE or theme.draft is not None or args.against or args.review_only):
        raise SystemExit("CHECK_ONLY rechecks THEME=probe; leave out AGAINST, REVIEW_ONLY and theme drafts")
    if args.check_only:
        recheck(ROOT / ".artifacts" / "style-gallery" / PROBE, areas, app)
        return
    if REPOSITORIES in areas:
        for finding in repository_compatibility.diagnostic_findings(ROOT).values():
            print(finding.line(diagnostic=True), flush=True)
    needs = review_needs(load_review()) if args.review_only else None
    output_name = f"repository-{hashlib.sha256(args.theme.encode()).hexdigest()[:16]}-{theme.name}" if args.theme_candidates else theme.name
    output = ROOT / ".artifacts" / "style-gallery" / output_name
    record = prepare_output(output, areas, theme, args.review_only, bool(args.area or args.app), app)
    source = capture_source(ROOT)
    failed = []
    try:
        render(ROOT, output, areas, theme, failed, needs, app=app)
    except DraftRefused as refusal:
        atomic_file.write_text(output / "failed.txt", f"{refusal}\n")
        raise SystemExit(f"{refusal}\nNothing was drawn under it; correct the file and run the gallery again.") from None
    for area in areas:
        scope = f"{area}/{app}" if app is not None else area
        provenance = {"seeddesk": source, "failed": [line for line in failed if line.startswith(area + ":")]}
        if area == REPOSITORIES:
            provenance["repositories"] = {repository.name: capture_source(repository.checkout) for repository in app_location.host_repositories()
                                          if (output / REPOSITORIES / repository.name).is_dir()}
        record["scopes"][scope] = provenance
    atomic_file.write_text(output / "captures.json", json.dumps(record, indent=2) + "\n")
    kept_areas = tuple(area for area in AREAS if (output / area).is_dir())
    retained_failures = sorted({line for capture in record["scopes"].values() for line in capture.get("failed", [])})
    atomic_file.write_text(output / "failed.txt", "".join(f"{line}\n" for line in retained_failures) or "Every captured area's fixtures passed.\n")
    found = check_original_colours(output, own_areas(kept_areas)) if theme.name == PROBE else []
    baseline = None
    if args.against:
        revision = subprocess.check_output(["git", "rev-parse", "--verify", "--end-of-options", f"{args.against}^{{commit}}"], cwd=ROOT, text=True).strip()
        target = ROOT / "target" / "style-gallery-checkouts"
        target.mkdir(parents=True, exist_ok=True)
        with tempfile.TemporaryDirectory(prefix=revision[:12] + "-", dir=target) as temporary:
            checkout = Path(temporary) / "SeedDesk"
            subprocess.run(["git", "clone", "--quiet", "--shared", "--no-checkout", str(ROOT), str(checkout)], cwd=ROOT, check=True)
            subprocess.run(["git", "checkout", "--quiet", "--detach", revision], cwd=checkout, check=True)
            install_fixtures(checkout)
            baseline = output / "against" / revision
            render_baseline(checkout, baseline, own_areas(areas), app=app)
            compare(baseline, output, output, own_areas(areas), app=app)
    with TIMINGS.step("review pictures"):
        pictures = review(output, theme)
        if baseline is not None:
            pictures += review(output, theme, against=baseline)
    index(output, kept_areas, pictures, theme, args.review_only)
    print(f"Style gallery: {output / 'index.html'} (diagnostic only)", flush=True)
    print("Review pictures to send the person: " + " ".join(str(path) for path in pictures), flush=True)
    notes = output / REPOSITORIES / "notes.txt"
    if notes.is_file():
        print("Asset repositories: " + notes.read_text().strip().replace("\n", "\nAsset repositories: "), flush=True)
    for line in retained_failures:
        print(f"Failed, so its pictures are incomplete: {line}", flush=True)
    if found:
        print(f"{finding_summary(found)} under the probe theme; see {output / 'original-colours.txt'}", flush=True)
    print(TIMINGS.write(output), flush=True)
    if found or retained_failures:
        raise SystemExit(1)


if __name__ == "__main__":
    main()
