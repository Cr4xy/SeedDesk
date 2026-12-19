#!/usr/bin/env python3
"""Read-only audio audit for exported theme sound WAV files.

Inspects WAVs exported under `.artifacts/theme-sounds/<theme>/` (or any
explicit directory or single WAV file) using only the Python standard library
and the repository's own PNG/atomic-write helpers.

For each directory it:
- groups byte-identical seeds by exact SHA-256 digest;
- reports per-unique-sound duration, sample rate, channel count, peak dBFS,
  full-scale clipping count, RMS level, DC offset, start/end boundary step
  amplitudes (click/pop check), low/mid/high spectral energy distribution and
  spectral centroid;
- optionally renders a compact spectrogram contact-sheet PNG (`--spectrogram`)
  so vision-capable chats can inspect spectra visually and optionally share
  them through the picture portal.

Exit codes:
- 0: all WAVs were read and audited (warnings are reported in output);
- 1: missing path, no WAV files found, corrupt/unsupported WAV or I/O error;
- 2: `--strict` was given and at least one sound raised an audit warning.
"""

from __future__ import annotations

import argparse
from array import array
from dataclasses import dataclass
import hashlib
import io
import json
import math
import os
from pathlib import Path
import re
import struct
import sys
from typing import Sequence
import wave

ROOT = Path(__file__).resolve().parents[1]
SCRIPTS = Path(__file__).resolve().parent
if os.fspath(SCRIPTS) not in sys.path:
    sys.path.insert(0, os.fspath(SCRIPTS))

import style_gallery  # noqa: E402

SCHEMA = 1
DEFAULT_EXPORT_DIR = Path(".artifacts/theme-sounds")
SEED_STEM = re.compile(r"^(?P<base>.+)-(?P<seed>[0-9]+)\.wav\Z")

FFT_SIZE = 1024
SPECTROGRAM_FRAMES = 48
LOW_BAND_HZ = 300.0
HIGH_BAND_HZ = 2500.0

BOUNDARY_STEP_THRESHOLD = 0.02
DC_OFFSET_THRESHOLD = 0.01
SILENT_PEAK_LINEAR = 1e-4
QUIET_PEAK_DBFS = -40.0

SPECTROGRAM_MIN_DB = -90.0
SPECTROGRAM_MAX_DB = 0.0
SPECTROGRAM_MIN_HZ = 50.0
SPECTROGRAM_MAX_HZ = 16000.0

# Magma-inspired perceptual colour stops for spectrogram dBFS rendering.
_COLOUR_STOPS: tuple[tuple[float, tuple[int, int, int]], ...] = (
    (0.00, (12, 12, 22)),
    (0.22, (54, 18, 86)),
    (0.45, (148, 38, 108)),
    (0.68, (226, 98, 52)),
    (0.88, (250, 196, 72)),
    (1.00, (252, 250, 212)),
)

_BIT_REVERSE_CACHE: dict[int, tuple[int, ...]] = {}
_TWIDDLE_CACHE: dict[int, tuple[tuple[complex, ...], ...]] = {}
_UNPACK_TWIDDLE_CACHE: dict[int, tuple[complex, ...]] = {}
_HANN_CACHE: dict[int, tuple[float, ...]] = {}


class AuditError(RuntimeError):
    """Input directory or WAV file could not be read or decoded."""


@dataclass(frozen=True)
class DecodedWav:
    channels: int
    sample_rate: int
    sample_width: int
    frame_count: int
    samples: array
    full_scale: float
    clip_limit: int


@dataclass(frozen=True)
class SpectralMetrics:
    low_pct: float
    mid_pct: float
    high_pct: float
    centroid_hz: float
    columns_db: tuple[tuple[float, ...], ...] = ()
    bin_hz: float = 0.0


@dataclass(frozen=True)
class SoundGroupAudit:
    sha256: str
    label: str
    files: tuple[str, ...]
    channels: int
    sample_rate: int
    sample_width: int
    frame_count: int
    duration_ms: float
    peak_linear: float
    peak_dbfs: float | None
    clip_samples: int
    rms_linear: float
    rms_dbfs: float | None
    dc_offset: float
    dc_offsets_by_channel: tuple[float, ...]
    start_edge: float
    end_edge: float
    start_step: float
    end_step: float
    spectral: SpectralMetrics
    warnings: tuple[str, ...]
    warning_codes: tuple[str, ...]


@dataclass(frozen=True)
class AuditReport:
    target: Path
    file_count: int
    groups: tuple[SoundGroupAudit, ...]
    spectrogram: Path | None = None

    @property
    def unique_count(self) -> int:
        return len(self.groups)

    @property
    def duplicate_groups(self) -> tuple[SoundGroupAudit, ...]:
        return tuple(group for group in self.groups if len(group.files) > 1)

    @property
    def warning_count(self) -> int:
        return sum(len(group.warnings) for group in self.groups)


def _bit_reverse(size: int) -> tuple[int, ...]:
    cached = _BIT_REVERSE_CACHE.get(size)
    if cached is not None:
        return cached
    bits = size.bit_length() - 1
    table = []
    for index in range(size):
        rev = 0
        value = index
        for _ in range(bits):
            rev = (rev << 1) | (value & 1)
            value >>= 1
        table.append(rev)
    result = tuple(table)
    _BIT_REVERSE_CACHE[size] = result
    return result


