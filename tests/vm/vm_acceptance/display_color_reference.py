"""Synthetic SDR monitor fixtures and double-precision XYZ/LMS + quantized TRC oracle; must not read
broker matrices, shaders, or captures, and is valid only for opaque constant interiors.
"""
from bisect import bisect_left
from dataclasses import dataclass
from functools import lru_cache
import hashlib
import math
import struct


_D65 = (.95047, 1.0, 1.08883)
_D50 = (.9642, 1.0, .8249)
_SRGB_XYZ = ((.4124564, .3575761, .1804375),
             (.2126729, .7151522, .0721750),
             (.0193339, .1191920, .9503041))
_ADOBE_XYZ = ((.5767309, .1855540, .1881852),
              (.2973769, .6273491, .0752741),
              (.0270343, .0706872, .9911085))
_BRADFORD = ((.8951, .2664, -.1614),
             (-.7502, 1.7135, .0367),
             (.0389, -.0685, 1.0296))
# 4000 K on the same published Planckian-locus approximation as the policy.
# Retain the independent xy reference instead of reimplementing that policy.
_WHITE_4000_XY = (.3805283390625, .37673356643812816)


def _dot(matrix, vector):
    return tuple(sum(a * b for a, b in zip(row, vector)) for row in matrix)


def _inverse(matrix):
    rows = [list(row) + [float(i == j) for j in range(3)]
            for i, row in enumerate(matrix)]
    for col in range(3):
        pivot = max(range(col, 3), key=lambda row: abs(rows[row][col]))
        rows[col], rows[pivot] = rows[pivot], rows[col]
        divisor = rows[col][col]
        if abs(divisor) < 1e-12:
            raise ValueError("singular reference matrix")
        rows[col] = [value / divisor for value in rows[col]]
        for row in range(3):
            if row != col:
                factor = rows[row][col]
                rows[row] = [a - factor * b for a, b in zip(rows[row], rows[col])]
    return tuple(tuple(row[3:]) for row in rows)


def _adapt(xyz, source_white, target_white):
    source, target = _dot(_BRADFORD, source_white), _dot(_BRADFORD, target_white)
    lms = _dot(_BRADFORD, xyz)
    return _dot(_inverse(_BRADFORD),
                tuple(value * destination / origin
                      for value, destination, origin in zip(lms, target, source)))


def _fixed(value):
    return struct.pack(">i", round(value * 65536))


def _xyz_tag(vector):
    return b"XYZ \0\0\0\0" + b"".join(_fixed(value) for value in vector)


@dataclass(frozen=True)
class MonitorProfileReference:
    name: str
    icc: bytes
    device_to_d50: tuple[tuple[float, ...], ...]
    gamma: tuple[float, ...]
    calibration: tuple[float, ...]

    @property
    def fingerprint(self):
        return hashlib.sha256(self.icc).hexdigest()


def _profile(name, native_matrix, gamma_fixed, calibration_max):
    columns = [tuple(native_matrix[row][column] for row in range(3))
               for column in range(3)]
    adapted = [_adapt(column, _D65, _D50) for column in columns]
    tags = [(b"wtpt", _xyz_tag(_D50))]
    tags += [(signature, _xyz_tag(column))
             for signature, column in zip((b"rXYZ", b"gXYZ", b"bXYZ"), adapted)]
    tags += [(signature, b"curv\0\0\0\0" + struct.pack(">IH", 1, gamma))
             for signature, gamma in zip((b"rTRC", b"gTRC", b"bTRC"), gamma_fixed)]
    text = name.encode("utf-16-be")
    tags.append((b"desc", b"mluc\0\0\0\0" + struct.pack(">II", 1, 12)
                 + b"enUS" + struct.pack(">II", len(text), 28) + text))
    tags.append((b"cprt", b"text\0\0\0\0SeedDesk original deterministic fixture\0"))
    tags.append((b"vcgt", b"vcgt\0\0\0\0" + struct.pack(">IHHH", 0, 3, 2, 2)
                 + b"".join(struct.pack(">HH", 0, maximum) for maximum in calibration_max)))
    header = bytearray(128)
    header[8:12] = bytes((4, 0x30, 0, 0))
    header[12:24] = b"mntrRGB XYZ "
    header[24:36] = struct.pack(">6H", 2026, 1, 1, 0, 0, 0)
    header[36:40] = b"acsp"
    header[64:68] = struct.pack(">I", 1)  # media-relative colorimetric
    header[68:80] = b"".join(_fixed(value) for value in _D50)
    directory, payload = bytearray(), bytearray()
    start = 132 + len(tags) * 12
    for signature, data in tags:
        directory.extend(signature + struct.pack(">II", start + len(payload), len(data)))
        payload.extend(data)
        payload.extend(bytes((-len(payload)) % 4))
    icc = header + struct.pack(">I", len(tags)) + directory + payload
    struct.pack_into(">I", icc, 0, len(icc))
    # The oracle describes the actual signed 16.16 columns in these bytes.
    matrix = tuple(tuple(round(adapted[column][row] * 65536) / 65536
                         for column in range(3)) for row in range(3))
    return MonitorProfileReference(name, bytes(icc), matrix,
        tuple(value / 256 for value in gamma_fixed),
        tuple(value / 65535 for value in calibration_max))


