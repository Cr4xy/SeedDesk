#!/usr/bin/env python3
"""Deterministic tests for scripts/theme_sound_audit.py."""

from __future__ import annotations

import hashlib
import json
import math
import os
from pathlib import Path
import struct
import subprocess
import sys
import tempfile
import unittest
import wave

ROOT = Path(__file__).resolve().parents[2]
SCRIPTS = ROOT / "scripts"
if os.fspath(SCRIPTS) not in sys.path:
    sys.path.insert(0, os.fspath(SCRIPTS))

import atomic_file  # noqa: E402
import style_gallery  # noqa: E402
import theme_sound_audit as audit  # noqa: E402

SCRIPT = SCRIPTS / "theme_sound_audit.py"


def _write_pcm16_wav(
    path: Path,
    samples: list[int],
    *,
    sample_rate: int = 48000,
    channels: int = 1,
) -> Path:
    path.parent.mkdir(parents=True, exist_ok=True)
    with atomic_file.replacing(path, "wb") as stream:
        with wave.open(stream, "wb") as writer:
            writer.setnchannels(channels)
            writer.setsampwidth(2)
            writer.setframerate(sample_rate)
            writer.writeframes(struct.pack(f"<{len(samples)}h", *samples))
    return path


def _sine_burst(
    freq_hz: float,
    *,
    duration_ms: float = 200.0,
    sample_rate: int = 48000,
    amplitude: float = 0.25,
    fade_in_ms: float = 10.0,
    fade_out_ms: float = 10.0,
    dc_offset: float = 0.0,
    phase: float = 0.0,
) -> list[int]:
    total = int(round(sample_rate * duration_ms / 1000.0))
    fade_in = int(round(sample_rate * fade_in_ms / 1000.0))
    fade_out = int(round(sample_rate * fade_out_ms / 1000.0))
    out: list[int] = []
    for idx in range(total):
        env = 1.0
        if fade_in > 0 and idx < fade_in:
            env *= 0.5 * (1.0 - math.cos(math.pi * idx / fade_in))
        if fade_out > 0 and idx >= total - fade_out:
            rem = total - 1 - idx
            env *= 0.5 * (1.0 - math.cos(math.pi * rem / fade_out))
        val = amplitude * env * math.sin(2.0 * math.pi * freq_hz * idx / sample_rate + phase) + dc_offset
        pcm = max(-32768, min(32767, int(round(val * 32768.0))))
        out.append(pcm)
    return out