def _stage_twiddles(size: int) -> tuple[tuple[complex, ...], ...]:
    cached = _TWIDDLE_CACHE.get(size)
    if cached is not None:
        return cached
    stages = []
    half = 1
    while half < size:
        step = -math.pi / half
        stages.append(tuple(complex(math.cos(step * k), math.sin(step * k)) for k in range(half)))
        half <<= 1
    result = tuple(stages)
    _TWIDDLE_CACHE[size] = result
    return result


def _unpack_twiddles(half: int) -> tuple[complex, ...]:
    cached = _UNPACK_TWIDDLE_CACHE.get(half)
    if cached is not None:
        return cached
    step = -math.pi / half
    result = tuple(complex(math.cos(step * k), math.sin(step * k)) for k in range(half))
    _UNPACK_TWIDDLE_CACHE[half] = result
    return result


def _hann_window(length: int) -> tuple[float, ...]:
    cached = _HANN_CACHE.get(length)
    if cached is not None:
        return cached
    if length <= 1:
        result = (1.0,) * length
    else:
        # Periodic-centered Hann window so even tiny 2-sample clips keep energy.
        factor = 2.0 * math.pi / length
        result = tuple(0.5 * (1.0 - math.cos(factor * (i + 0.5))) for i in range(length))
    _HANN_CACHE[length] = result
    return result


def _fft_complex(values: Sequence[complex]) -> list[complex]:
    """Iterative radix-2 Cooley-Tukey FFT for a power-of-two complex sequence."""
    size = len(values)
    if size == 0 or (size & (size - 1)) != 0:
        raise ValueError(f"FFT length must be a positive power of two, got {size}")
    rev = _bit_reverse(size)
    buf = [values[rev[i]] for i in range(size)]
    half = 1
    for twiddles in _stage_twiddles(size):
        step = half << 1
        for start in range(0, size, step):
            for k in range(half):
                even = buf[start + k]
                odd = buf[start + k + half] * twiddles[k]
                buf[start + k] = even + odd
                buf[start + k + half] = even - odd
        half = step
    return buf


def real_fft_power(samples: Sequence[float]) -> list[float]:
    """Return one-sided squared magnitudes |X[k]|^2 for k = 0..N//2 of a real signal.

    Packs an even power-of-two real input of length N into an N/2-point complex
    FFT to halve pure-Python runtime while preserving exact radix-2 DFT values.
    """
    size = len(samples)
    if size < 2 or (size & (size - 1)) != 0:
        raise ValueError(f"real FFT length must be a power of two >= 2, got {size}")
    half = size >> 1
    packed = [complex(samples[2 * i], samples[2 * i + 1]) for i in range(half)]
    spectrum = _fft_complex(packed)
    twiddles = _unpack_twiddles(half)

    power = [0.0] * (half + 1)
    z0 = spectrum[0]
    dc = z0.real + z0.imag
    nyq = z0.real - z0.imag
    power[0] = dc * dc
    power[half] = nyq * nyq

    quarter = half >> 1
    for k in range(1, quarter + 1):
        zk = spectrum[k]
        zn = spectrum[half - k].conjugate()
        even = 0.5 * (zk + zn)
        odd = -0.5j * (zk - zn)
        tw = twiddles[k] * odd
        xk = even + tw
        power[k] = xk.real * xk.real + xk.imag * xk.imag
        if k != half - k:
            xmk = (even - tw).conjugate()
            power[half - k] = xmk.real * xmk.real + xmk.imag * xmk.imag
    return power


def _clean_round(value: float, digits: int) -> float:
    rounded = round(value, digits)
    return 0.0 if rounded == 0.0 else rounded


def _linear_to_dbfs(value: float) -> float | None:
    if value <= 0.0:
        return None
    return 20.0 * math.log10(value)


def _sum_squares(values: array) -> int:
    if hasattr(math, "sumprod"):
        return int(math.sumprod(values, values))
    return sum(v * v for v in values)


