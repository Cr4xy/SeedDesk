#!/usr/bin/env python3
"""Writes arithmetic WebP fixtures for src/picture/webp.rs and webp/{lossy,lossless}.rs and prints
libwebp reference data. webp-lossy-simple.webp calls libwebp directly with the fastest method
because Pillow omits loop-filter type and token partitions, and libwebp writes 1 partition at all
other methods.
"""

import ctypes
import ctypes.util
import io
import struct
from pathlib import Path

from PIL import Image


DIRECTORY = Path(__file__).resolve().parent


def art(x, y, width, height):
    """A colour sweep with a disc, stripes and a checkered corner: flat areas,
    gradients and hard edges, which between them use every kind of
    prediction a lossy encoder has."""
    cx, cy, radius = width * 2 // 3, height // 2, min(width, height) // 4
    if (x - cx) ** 2 + (y - cy) ** 2 <= radius * radius:
        return (250, 220, 40)
    if x < width // 4 and y > height // 2 and (x // 4 + y // 4) % 2 == 0:
        return (20, 20, 20)
    if (x + y) % 16 < 3 and x > width // 3:
        return (255, 255, 255)
    red = 255 * x // (width - 1)
    green = 255 * y // (height - 1)
    return (red, green, 255 - (red + green) // 2)


def picture(width, height, pixel, mode="RGB"):
    image = Image.new(mode, (width, height))
    image.putdata([pixel(x, y) for y in range(height) for x in range(width)])
    return image


def translucent(x, y, width, height):
    colour = art(x, y, width, height)
    if x < 24 and y < 16:
        alpha = 0
    elif (x - width // 4) ** 2 + (y - height // 2) ** 2 <= 100:
        alpha = 128
    elif y >= height - 10:
        alpha = 255 * x // (width - 1)
    else:
        alpha = 255
    return colour + (alpha,)


def few_colours(x, y, width, height):
    """Six colours, one of them half clear: a palette small enough to be
    packed two pixels to a byte."""
    colours = [(255, 0, 0, 255), (0, 128, 255, 255), (255, 255, 255, 255),
               (0, 0, 0, 255), (40, 200, 90, 128), (250, 220, 40, 255)]
    if (x - 40) ** 2 + (y - 24) ** 2 <= 144:
        return colours[5]
    if x < 16:
        return colours[(y // 6) % 2]
    if y < 8:
        return colours[2 + (x // 5) % 2]
    return colours[4] if (x // 8 + y // 8) % 2 else colours[3]


def lit(x, y, width, height):
    """A warm light across a cool shadow, its channels moving together as a
    photograph's do, which is what makes an encoder subtract green."""
    light = 60 + 150 * x // (width - 1) - 40 * y // (height - 1)
    if (x - width // 3) ** 2 + (y - height // 2) ** 2 <= (height // 3) ** 2:
        light += 50
    red, green, blue = light + 25, light, light - 30 + (x * y) % 7
    alpha = 255 if y < height - 12 else 255 * x // (width - 1)
    return tuple(max(0, min(255, channel)) for channel in (red, green, blue)) + (alpha,)


def quarters(x, y, width, height):
    """Four quarters drawn four ways, so that no one set of prefix codes
    suits the whole picture and the encoder switches between sets."""
    if x < width // 2 and y < height // 2:
        return lit(x, y, width, height)
    if y < height // 2:
        return translucent(x, y, width, height)
    if x < width // 2:
        return few_colours(x, y, width, height)
    value = (x * 37 + y * 91) % 256
    return (value, (value * 3) % 256, 255 - value, 255)


def save(image, name, **options):
    image.save(DIRECTORY / name, "WEBP", **options)


def chunk(name, data):
    padding = b"\0" if len(data) % 2 else b""
    return name + struct.pack("<I", len(data)) + data + padding


def chunks(riff):
    found, at = [], 12
    while at + 8 <= len(riff):
        name, size = riff[at:at + 4], struct.unpack("<I", riff[at + 4:at + 8])[0]
        found.append((name, riff[at + 8:at + 8 + size]))
        at += 8 + size + size % 2
    return found


def still(image, **options):
    """The image chunks of one still WebP Pillow writes, ready to be placed
    in an animation frame."""
    buffer = io.BytesIO()
    image.save(buffer, "WEBP", **options)
    return b"".join(chunk(name, data) for name, data in chunks(buffer.getvalue())
                    if name in (b"ALPH", b"VP8 ", b"VP8L"))


def u24(value):
    return struct.pack("<I", value)[:3]


def animation(name, width, height, frames):
    """Two frames assembled by hand, so the first one can sit at an offset
    on its canvas, which an encoder only chooses when it feels like it.
    The background colour is opaque white, which a reader ignores."""
    body = chunk(b"VP8X", bytes([0x12, 0, 0, 0]) + u24(width - 1) + u24(height - 1))
    body += chunk(b"ANIM", bytes([255, 255, 255, 255]) + struct.pack("<H", 0))
    for left, top, image, options in frames:
        header = (u24(left // 2) + u24(top // 2) + u24(image.width - 1) + u24(image.height - 1)
                  + u24(100) + bytes([0x02]))
        body += chunk(b"ANMF", header + still(image, **options))
    riff = b"RIFF" + struct.pack("<I", 4 + len(body)) + b"WEBP" + body
    (DIRECTORY / name).write_bytes(riff)  # atomic-write: exempt a generator run by hand; nothing reads its output while it runs


class Config(ctypes.Structure):
    _fields_ = [(field, ctypes.c_float if field in ("quality", "target_PSNR") else ctypes.c_int)
                for field in ("lossless quality method image_hint target_size target_PSNR segments "
                              "sns_strength filter_strength filter_sharpness filter_type autofilter "
                              "alpha_compression alpha_filtering alpha_quality pass show_compressed "
                              "preprocessing partitions partition_limit emulate_jpeg_size "
                              "thread_level low_memory near_lossless exact use_delta_palette "
                              "use_sharp_yuv qmin qmax").split()]


class Writer(ctypes.Structure):
    _fields_ = [("mem", ctypes.POINTER(ctypes.c_uint8)), ("size", ctypes.c_size_t),
                ("max_size", ctypes.c_size_t), ("pad", ctypes.c_uint32 * 1)]


class Picture(ctypes.Structure):
    _fields_ = [("use_argb", ctypes.c_int), ("colorspace", ctypes.c_int), ("width", ctypes.c_int),
                ("height", ctypes.c_int), ("y", ctypes.c_void_p), ("u", ctypes.c_void_p),
                ("v", ctypes.c_void_p), ("y_stride", ctypes.c_int), ("uv_stride", ctypes.c_int),
                ("a", ctypes.c_void_p), ("a_stride", ctypes.c_int), ("pad1", ctypes.c_uint32 * 2),
                ("argb", ctypes.c_void_p), ("argb_stride", ctypes.c_int), ("pad2", ctypes.c_uint32 * 3),
                ("writer", ctypes.c_void_p), ("custom_ptr", ctypes.c_void_p),
                ("extra_info_type", ctypes.c_int), ("extra_info", ctypes.c_void_p),
                ("stats", ctypes.c_void_p), ("error_code", ctypes.c_int),
                ("progress_hook", ctypes.c_void_p), ("user_data", ctypes.c_void_p),
                ("pad3", ctypes.c_uint32 * 3), ("pad4", ctypes.c_void_p), ("pad5", ctypes.c_void_p),
                ("pad6", ctypes.c_uint32 * 8), ("memory_", ctypes.c_void_p),
                ("memory_argb_", ctypes.c_void_p), ("pad7", ctypes.c_void_p * 2)]


def libwebp_lossy(image, name, **settings):
    library = ctypes.CDLL(ctypes.util.find_library("webp") or "libwebp.so.7")
    abi = 0x020f
    config = Config()
    assert library.WebPConfigInitInternal(ctypes.byref(config), 0, ctypes.c_float(80.0), abi)
    for field, value in settings.items():
        setattr(config, field, value)
    assert library.WebPValidateConfig(ctypes.byref(config))
    target = Picture()
    assert library.WebPPictureInitInternal(ctypes.byref(target), abi)
    target.width, target.height = image.width, image.height
    rgb = image.tobytes()
    assert library.WebPPictureImportRGB(ctypes.byref(target), rgb, image.width * 3)
    writer = Writer()
    library.WebPMemoryWriterInit(ctypes.byref(writer))
    target.writer = ctypes.cast(library.WebPMemoryWrite, ctypes.c_void_p)
    target.custom_ptr = ctypes.cast(ctypes.byref(writer), ctypes.c_void_p)
    assert library.WebPEncode(ctypes.byref(config), ctypes.byref(target)), target.error_code
    data = ctypes.string_at(writer.mem, writer.size)
    library.WebPMemoryWriterClear(ctypes.byref(writer))
    library.WebPPictureFree(ctypes.byref(target))
    (DIRECTORY / name).write_bytes(data)  # atomic-write: exempt a generator run by hand; nothing reads its output while it runs


def argb(pixel):
    red, green, blue, alpha = pixel
    return (alpha << 24) | (red << 16) | (green << 8) | blue


def fnv(image):
    value = 0xcbf29ce484222325
    for red, green, blue, alpha in image.getdata():
        for byte in (alpha, red, green, blue):
            value = ((value ^ byte) * 0x100000001b3) & 0xffffffffffffffff
    return value


def reference(name):
    image = Image.open(DIRECTORY / name)
    image.seek(0)
    return image.convert("RGBA")


def exact(name, constant, spots):
    image = reference(name)
    print(f"    /// `{name}`, {image.width} by {image.height}, as Pillow/libwebp decodes it.")
    print(f"    const {constant}: Reference = Reference {{")
    print(f"        width: {image.width},")
    print(f"        height: {image.height},")
    print(f"        hash: 0x{fnv(image):016x},")
    print("        spots: &[")
    for x, y in spots:
        print(f"            ({x}, {y}, 0x{argb(image.getpixel((x, y))):08x}),")
    print("        ],")
    print("    };")


def cells(name, constant):
    image = reference(name)
    width, height = image.size
    print(f"    /// `{name}`, {width} by {height}, as Pillow/libwebp decodes it.")
    print(f"    const {constant}: [[u8; 4]; 64] = [")
    for row in range(8):
        for column in range(8):
            pixels = [image.getpixel((x, y))
                      for y in range(row * height // 8, (row + 1) * height // 8)
                      for x in range(column * width // 8, (column + 1) * width // 8)]
            cell = [sum(pixel[channel] for pixel in pixels) // len(pixels) for channel in range(4)]
            print(f"        {cell},")
    print("    ];")


def main():
    save(picture(96, 64, lambda x, y: art(x, y, 96, 64)), "webp-lossy.webp", quality=80)
    save(picture(90, 60, lambda x, y: translucent(x, y, 90, 60), "RGBA"), "webp-lossy-alpha.webp",
         quality=80)
    libwebp_lossy(picture(75, 85, lambda x, y: art(x, y, 75, 85)), "webp-lossy-simple.webp",
                  method=0, quality=30, filter_type=0, filter_strength=100, autofilter=0,
                  filter_sharpness=5, partitions=2, segments=1)
    save(picture(128, 96, lambda x, y: quarters(x, y, 128, 96), "RGBA"), "webp-lossless.webp",
         lossless=True)
    save(picture(64, 48, lambda x, y: few_colours(x, y, 64, 48), "RGBA"), "webp-lossless-palette.webp",
         lossless=True)
    animation("webp-animated.webp", 64, 48, [
        (10, 8, picture(32, 24, lambda x, y: few_colours(x + 20, y, 64, 48), "RGBA"), {"lossless": True}),
        (0, 0, picture(64, 48, lambda x, y: art(63 - x, y, 64, 48)), {"quality": 80}),
    ])

    cells("webp-lossy.webp", "LOSSY_CELLS")
    cells("webp-lossy-alpha.webp", "LOSSY_ALPHA_CELLS")
    cells("webp-lossy-simple.webp", "LOSSY_SIMPLE_CELLS")
    exact("webp-lossless.webp", "LOSSLESS", [(0, 0), (100, 10), (20, 70), (127, 95), (30, 20)])
    exact("webp-lossless-palette.webp", "PALETTE", [(0, 0), (20, 2), (40, 24), (63, 47), (30, 30)])
    exact("webp-animated.webp", "ANIMATED", [(0, 0), (10, 8), (41, 31), (42, 32), (25, 20)])


if __name__ == "__main__":
    main()