class ThemeSoundAuditTests(unittest.TestCase):
    def temp_dir(self) -> Path:
        return Path(self.enterContext(tempfile.TemporaryDirectory()))

    def test_real_fft_power_matches_naive_dft(self) -> None:
        size = 32
        signal = [
            0.4 * math.sin(2.0 * math.pi * 3 * n / size)
            + 0.25 * math.cos(2.0 * math.pi * 7 * n / size + 0.3)
            + 0.1
            for n in range(size)
        ]
        fast = audit.real_fft_power(signal)
        self.assertEqual(len(fast), size // 2 + 1)
        for k in range(size // 2 + 1):
            re_part = sum(signal[n] * math.cos(2.0 * math.pi * k * n / size) for n in range(size))
            im_part = sum(-signal[n] * math.sin(2.0 * math.pi * k * n / size) for n in range(size))
            expected = re_part * re_part + im_part * im_part
            self.assertAlmostEqual(fast[k], expected, places=8)

    def test_duplicate_seed_grouping_and_sha256_digests(self) -> None:
        root = self.temp_dir()
        clean = _sine_burst(880.0, duration_ms=160.0, amplitude=0.25)
        other = _sine_burst(1320.0, duration_ms=160.0, amplitude=0.20)
        p0 = _write_pcm16_wav(root / "notification-0.wav", clean)
        _write_pcm16_wav(root / "notification-1.wav", clean)
        _write_pcm16_wav(root / "notification-2.wav", clean)
        _write_pcm16_wav(root / "window_open-0.wav", other)
        _write_pcm16_wav(root / "alert.wav", other)

        report = audit.audit_target(root)
        self.assertEqual(report.file_count, 5)
        self.assertEqual(report.unique_count, 2)
        self.assertEqual(len(report.duplicate_groups), 2)
        self.assertEqual(report.warning_count, 0)

        by_label = {group.label: group for group in report.groups}
        self.assertIn("notification-{0,1,2}.wav", by_label)
        notif = by_label["notification-{0,1,2}.wav"]
        self.assertEqual(notif.sha256, hashlib.sha256(p0.read_bytes()).hexdigest())
        self.assertEqual(
            notif.files,
            ("notification-0.wav", "notification-1.wav", "notification-2.wav"),
        )
        self.assertIn("alert.wav (+1 identical)", by_label)

    def test_clean_burst_metrics_and_spectral_bands(self) -> None:
        root = self.temp_dir()
        _write_pcm16_wav(root / "low-0.wav", _sine_burst(150.0, duration_ms=200.0, amplitude=0.25))
        _write_pcm16_wav(root / "mid-0.wav", _sine_burst(1000.0, duration_ms=200.0, amplitude=0.25))

        # Stereo out-of-phase high-frequency tone ensures channel power averaging
        # does not cancel L = -R signals.
        mono_hi = _sine_burst(4500.0, duration_ms=200.0, amplitude=0.25)
        stereo_hi: list[int] = []
        for sample in mono_hi:
            stereo_hi.extend((sample, -sample))
        _write_pcm16_wav(root / "high-0.wav", stereo_hi, channels=2)

        report = audit.audit_target(root)
        self.assertEqual(report.warning_count, 0)
        groups = {group.label: group for group in report.groups}

        low = groups["low-0.wav"]
        self.assertEqual(low.duration_ms, 200.0)
        self.assertEqual(low.sample_rate, 48000)
        self.assertEqual(low.channels, 1)
        self.assertEqual(low.clip_samples, 0)
        self.assertAlmostEqual(low.peak_dbfs, -12.04, delta=0.2)
        self.assertLess(abs(low.dc_offset), 1e-3)
        self.assertLess(low.start_step, 0.005)
        self.assertLess(low.end_step, 0.005)
        self.assertGreater(low.spectral.low_pct, 85.0)
        self.assertAlmostEqual(low.spectral.centroid_hz, 150.0, delta=60.0)

        mid = groups["mid-0.wav"]
        self.assertGreater(mid.spectral.mid_pct, 90.0)
        self.assertAlmostEqual(mid.spectral.centroid_hz, 1000.0, delta=60.0)

        high = groups["high-0.wav"]
        self.assertEqual(high.channels, 2)
        self.assertGreater(high.spectral.high_pct, 90.0)
        self.assertAlmostEqual(high.spectral.centroid_hz, 4500.0, delta=120.0)

    def test_clipping_boundary_pops_dc_offset_and_silent_quiet_detection(self) -> None:
        root = self.temp_dir()

        # Hard-clipped waveform hitting full-scale PCM16 rails.
        clipped = _sine_burst(600.0, duration_ms=100.0, amplitude=1.6, fade_in_ms=5.0, fade_out_ms=5.0)
        _write_pcm16_wav(root / "clipped.wav", clipped)

        # Abrupt start edge (no fade-in, starts at +0.35).
        start_pop = _sine_burst(
            440.0, duration_ms=100.0, amplitude=0.35, fade_in_ms=0.0, fade_out_ms=10.0, phase=math.pi / 2
        )
        _write_pcm16_wav(root / "start-pop.wav", start_pop)

        # Forced-zero first sample followed by immediate +0.30 jump on sample 1.
        forced_zero_click = _sine_burst(440.0, duration_ms=100.0, amplitude=0.25)
        forced_zero_click[0] = 0
        forced_zero_click[1] = int(0.30 * 32768)
        _write_pcm16_wav(root / "forced-zero-click.wav", forced_zero_click)

        # Truncated end boundary (no fade-out, ends around amplitude 0.25).
        end_pop = _sine_burst(440.0, duration_ms=100.0, amplitude=0.25, fade_in_ms=10.0, fade_out_ms=0.0)
        end_pop[-1] = int(0.25 * 32768)
        _write_pcm16_wav(root / "end-pop.wav", end_pop)

        # Significant DC offset.
        dc_biased = _sine_burst(500.0, duration_ms=100.0, amplitude=0.1, dc_offset=0.08)
        _write_pcm16_wav(root / "dc-bias.wav", dc_biased)

        # Silent (all zeroes), empty (0 frames), and very quiet (-54 dBFS) tones.
        _write_pcm16_wav(root / "silent.wav", [0] * 4800)
        _write_pcm16_wav(root / "empty.wav", [])
        _write_pcm16_wav(root / "quiet.wav", _sine_burst(880.0, duration_ms=100.0, amplitude=0.002))
        _write_pcm16_wav(root / "single-frame.wav", [200])

        report = audit.audit_target(root)
        by_name = {group.label: group for group in report.groups}

        self.assertIn("CLIP", by_name["clipped.wav"].warning_codes)
        self.assertGreater(by_name["clipped.wav"].clip_samples, 100)
        self.assertAlmostEqual(by_name["clipped.wav"].peak_dbfs, 0.0, delta=0.02)

        self.assertIn("START_STEP", by_name["start-pop.wav"].warning_codes)
        self.assertNotIn("END_STEP", by_name["start-pop.wav"].warning_codes)
        self.assertGreaterEqual(by_name["start-pop.wav"].start_step, 0.34)

        self.assertEqual(by_name["forced-zero-click.wav"].start_edge, 0.0)
        self.assertIn("START_STEP", by_name["forced-zero-click.wav"].warning_codes)
        self.assertGreaterEqual(by_name["forced-zero-click.wav"].start_step, 0.29)

        self.assertIn("END_STEP", by_name["end-pop.wav"].warning_codes)
        self.assertNotIn("START_STEP", by_name["end-pop.wav"].warning_codes)
        self.assertGreaterEqual(by_name["end-pop.wav"].end_step, 0.24)

        self.assertIn("DC_OFFSET", by_name["dc-bias.wav"].warning_codes)
        self.assertAlmostEqual(by_name["dc-bias.wav"].dc_offset, 0.08, delta=0.005)

        self.assertIn("SILENT", by_name["silent.wav"].warning_codes)
        self.assertIsNone(by_name["silent.wav"].peak_dbfs)
        self.assertIsNone(by_name["silent.wav"].rms_dbfs)

        self.assertIn("SILENT", by_name["empty.wav"].warning_codes)
        self.assertEqual(by_name["empty.wav"].duration_ms, 0.0)

        self.assertIn("QUIET", by_name["quiet.wav"].warning_codes)
        self.assertNotIn("SILENT", by_name["quiet.wav"].warning_codes)

        self.assertEqual(by_name["single-frame.wav"].frame_count, 1)

        # JSON serialization must always be strictly valid (no NaN / Infinity).
        serialized = json.dumps(audit.report_to_dict(report), allow_nan=False)
        parsed = json.loads(serialized)
        self.assertEqual(parsed["schema"], audit.SCHEMA)
        self.assertEqual(parsed["file_count"], 9)

    def test_spectrogram_contact_sheet_png_output(self) -> None:
        root = self.temp_dir()
        _write_pcm16_wav(root / "bell-0.wav", _sine_burst(1200.0, duration_ms=150.0, amplitude=0.3))
        _write_pcm16_wav(root / "bell-1.wav", _sine_burst(1200.0, duration_ms=150.0, amplitude=0.3))
        _write_pcm16_wav(root / "silent.wav", [0] * 4800)
        _write_pcm16_wav(root / "clipped.wav", _sine_burst(800.0, duration_ms=100.0, amplitude=1.5))

        sheet_path = root / "out" / "contact.png"
        report = audit.audit_target(root, spectrogram_path=sheet_path)
        self.assertEqual(report.spectrogram, sheet_path)
        self.assertTrue(sheet_path.is_file())
        raw_png = sheet_path.read_bytes()
        self.assertTrue(raw_png.startswith(b"\x89PNG\r\n\x1a\n"))

        decoded = style_gallery.Image.read(sheet_path)
        self.assertGreater(decoded.width, 300)
        self.assertGreater(decoded.height, 140)
        # Ensure spectrogram contains non-background bright spectral pixels and warning border tint.
        pixels = decoded.pixels
        unique_colours = {
            (pixels[i], pixels[i + 1], pixels[i + 2])
            for i in range(0, len(pixels), 4)
        }
        self.assertGreater(len(unique_colours), 12)
        self.assertIn((228, 96, 78), unique_colours)

    def test_non_16bit_pcm_widths_decode_cleanly(self) -> None:
        root = self.temp_dir()
        # 8-bit unsigned PCM centered at 128.
        with atomic_file.replacing(root / "pcm8.wav", "wb") as stream8:
            with wave.open(stream8, "wb") as writer:
                writer.setnchannels(1)
                writer.setsampwidth(1)
                writer.setframerate(44100)
                frames8 = bytes(
                    max(0, min(255, int(round(128 + 32 * math.sin(2.0 * math.pi * 600.0 * i / 44100) * math.sin(math.pi * i / 4410)))))
                    for i in range(4410)
                )
                writer.writeframes(frames8)

        # 24-bit signed little-endian PCM.
        with atomic_file.replacing(root / "pcm24.wav", "wb") as stream24:
            with wave.open(stream24, "wb") as writer:
                writer.setnchannels(1)
                writer.setsampwidth(3)
                writer.setframerate(48000)
                raw24 = bytearray()
                for i in range(4800):
                    env = math.sin(math.pi * i / 4800)
                    val = int(round(0.25 * env * math.sin(2.0 * math.pi * 1000.0 * i / 48000) * 8388608))
                    raw24.extend(struct.pack("<i", val)[:3])
                writer.writeframes(bytes(raw24))

        report = audit.audit_target(root)
        self.assertEqual(report.file_count, 2)
        self.assertEqual(report.warning_count, 0)

    def test_long_stereo_wav_captures_brief_off_grid_transient(self) -> None:
        root = self.temp_dir()
        # 4 seconds of 48 kHz stereo silence with a single 25 ms 3500 Hz tone burst
        # placed deliberately between evenly spaced STFT slices.
        rate = 48000
        total_frames = rate * 4
        burst = _sine_burst(3500.0, duration_ms=25.0, sample_rate=rate, amplitude=0.3, fade_in_ms=5.0, fade_out_ms=5.0)
        stereo = [0] * (total_frames * 2)
        offset = 2400
        for idx, sample in enumerate(burst):
            pos = (offset + idx) * 2
            stereo[pos] = sample
            stereo[pos + 1] = sample
        _write_pcm16_wav(root / "ambient.wav", stereo, sample_rate=rate, channels=2)

        report = audit.audit_target(root)
        self.assertEqual(report.warning_count, 0)
        group = report.groups[0]
        self.assertEqual(group.duration_ms, 4000.0)
        self.assertEqual(group.channels, 2)
        self.assertGreater(group.spectral.high_pct, 85.0)
        self.assertAlmostEqual(group.spectral.centroid_hz, 3500.0, delta=150.0)

    def test_resolve_target_supports_theme_name_and_single_wav(self) -> None:
        fake_root = self.temp_dir()
        theme_dir = fake_root / ".artifacts" / "theme-sounds" / "demo"
        wav_path = _write_pcm16_wav(theme_dir / "unlock-0.wav", _sine_burst(700.0))

        self.assertEqual(audit.resolve_target("demo", root=fake_root), theme_dir)
        self.assertEqual(audit.resolve_target(None, root=fake_root), fake_root / ".artifacts" / "theme-sounds")
        self.assertEqual(audit.resolve_target(str(wav_path), root=fake_root), wav_path)

        single_report = audit.audit_target(wav_path)
        self.assertEqual(single_report.file_count, 1)
        self.assertEqual(single_report.groups[0].label, "unlock-0.wav")

    def test_cli_exit_codes_outputs_and_error_handling(self) -> None:
        root = self.temp_dir()
        clean_dir = root / "clean"
        _write_pcm16_wav(clean_dir / "ok-0.wav", _sine_burst(880.0))
        _write_pcm16_wav(clean_dir / "ok-1.wav", _sine_burst(880.0))

        sheet = root / "clean.png"
        ok_run = subprocess.run(
            [sys.executable, "-B", str(SCRIPT), str(clean_dir), "--spectrogram", str(sheet), "--strict"],
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(ok_run.returncode, 0, ok_run.stderr)
        self.assertIn("ok-{0,1}.wav", ok_run.stdout)
        self.assertIn("Duplicate byte-identical groups:", ok_run.stdout)
        self.assertIn("Warnings: none", ok_run.stdout)
        self.assertTrue(sheet.is_file())

        json_run = subprocess.run(
            [sys.executable, "-B", str(SCRIPT), str(clean_dir), "--json"],
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(json_run.returncode, 0, json_run.stderr)
        payload = json.loads(json_run.stdout)
        self.assertEqual(payload["unique_count"], 1)
        self.assertEqual(payload["warning_count"], 0)

        warn_dir = root / "warn"
        _write_pcm16_wav(warn_dir / "bad.wav", _sine_burst(600.0, amplitude=1.5))

        default_warn = subprocess.run(
            [sys.executable, "-B", str(SCRIPT), str(warn_dir)],
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(default_warn.returncode, 0, default_warn.stderr)
        self.assertIn("CLIP", default_warn.stdout)

        strict_warn = subprocess.run(
            [sys.executable, "-B", str(SCRIPT), str(warn_dir), "--strict"],
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(strict_warn.returncode, 2)

        missing_run = subprocess.run(
            [sys.executable, "-B", str(SCRIPT), str(root / "does-not-exist")],
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(missing_run.returncode, 1)
        self.assertIn("does not exist", missing_run.stderr)

        empty_dir = root / "empty"
        empty_dir.mkdir()
        empty_run = subprocess.run(
            [sys.executable, "-B", str(SCRIPT), str(empty_dir)],
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(empty_run.returncode, 1)
        self.assertIn("No .wav files found", empty_run.stderr)

        corrupt_dir = root / "corrupt"
        corrupt_dir.mkdir()
        atomic_file.write_bytes(corrupt_dir / "broken.wav", b"not-a-wav-file")
        corrupt_run = subprocess.run(
            [sys.executable, "-B", str(SCRIPT), str(corrupt_dir)],
            capture_output=True,
            text=True,
            check=False,
        )
        self.assertEqual(corrupt_run.returncode, 1)
        self.assertIn("unreadable WAV", corrupt_run.stderr)


if __name__ == "__main__":
    unittest.main()
