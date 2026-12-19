"""Deterministic recording-tone observations on the fixture's sample grid."""
import math
import random
import unittest

from vm_acceptance.audio_measurement import RATE, WINDOW, measure_tones


def recording(*sources):
    return [sum(amplitude * math.sin(2 * math.pi * frequency * index / RATE)
                * phase(index // WINDOW)
                for frequency, amplitude, phase in sources)
            for index in range(RATE * 2)]


class RecordingToneMeasurement(unittest.TestCase):
    def test_opposite_phases_do_not_hide_a_selected_source(self):
        measured = measure_tones(recording((880, 1000, lambda window: 1 if window < 10 else -1)))
        self.assertLess(measured["coherent"]["880"], 0.001)
        self.assertAlmostEqual(measured["levels"]["880"], 1000, places=6)
        self.assertGreater(measured["levels"]["880"], 100)
        self.assertLess(measured["levels"]["440"], 0.001)

    def test_each_single_source_still_excludes_the_other(self):
        for frequency, other in ((440, 880), (880, 440)):
            with self.subTest(frequency=frequency):
                measured = measure_tones(recording((frequency, 1000, lambda _: 1)))["levels"]
                self.assertAlmostEqual(measured[str(frequency)], 1000, places=6)
                self.assertLess(measured[str(other)], 0.001)
                self.assertGreater(measured[str(frequency)], 100)
                self.assertGreater(measured[str(frequency)], measured[str(other)] * 4)

    def test_a_missing_mixed_source_with_broadband_noise_still_fails_the_floor(self):
        # PCM quantization plus repeatable broadband noise at -42 dBFS RMS.
        # The measured wrong-frequency floor must still stay below 100.
        for frequency, absent in ((440, 880), (880, 440)):
            with self.subTest(frequency=frequency):
                noise = random.Random(0)
                samples = [round(sample + noise.gauss(0, 256))
                           for sample in recording((frequency, 16000, lambda _: 1))]
                measured = measure_tones(samples)["levels"]
                self.assertGreater(measured[str(frequency)], 100)
                self.assertGreater(measured[str(frequency)], measured[str(absent)] * 4)
                self.assertLess(measured[str(absent)], 100)
                self.assertFalse(measured["440"] > 100 and measured["880"] > 100)

    def test_mixed_sources_keep_independent_phase_changes(self):
        measured = measure_tones(recording(
            (440, 1000, lambda window: (-1) ** (window // 2)),
            (880, 3000, lambda window: (-1) ** window)))
        self.assertAlmostEqual(measured["levels"]["440"], 1000, places=6)
        self.assertAlmostEqual(measured["levels"]["880"], 3000, places=6)

    def test_silence_and_an_unrelated_tone_cannot_supply_either_source(self):
        for samples in ([0] * (RATE * 2), recording((660, 1000, lambda _: 1))):
            measured = measure_tones(samples)["levels"]
            self.assertLess(measured["440"], 0.001)
            self.assertLess(measured["880"], 0.001)

    def test_silent_windows_count_in_the_mean(self):
        measured = measure_tones(recording((880, 1000, lambda window: window % 2)))
        self.assertAlmostEqual(measured["levels"]["880"], 500, places=6)

    def test_short_pcm_is_refused(self):
        with self.assertRaisesRegex(ValueError, "too little PCM"):
            measure_tones([0] * (RATE // 2))