def decode_wav_bytes(raw: bytes, name: str = "<memory>") -> DecodedWav:
    """Decode an uncompressed PCM WAV byte string into signed integer samples."""
    try:
        with wave.open(io.BytesIO(raw), "rb") as reader:
            channels = reader.getnchannels()
            sample_rate = reader.getframerate()
            sample_width = reader.getsampwidth()
            frame_count = reader.getnframes()
            comptype = reader.getcomptype()
            pcm_bytes = reader.readframes(frame_count)
    except (wave.Error, EOFError, OSError, struct.error) as error:
        raise AuditError(f"{name}: unreadable WAV ({error})") from None

    if comptype != "NONE":
        raise AuditError(f"{name}: unsupported WAV compression {comptype!r}")
    if channels <= 0 or sample_rate <= 0:
        raise AuditError(f"{name}: invalid WAV format ({channels} ch, {sample_rate} Hz)")
    if sample_width not in (1, 2, 3, 4):
        raise AuditError(f"{name}: unsupported sample width {sample_width * 8}-bit")

    expected_bytes = frame_count * channels * sample_width
    if len(pcm_bytes) != expected_bytes:
        raise AuditError(
            f"{name}: truncated WAV data (expected {expected_bytes} bytes, got {len(pcm_bytes)})"
        )

    if sample_width == 2:
        samples = array("h")
        samples.frombytes(pcm_bytes)
        if sys.byteorder == "big":
            samples.byteswap()
        return DecodedWav(channels, sample_rate, sample_width, frame_count, samples, 32768.0, 32767)

    if sample_width == 1:
        raw_u8 = array("B")
        raw_u8.frombytes(pcm_bytes)
        samples = array("h", (value - 128 for value in raw_u8))
        return DecodedWav(channels, sample_rate, sample_width, frame_count, samples, 128.0, 127)

    if sample_width == 3:
        total = frame_count * channels
        samples = array("i")
        for offset in range(0, total * 3, 3):
            b0, b1, b2 = pcm_bytes[offset], pcm_bytes[offset + 1], pcm_bytes[offset + 2]
            val = b0 | (b1 << 8) | (b2 << 16)
            if val & 0x800000:
                val -= 0x1000000
            samples.append(val)
        return DecodedWav(channels, sample_rate, sample_width, frame_count, samples, 8388608.0, 8388607)

    samples = array("i")
    samples.frombytes(pcm_bytes)
    if sys.byteorder == "big":
        samples.byteswap()
    return DecodedWav(channels, sample_rate, sample_width, frame_count, samples, 2147483648.0, 2147483647)


def _sample_window_starts(frame_count: int, window_size: int, max_frames: int) -> list[int]:
    if frame_count <= 0:
        return []
    if frame_count <= window_size:
        return [0]
    span = frame_count - window_size
    hop = window_size // 2
    if span <= hop * (max_frames - 1):
        starts = list(range(0, span + 1, hop))
        if starts[-1] != span:
            starts.append(span)
        return starts
    if max_frames <= 1:
        return [0]
    return [int(round(index * span / (max_frames - 1))) for index in range(max_frames)]


def _frame_power_spectrum(
    decoded: DecodedWav,
    start_frame: int,
    fft_size: int,
) -> list[float]:
    """Compute channel-averaged dBFS-calibrated one-sided power spectrum at `start_frame`."""
    available = min(fft_size, decoded.frame_count - start_frame)
    window = _hann_window(available)
    window_sum = sum(window)
    inv_scale = 1.0 / decoded.full_scale
    norm_factor = 4.0 / (window_sum * window_sum) if window_sum > 0.0 else 0.0

    channels = decoded.channels
    samples = decoded.samples
    half_plus_one = (fft_size >> 1) + 1
    accum = [0.0] * half_plus_one
    end_index = (start_frame + available) * channels

    for ch in range(channels):
        slice_start = start_frame * channels + ch
        ch_slice = samples[slice_start:end_index:channels]
        buf = [0.0] * fft_size
        for i in range(available):
            buf[i] = ch_slice[i] * inv_scale * window[i]
        power = real_fft_power(buf)
        for k in range(half_plus_one):
            accum[k] += power[k]

    scale = norm_factor / channels
    return [value * scale for value in accum]


