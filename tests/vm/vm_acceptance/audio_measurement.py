"""Measure the two synthetic recording sources without assuming fixed phase.

This module is also sent whole to the disposable guest beside the decoder.
"""
import math

RATE = 48000
WINDOW = RATE // 10


def measure_tones(samples):
    # Preserve the encoder-edge trim and bounded middle of the recording.
    edge = min(RATE // 5, len(samples) // 4)
    samples = samples[edge:min(len(samples) - edge, edge + RATE * 10)]
    if len(samples) < RATE // 2:
        raise ValueError("the recording has too little PCM for tone measurement")
    mean = sum(samples) / len(samples)
    levels, coherent, windows = {}, {}, {}
    for frequency in (440, 880):
        step = 2.0 * math.pi * frequency / RATE
        cosine = [math.cos(step * index) for index in range(WINDOW)]
        sine = [math.sin(step * index) for index in range(WINDOW)]
        real = imaginary = 0.0
        magnitudes = []
        for offset in range(0, len(samples), WINDOW):
            block = samples[offset:offset + WINDOW]
            block_real = sum((sample - mean) * weight for sample, weight in zip(block, cosine))
            block_imaginary = -sum((sample - mean) * weight for sample, weight in zip(block, sine))
            real += block_real
            imaginary += block_imaginary
            if len(block) == WINDOW:
                magnitudes.append(2.0 * math.hypot(block_real, block_imaginary) / WINDOW)
        # Each 100 ms window has 44/88 cycles; average magnitudes, not signed vectors, since timing
        # corrections or loopback underruns shift phase without muting the tone. Keep all windows
        # (never max-only) so silence still contributes zero.
        name = str(frequency)
        levels[name] = sum(magnitudes) / len(magnitudes)
        coherent[name] = 2.0 * math.hypot(real, imaginary) / len(samples)
        windows[name] = magnitudes
    return {"levels": levels, "coherent": coherent, "windows": windows}