@lru_cache(maxsize=1)
def monitor_profiles():
    return (_profile("SeedDesk SDR reference A", _SRGB_XYZ, (512, 512, 512),
                     (65535, 62000, 65535)),
            _profile("SeedDesk SDR reference B", _ADOBE_XYZ, (576, 512, 640),
                     (60000, 65535, 54000)))


def _perceptual(rgb, luminance):
    """Intersect ray from destination neutral Y with unit RGB cube (neutral-axis compression, not
    ICC perceptual tables); fixtures have D50-adapted columns without `chad`, so Y weights come from
    the stored PCS matrix rather than D65.
    """
    if all(0 <= value <= 1 for value in rgb):
        return rgb
    neutral = max(0, min(1, sum(y * value for y, value in zip(luminance, rgb)) / sum(luminance)))
    limits = [1.0]
    for value in rgb:
        delta = value - neutral
        if delta:
            limits.append(((1 if delta > 0 else 0) - neutral) / delta)
    distance = min(limits)
    return tuple(max(0, min(1, neutral + distance * (value - neutral))) for value in rgb)


@lru_cache(maxsize=4)
def _forward_curve(gamma):
    """Sample analytic TRC at 4096 UNORM16 knots (`None` = IEC sRGB piecewise EOTF; numbers = u8.8
    exponents matching frozen ICC bytes), generated independently of product compiler/shader
    resources.
    """
    samples = []
    for knot in range(4096):
        x = knot / 4095
        value = (x / 12.92 if x <= .04045 else ((x + .055) / 1.055) ** 2.4) if gamma is None else x ** gamma
        samples.append(math.floor(value * 65535 + .5))
    return tuple(samples)


def _encode(linear, gamma):
    """Compute lower generalized inverse by searching the forward quantized curve and interpolating
    the preceding segment; preserves plateaus near black where analytical or uniform inverses
    diverge.
    """
    samples = _forward_curve(gamma)
    light = max(0, min(1, linear)) * 65535
    if light <= samples[0]:
        return 0.0
    if light >= samples[-1]:
        return 1.0
    right = bisect_left(samples, light)
    fraction = (light - samples[right - 1]) / (samples[right] - samples[right - 1])
    return (right - 1 + fraction) / (len(samples) - 1)


def expected_pixel(rgb, *, profile=None, night_light=False):
    if (len(rgb) != 3 or any(type(value) is not int or not 0 <= value <= 255 for value in rgb)
            or type(night_light) is not bool
            or (profile is not None and type(profile) is not MonitorProfileReference)):
        raise ValueError("one opaque bounded RGB pixel and an explicit SDR reference are required")
    encoded = tuple(value / 255 for value in rgb)
    linear = tuple(value / 12.92 if value <= .04045 else ((value + .055) / 1.055) ** 2.4
                   for value in encoded)
    xyz = _dot(_SRGB_XYZ, linear)
    if night_light:
        x, y = _WHITE_4000_XY
        white = (x / y, 1.0, (1 - x - y) / y)
        # Scale adapted XYZ by `peak` before gamut mapping so reference white fits SDR with one
        # common multiplier preserving chromaticity, derived from the XYZ/LMS oracle rather than
        # quantized product matrices.
        adapted_white = _adapt(_dot(_SRGB_XYZ, (1, 1, 1)), _D65, white)
        peak = max(1, *_dot(_inverse(_SRGB_XYZ), adapted_white))
        xyz = tuple(value / peak for value in _adapt(xyz, _D65, white))
    if profile is None:
        destination = _perceptual(_dot(_inverse(_SRGB_XYZ), xyz), _SRGB_XYZ[1])
        output = tuple(_encode(value, None) for value in destination)
    else:
        destination = _perceptual(_dot(_inverse(profile.device_to_d50), _adapt(xyz, _D65, _D50)),
                                  profile.device_to_d50[1])
        output = tuple(_encode(value, gamma) * gain
                       for value, gamma, gain in zip(destination, profile.gamma, profile.calibration))
    return tuple(round(max(0, min(1, value)) * 255) for value in output)