def _analyze_spectrum(decoded: DecodedWav, peak_frame: int, want_columns: bool) -> SpectralMetrics:
    if decoded.frame_count == 0:
        return SpectralMetrics(0.0, 0.0, 0.0, 0.0, (), 0.0)

    fft_size = FFT_SIZE
    bin_hz = decoded.sample_rate / fft_size
    starts = _sample_window_starts(decoded.frame_count, fft_size, SPECTROGRAM_FRAMES)

    # Also cover the global peak frame for summary stats in case a short click sits
    # between evenly spaced spectrogram slices on a long recording.
    extra_peak_start: int | None = None
    if decoded.frame_count > fft_size and not any(s <= peak_frame < s + fft_size for s in starts):
        extra_peak_start = max(0, min(decoded.frame_count - fft_size, peak_frame - fft_size // 2))

    half_plus_one = (fft_size >> 1) + 1
    avg_power = [0.0] * half_plus_one
    columns_db: list[tuple[float, ...]] = []

    for start in starts:
        power = _frame_power_spectrum(decoded, start, fft_size)
        for k in range(1, half_plus_one):
            avg_power[k] += power[k]
        if want_columns:
            columns_db.append(
                tuple(
                    10.0 * math.log10(value) if value > 1e-12 else SPECTROGRAM_MIN_DB
                    for value in power[1:]
                )
            )

    summary_count = len(starts)
    if extra_peak_start is not None:
        power = _frame_power_spectrum(decoded, extra_peak_start, fft_size)
        for k in range(1, half_plus_one):
            avg_power[k] += power[k]
        summary_count += 1

    if summary_count > 0:
        inv_n = 1.0 / summary_count
        avg_power = [value * inv_n for value in avg_power]

    low_e = mid_e = high_e = 0.0
    mag_sum = weighted_freq = 0.0
    for k in range(1, half_plus_one):
        freq = k * bin_hz
        energy = avg_power[k]
        if freq < LOW_BAND_HZ:
            low_e += energy
        elif freq < HIGH_BAND_HZ:
            mid_e += energy
        else:
            high_e += energy
        if energy > 0.0:
            mag = math.sqrt(energy)
            mag_sum += mag
            weighted_freq += freq * mag

    total_e = low_e + mid_e + high_e
    if total_e > 0.0:
        low_pct = 100.0 * low_e / total_e
        mid_pct = 100.0 * mid_e / total_e
        high_pct = 100.0 * high_e / total_e
    else:
        low_pct = mid_pct = high_pct = 0.0
    centroid_hz = weighted_freq / mag_sum if mag_sum > 0.0 else 0.0

    return SpectralMetrics(
        low_pct=round(low_pct, 1),
        mid_pct=round(mid_pct, 1),
        high_pct=round(high_pct, 1),
        centroid_hz=round(centroid_hz, 1),
        columns_db=tuple(columns_db),
        bin_hz=bin_hz,
    )


def compact_group_label(files: Sequence[str]) -> str:
    """Compact human-readable label for a group of byte-identical WAV paths."""
    if len(files) == 1:
        return files[0]
    parsed = [SEED_STEM.match(name) for name in files]
    if all(match is not None for match in parsed):
        bases = {match.group("base") for match in parsed if match is not None}
        if len(bases) == 1:
            base = next(iter(bases))
            seeds = sorted(
                (match.group("seed") for match in parsed if match is not None),
                key=lambda s: (int(s), s),
            )
            return f"{base}-{{{','.join(seeds)}}}.wav"
    return f"{files[0]} (+{len(files) - 1} identical)"


def analyze_group(
    sha256: str,
    files: Sequence[str],
    raw: bytes,
    *,
    want_spectrogram: bool = False,
) -> SoundGroupAudit:
    """Analyze one unique WAV payload representing one or more identical files."""
    files_tuple = tuple(files)
    label = compact_group_label(files_tuple)
    decoded = decode_wav_bytes(raw, files_tuple[0])
    channels = decoded.channels
    frame_count = decoded.frame_count
    samples = decoded.samples
    full_scale = decoded.full_scale
    clip_limit = decoded.clip_limit
    duration_ms = (frame_count / decoded.sample_rate) * 1000.0

    if frame_count == 0:
        peak_linear = 0.0
        peak_dbfs = None
        clip_samples = 0
        rms_linear = 0.0
        rms_dbfs = None
        dc_offsets = tuple(0.0 for _ in range(channels))
        dc_offset = 0.0
        start_edge = end_edge = start_step = end_step = 0.0
        peak_frame = 0
    else:
        min_s = min(samples)
        max_s = max(samples)
        peak_int = max(abs(min_s), abs(max_s))
        peak_linear = min(1.0, peak_int / full_scale)
        peak_dbfs = _linear_to_dbfs(peak_linear)

        # Count exact full-scale rail samples across all channels.
        clip_samples = samples.count(clip_limit) + samples.count(-clip_limit)
        min_rail = -clip_limit - 1
        if min_s == min_rail:
            clip_samples += samples.count(min_rail)

        if peak_int == 0:
            peak_frame = 0
        else:
            target_val = max_s if abs(max_s) >= abs(min_s) else min_s
            peak_frame = samples.index(target_val) // channels

        total_samples = len(samples)
        sum_sq = _sum_squares(samples)
        rms_linear = math.sqrt(sum_sq / total_samples) / full_scale
        rms_dbfs = _linear_to_dbfs(rms_linear)

        if channels == 1:
            dc_offsets = (sum(samples) / (frame_count * full_scale),)
        else:
            dc_offsets = tuple(
                sum(samples[ch::channels]) / (frame_count * full_scale)
                for ch in range(channels)
            )
        dc_offset = max(dc_offsets, key=abs)

        # Boundary click/pop check: discontinuity from silence at sample 0 and
        # return to silence after the last sample, plus immediate 1-sample step
        # next to a forced-zero endpoint.
        start_edge = max(abs(samples[ch]) for ch in range(channels)) / full_scale
        last_base = (frame_count - 1) * channels
        end_edge = max(abs(samples[last_base + ch]) for ch in range(channels)) / full_scale
        if frame_count >= 2:
            start_diff = max(
                abs(samples[channels + ch] - samples[ch]) for ch in range(channels)
            ) / full_scale
            prev_base = (frame_count - 2) * channels
            end_diff = max(
                abs(samples[last_base + ch] - samples[prev_base + ch]) for ch in range(channels)
            ) / full_scale
            start_step = max(start_edge, start_diff)
            end_step = max(end_edge, end_diff)
        else:
            start_step = start_edge
            end_step = end_edge

    spectral = _analyze_spectrum(decoded, peak_frame, want_spectrogram)

    warnings: list[str] = []
    codes: list[str] = []
    if frame_count == 0 or peak_linear < SILENT_PEAK_LINEAR:
        codes.append("SILENT")
        if frame_count == 0:
            warnings.append("empty WAV (0 frames)")
        else:
            warnings.append(f"effectively silent (peak {peak_linear:.6f})")
    elif peak_dbfs is not None and peak_dbfs < QUIET_PEAK_DBFS:
        codes.append("QUIET")
        warnings.append(f"very quiet (peak {peak_dbfs:.1f} dBFS < {QUIET_PEAK_DBFS:.1f} dBFS)")

    if clip_samples > 0:
        codes.append("CLIP")
        peak_text = f"{peak_dbfs:.2f} dBFS" if peak_dbfs is not None else "-inf dBFS"
        warnings.append(f"clipping ({clip_samples} full-scale sample(s), peak {peak_text})")

    if abs(dc_offset) >= DC_OFFSET_THRESHOLD:
        codes.append("DC_OFFSET")
        warnings.append(f"DC offset {dc_offset:+.4f} (|offset| >= {DC_OFFSET_THRESHOLD:.2f})")

    if start_step >= BOUNDARY_STEP_THRESHOLD:
        codes.append("START_STEP")
        warnings.append(
            f"start boundary step {start_step:.4f} (>= {BOUNDARY_STEP_THRESHOLD:.4f}, possible click/pop)"
        )
    if end_step >= BOUNDARY_STEP_THRESHOLD:
        codes.append("END_STEP")
        warnings.append(
            f"end boundary step {end_step:.4f} (>= {BOUNDARY_STEP_THRESHOLD:.4f}, possible click/pop)"
        )

    return SoundGroupAudit(
        sha256=sha256,
        label=label,
        files=files_tuple,
        channels=channels,
        sample_rate=decoded.sample_rate,
        sample_width=decoded.sample_width,
        frame_count=frame_count,
        duration_ms=_clean_round(duration_ms, 2),
        peak_linear=_clean_round(peak_linear, 6),
        peak_dbfs=_clean_round(peak_dbfs, 2) if peak_dbfs is not None else None,
        clip_samples=clip_samples,
        rms_linear=_clean_round(rms_linear, 6),
        rms_dbfs=_clean_round(rms_dbfs, 2) if rms_dbfs is not None else None,
        dc_offset=_clean_round(dc_offset, 6),
        dc_offsets_by_channel=tuple(_clean_round(v, 6) for v in dc_offsets),
        start_edge=_clean_round(start_edge, 6),
        end_edge=_clean_round(end_edge, 6),
        start_step=_clean_round(start_step, 6),
        end_step=_clean_round(end_step, 6),
        spectral=spectral,
        warnings=tuple(warnings),
        warning_codes=tuple(codes),
    )


def resolve_target(target_arg: str | None, root: Path = ROOT) -> Path:
    """Resolve a directory, single WAV file, or theme name under `.artifacts/theme-sounds/`."""
    if target_arg is None:
        default_dir = root / DEFAULT_EXPORT_DIR
        if not default_dir.is_dir():
            raise AuditError(
                f"Default export directory {default_dir} does not exist; pass a directory or theme name."
            )
        return default_dir

    candidate = Path(target_arg)
    if candidate.exists():
        return candidate

    if not candidate.is_absolute():
        under_root = root / candidate
        if under_root.exists():
            return under_root

    if "/" not in target_arg and "\\" not in target_arg and target_arg not in (".", ".."):
        theme_dir = root / DEFAULT_EXPORT_DIR / target_arg
        if theme_dir.is_dir():
            return theme_dir

    raise AuditError(f"Audio target does not exist: {target_arg}")


def audit_target(
    target: Path,
    *,
    spectrogram_path: Path | None = None,
) -> AuditReport:
    """Audit all WAVs under `target` (or `target` itself if it is a single WAV file)."""
    if not target.exists():
        raise AuditError(f"Audio target does not exist: {target}")

    if target.is_file():
        wav_entries = [(target.name, target)]
    elif target.is_dir():
        wav_entries = [
            (path.relative_to(target).as_posix(), path)
            for path in sorted(target.rglob("*.wav"))
            if path.is_file()
        ]
    else:
        raise AuditError(f"Audio target is neither a directory nor a file: {target}")

    if not wav_entries:
        raise AuditError(f"No .wav files found under {target}")

    by_digest: dict[str, tuple[list[str], bytes]] = {}
    digest_order: list[str] = []
    for rel_name, path in wav_entries:
        try:
            raw = path.read_bytes()
        except OSError as error:
            raise AuditError(f"{rel_name}: could not read file ({error.strerror or error})") from None
        digest = hashlib.sha256(raw).hexdigest()
        if digest not in by_digest:
            by_digest[digest] = ([rel_name], raw)
            digest_order.append(digest)
        else:
            by_digest[digest][0].append(rel_name)

    want_spec = spectrogram_path is not None
    groups = tuple(
        analyze_group(digest, by_digest[digest][0], by_digest[digest][1], want_spectrogram=want_spec)
        for digest in digest_order
    )
    report = AuditReport(
        target=target,
        file_count=len(wav_entries),
        groups=groups,
        spectrogram=spectrogram_path,
    )
    if spectrogram_path is not None:
        write_spectrogram_sheet(report, spectrogram_path)
    return report


def _db_colour(db_value: float) -> tuple[int, int, int, int]:
    t = (db_value - SPECTROGRAM_MIN_DB) / (SPECTROGRAM_MAX_DB - SPECTROGRAM_MIN_DB)
    if t <= 0.0:
        r, g, b = _COLOUR_STOPS[0][1]
        return r, g, b, 255
    if t >= 1.0:
        r, g, b = _COLOUR_STOPS[-1][1]
        return r, g, b, 255
    for idx in range(len(_COLOUR_STOPS) - 1):
        t0, c0 = _COLOUR_STOPS[idx]
        t1, c1 = _COLOUR_STOPS[idx + 1]
        if t <= t1:
            frac = (t - t0) / (t1 - t0)
            return (
                int(c0[0] + (c1[0] - c0[0]) * frac),
                int(c0[1] + (c1[1] - c0[1]) * frac),
                int(c0[2] + (c1[2] - c0[2]) * frac),
                255,
            )
    r, g, b = _COLOUR_STOPS[-1][1]
    return r, g, b, 255


def _build_colour_lut() -> tuple[bytes, ...]:
    return tuple(
        bytes(_db_colour(SPECTROGRAM_MIN_DB + (SPECTROGRAM_MAX_DB - SPECTROGRAM_MIN_DB) * i / 255.0))
        for i in range(256)
    )


_COLOUR_LUT = _build_colour_lut()


def _log_freq_bins(plot_h: int, sample_rate: int, bin_hz: float, bin_count: int) -> list[int]:
    """Map each plot pixel row (0=top high freq, plot_h-1=bottom low freq) to an FFT bin index."""
    if bin_count <= 0 or bin_hz <= 0.0:
        return [0] * plot_h
    max_hz = min(SPECTROGRAM_MAX_HZ, sample_rate * 0.5)
    min_hz = min(SPECTROGRAM_MIN_HZ, max_hz * 0.5)
    log_min = math.log(max(1.0, min_hz))
    log_max = math.log(max(min_hz + 1.0, max_hz))
    bins: list[int] = []
    denom = max(1, plot_h - 1)
    for row in range(plot_h):
        frac = 1.0 - (row / denom)
        freq = math.exp(log_min + frac * (log_max - log_min))
        # columns_db drops DC bin 0, so index 0 corresponds to 1 * bin_hz.
        bin_index = int(round(freq / bin_hz)) - 1
        bins.append(max(0, min(bin_count - 1, bin_index)))
    return bins


def _freq_to_row(freq_hz: float, plot_h: int, sample_rate: int) -> int | None:
    max_hz = min(SPECTROGRAM_MAX_HZ, sample_rate * 0.5)
    min_hz = min(SPECTROGRAM_MIN_HZ, max_hz * 0.5)
    if freq_hz < min_hz or freq_hz > max_hz:
        return None
    log_min = math.log(max(1.0, min_hz))
    log_max = math.log(max(min_hz + 1.0, max_hz))
    frac = (math.log(freq_hz) - log_min) / (log_max - log_min)
    return max(0, min(plot_h - 1, int(round((1.0 - frac) * (plot_h - 1)))))


def write_spectrogram_sheet(report: AuditReport, output_path: Path) -> Path:
    """Render a compact labelled spectrogram contact-sheet PNG for every unique sound."""
    groups = report.groups
    columns = min(3, max(1, len(groups)))
    rows = max(1, (len(groups) + columns - 1) // columns)

    margin = 14
    gap = 12
    banner_h = 46
    tile_pad = 8
    header_h = 26
    plot_w, plot_h = 240, 84

    def sheet_dimensions(pw: int, ph: int) -> tuple[int, int, int, int]:
        tw = pw + tile_pad * 2
        th = ph + header_h + tile_pad * 2
        w = margin * 2 + columns * tw + (columns - 1) * gap
        h = margin * 2 + banner_h + rows * th + (rows - 1) * gap
        return tw, th, w, h

    tile_w, tile_h, width, height = sheet_dimensions(plot_w, plot_h)
    while width * height > style_gallery.PIXEL_LIMIT and plot_w > 64:
        plot_w = max(64, plot_w // 2)
        plot_h = max(32, plot_h // 2)
        tile_w, tile_h, width, height = sheet_dimensions(plot_w, plot_h)
    if width * height > style_gallery.PIXEL_LIMIT:
        raise AuditError("Too many unique sounds to render within the PNG pixel bound")

    bg = (22, 24, 30, 255)
    tile_bg = (30, 33, 42, 255)
    border_ok = (78, 84, 98, 255)
    border_warn = (228, 96, 78, 255)
    text_main = (234, 236, 242, 255)
    text_muted = (172, 178, 190, 255)
    text_warn = (255, 134, 114, 255)
    guide_colour = (255, 255, 255, 255)

    pixels = bytearray(bytes(bg) * (width * height))
    image = style_gallery.Image(width, height, pixels)

    # Top banner with title, summary line, and dBFS colour bar.
    legend_w = 120
    title_max_w = max(80, width - margin * 2 - legend_w - 16)
    title = style_gallery.fitted(f"Theme sound audit: {report.target.name}", title_max_w, 2)
    style_gallery.draw_text(image, margin, margin, title, text_main, 2)

    dup_files = report.file_count - report.unique_count
    subtitle = (
        f"{report.file_count} WAVs ({report.unique_count} unique, {dup_files} dup) | "
        f"{report.warning_count} warn | Y: log 50Hz-16kHz (ticks 300Hz, 2.5kHz)"
    )
    style_gallery.draw_text(
        image,
        margin,
        margin + 22,
        style_gallery.fitted(subtitle, title_max_w, 1),
        text_muted,
        1,
    )

    # Colour scale legend at top-right if wide enough.
    if width >= margin * 2 + legend_w + 180:
        lx = width - margin - legend_w
        ly = margin + 4
        for step in range(legend_w):
            lut_idx = min(255, int(step * 255 / max(1, legend_w - 1)))
            rgba = tuple(_COLOUR_LUT[lut_idx])
            image.fill(lx + step, ly, 1, 10, rgba)
        style_gallery.draw_text(image, lx, ly + 14, "-90dB", text_muted, 1)
        zero_label = "0dBFS"
        zero_w = style_gallery.text_width(zero_label, 1)
        style_gallery.draw_text(image, lx + legend_w - zero_w, ly + 14, zero_label, text_muted, 1)

    db_span = SPECTROGRAM_MAX_DB - SPECTROGRAM_MIN_DB
    for index, group in enumerate(groups):
        col_idx = index % columns
        row_idx = index // columns
        tx = margin + col_idx * (tile_w + gap)
        ty = margin + banner_h + row_idx * (tile_h + gap)

        frame_colour = border_warn if group.warnings else border_ok
        image.fill(tx, ty, tile_w, tile_h, frame_colour)
        image.fill(tx + 1, ty + 1, tile_w - 2, tile_h - 2, tile_bg)

        count_suffix = f" (x{len(group.files)})" if len(group.files) > 1 else ""
        flag_suffix = f" [{','.join(group.warning_codes)}]" if group.warning_codes else ""
        head_colour = text_warn if group.warnings else text_main
        header_line = style_gallery.fitted(f"{group.label}{count_suffix}{flag_suffix}", plot_w, 1)
        style_gallery.draw_text(image, tx + tile_pad, ty + tile_pad, header_line, head_colour, 1)

        peak_str = f"{group.peak_dbfs:.1f}" if group.peak_dbfs is not None else "-inf"
        rms_str = f"{group.rms_dbfs:.1f}" if group.rms_dbfs is not None else "-inf"
        meta_line = style_gallery.fitted(
            f"{group.duration_ms:.0f}ms {group.channels}ch pk {peak_str} rms {rms_str} c {group.spectral.centroid_hz:.0f}Hz",
            plot_w,
            1,
        )
        style_gallery.draw_text(image, tx + tile_pad, ty + tile_pad + 12, meta_line, text_muted, 1)

        px = tx + tile_pad
        py = ty + tile_pad + header_h
        image.fill(px, py, plot_w, plot_h, (12, 12, 22, 255))

        cols_db = group.spectral.columns_db
        if cols_db and cols_db[0]:
            num_cols = len(cols_db)
            row_bins = _log_freq_bins(plot_h, group.sample_rate, group.spectral.bin_hz, len(cols_db[0]))
            col_map = [min(num_cols - 1, int(x * num_cols / plot_w)) for x in range(plot_w)]
            for y in range(plot_h):
                bin_index = row_bins[y]
                row_offset = ((py + y) * width + px) * 4
                row_bytes = bytearray(plot_w * 4)
                for x in range(plot_w):
                    db_val = cols_db[col_map[x]][bin_index]
                    norm = (db_val - SPECTROGRAM_MIN_DB) / db_span
                    lut_idx = 0 if norm <= 0.0 else 255 if norm >= 1.0 else int(norm * 255.0)
                    row_bytes[x * 4:x * 4 + 4] = _COLOUR_LUT[lut_idx]
                pixels[row_offset:row_offset + plot_w * 4] = row_bytes

        # Subtle ticks on the left and right plot edges at the low/mid (300 Hz)
        # and mid/high (2.5 kHz) band boundaries.
        for guide_hz in (LOW_BAND_HZ, HIGH_BAND_HZ):
            gy = _freq_to_row(guide_hz, plot_h, group.sample_rate)
            if gy is not None:
                image.fill(px, py + gy, 4, 1, guide_colour)
                image.fill(px + plot_w - 4, py + gy, 4, 1, guide_colour)

    output_path.parent.mkdir(parents=True, exist_ok=True)
    image.write(output_path)
    return output_path


def report_to_dict(report: AuditReport) -> dict[str, object]:
    """Serialize an AuditReport into strictly valid JSON-ready primitives."""
    return {
        "schema": SCHEMA,
        "target": str(report.target),
        "file_count": report.file_count,
        "unique_count": report.unique_count,
        "duplicate_group_count": len(report.duplicate_groups),
        "warning_count": report.warning_count,
        "spectrogram": str(report.spectrogram) if report.spectrogram is not None else None,
        "duplicate_groups": [
            {
                "sha256": group.sha256,
                "label": group.label,
                "files": list(group.files),
            }
            for group in report.duplicate_groups
        ],
        "groups": [
            {
                "sha256": group.sha256,
                "label": group.label,
                "files": list(group.files),
                "count": len(group.files),
                "channels": group.channels,
                "sample_rate": group.sample_rate,
                "sample_width_bytes": group.sample_width,
                "frame_count": group.frame_count,
                "duration_ms": group.duration_ms,
                "peak_linear": group.peak_linear,
                "peak_dbfs": group.peak_dbfs,
                "clip_samples": group.clip_samples,
                "rms_linear": group.rms_linear,
                "rms_dbfs": group.rms_dbfs,
                "dc_offset": group.dc_offset,
                "dc_offsets_by_channel": list(group.dc_offsets_by_channel),
                "start_edge": group.start_edge,
                "end_edge": group.end_edge,
                "start_step": group.start_step,
                "end_step": group.end_step,
                "spectral": {
                    "low_pct": group.spectral.low_pct,
                    "mid_pct": group.spectral.mid_pct,
                    "high_pct": group.spectral.high_pct,
                    "centroid_hz": group.spectral.centroid_hz,
                    "low_hz_max": LOW_BAND_HZ,
                    "high_hz_min": HIGH_BAND_HZ,
                },
                "warning_codes": list(group.warning_codes),
                "warnings": list(group.warnings),
            }
            for group in report.groups
        ],
    }


def _fmt_rate(sample_rate: int) -> str:
    if sample_rate % 1000 == 0:
        return f"{sample_rate // 1000}kHz"
    return f"{sample_rate / 1000.0:.1f}kHz"


def _fmt_db(value: float | None) -> str:
    return "-inf" if value is None else f"{value:6.1f}"


def format_text_report(report: AuditReport) -> str:
    """Render a compact, readable text audit report."""
    dup_groups = report.duplicate_groups
    redundant = report.file_count - report.unique_count
    lines = [
        f"Theme sound audit: {report.target}",
        (
            f"Files: {report.file_count} WAVs | Unique: {report.unique_count} | "
            f"Duplicate groups: {len(dup_groups)} ({redundant} identical copies) | "
            f"Warnings: {report.warning_count}"
        ),
        "",
    ]

    name_w = max(12, min(36, max(len(group.label) for group in report.groups)))
    header = (
        f"{'Sound':<{name_w}}  {'N':>2}  {'SHA-256':<12}  {'Dur(ms)':>7}  {'Format':<10}  "
        f"{'Peak':>6}  {'Clip':>5}  {'RMS':>6}  {'DC':>7}  {'Start/End step':<15}  "
        f"{'L/M/H (%)':<11}  {'Cent':>6}  Flags"
    )
    lines.append(header)
    for group in report.groups:
        fmt = f"{_fmt_rate(group.sample_rate)} {group.channels}ch"
        bands = f"{group.spectral.low_pct:3.0f}/{group.spectral.mid_pct:3.0f}/{group.spectral.high_pct:3.0f}"
        steps = f"{group.start_step:.4f} / {group.end_step:.4f}"
        flags = ",".join(group.warning_codes) if group.warning_codes else "ok"
        label = group.label if len(group.label) <= name_w else group.label[:name_w - 3] + "..."
        lines.append(
            f"{label:<{name_w}}  {len(group.files):>2}  {group.sha256[:12]:<12}  "
            f"{group.duration_ms:>7.1f}  {fmt:<10}  {_fmt_db(group.peak_dbfs):>6}  "
            f"{group.clip_samples:>5}  {_fmt_db(group.rms_dbfs):>6}  {group.dc_offset:>+7.4f}  "
            f"{steps:<15}  {bands:<11}  {group.spectral.centroid_hz:>5.0f}Hz  {flags}"
        )

    if dup_groups:
        lines.extend(["", "Duplicate byte-identical groups:"])
        for group in dup_groups:
            lines.append(f"  {group.sha256} ({len(group.files)} files): {', '.join(group.files)}")

    warned = [group for group in report.groups if group.warnings]
    if warned:
        lines.extend(["", f"Warnings ({report.warning_count}):"])
        for group in warned:
            lines.append(f"  {group.label}: {'; '.join(group.warnings)}")
    else:
        lines.extend(["", "Warnings: none"])

    if report.spectrogram is not None:
        lines.append(f"Spectrogram contact sheet: {report.spectrogram}")

    return "\n".join(lines) + "\n"


def build_parser() -> argparse.ArgumentParser:
    parser = argparse.ArgumentParser(
        description=(
            "Audit exported theme sound WAV files for duplicate seeds, levels, "
            "clipping, DC offset, boundary clicks/pops, and spectral balance."
        )
    )
    parser.add_argument(
        "target",
        nargs="?",
        default=None,
        help=(
            "Directory of exported WAVs, single WAV file, or theme name under "
            ".artifacts/theme-sounds/<theme>/ (defaults to .artifacts/theme-sounds)."
        ),
    )
    parser.add_argument(
        "--spectrogram",
        type=Path,
        default=None,
        metavar="PNG",
        help="Write a compact spectrogram contact-sheet PNG for all unique sounds.",
    )
    parser.add_argument(
        "--json",
        action="store_true",
        help="Print machine-readable JSON instead of the text table.",
    )
    parser.add_argument(
        "--strict",
        action="store_true",
        help="Exit with status 2 when any sound raises a quality warning.",
    )
    return parser


def main(argv: Sequence[str] | None = None) -> int:
    parser = build_parser()
    args = parser.parse_args(argv)
    try:
        target = resolve_target(args.target)
        report = audit_target(target, spectrogram_path=args.spectrogram)
    except AuditError as error:
        print(f"theme_sound_audit: {error}", file=sys.stderr)
        return 1

    if args.json:
        print(json.dumps(report_to_dict(report), indent=2, allow_nan=False))
    else:
        sys.stdout.write(format_text_report(report))

    if args.strict and report.warning_count > 0:
        return 2
    return 0


if __name__ == "__main__":
    raise SystemExit(main())
