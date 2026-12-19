//! Whisper log-mel spectrogram (80x3000 over 30 s at 16 kHz): 400-sample periodic Hann window,
//! 160-sample hop, reflect-padded, last frame dropped. Applies Slaney mel filters, 1e-10 floor,
//! log10 clamped within 8 of peak, and (x + 4) / 4 scaling.

use crate::audio::RATE;

pub const BANDS: usize = 80;
pub const FRAMES: usize = 3000;
pub const WINDOW_SAMPLES: usize = 30 * RATE;
const FFT: usize = 400;
pub const HOP: usize = 160;
const BINS: usize = FFT / 2 + 1;

fn hz_to_mel(hertz: f64) -> f64 {
    let linear = 200.0 / 3.0;
    if hertz >= 1000.0 {
        1000.0 / linear + (hertz / 1000.0).ln() / (6.4f64.ln() / 27.0)
    } else {
        hertz / linear
    }
}

fn mel_to_hz(mel: f64) -> f64 {
    let linear = 200.0 / 3.0;
    let knee = 1000.0 / linear;
    if mel >= knee {
        1000.0 * ((6.4f64.ln() / 27.0) * (mel - knee)).exp()
    } else {
        mel * linear
    }
}

/// The filters, band by band: librosa's `mel(sr=16000, n_fft=400,
/// n_mels=80)`, which is what Whisper ships.
pub fn filters() -> Vec<[f32; BINS]> {
    let top = hz_to_mel(RATE as f64 / 2.0);
    let edges: Vec<f64> = (0..BANDS + 2)
        .map(|at| mel_to_hz(top * at as f64 / (BANDS + 1) as f64))
        .collect();
    (0..BANDS)
        .map(|band| {
            let mut weights = [0f32; BINS];
            let below = edges[band + 1] - edges[band];
            let above = edges[band + 2] - edges[band + 1];
            let area = 2.0 / (edges[band + 2] - edges[band]);
            for (bin, weight) in weights.iter_mut().enumerate() {
                let hertz = bin as f64 * RATE as f64 / FFT as f64;
                let rising = (hertz - edges[band]) / below;
                let falling = (edges[band + 2] - hertz) / above;
                *weight = (rising.min(falling).max(0.0) * area) as f32;
            }
            weights
        })
        .collect()
}

/// The log-mel spectrogram of up to thirty seconds of `samples`, band-major:
/// `BANDS * FRAMES` values. Longer input is cut at thirty seconds.
pub fn spectrogram(samples: &[f32]) -> Vec<f32> {
    let samples = &samples[..samples.len().min(WINDOW_SAMPLES)];
    let filters = filters();
    let window: Vec<f32> = (0..FFT)
        .map(|at| (0.5 - 0.5 * (2.0 * std::f64::consts::PI * at as f64 / FFT as f64).cos()) as f32)
        .collect();
    let cosines: Vec<f32> = (0..FFT)
        .map(|at| (2.0 * std::f64::consts::PI * at as f64 / FFT as f64).cos() as f32)
        .collect();
    let sines: Vec<f32> = (0..FFT)
        .map(|at| (2.0 * std::f64::consts::PI * at as f64 / FFT as f64).sin() as f32)
        .collect();
    let padded = |at: isize| -> f32 {
        let length = WINDOW_SAMPLES as isize;
        let reflected = if at < 0 {
            -at
        } else if at >= length {
            2 * (length - 1) - at
        } else {
            at
        };
        samples.get(reflected as usize).copied().unwrap_or(0.0)
    };
    let mut mel = vec![0f32; BANDS * FRAMES];
    let mut frame = [0f32; FFT];
    let mut power = [0f32; BINS];
    for at in 0..FRAMES {
        let start = (at * HOP) as isize - (FFT / 2) as isize;
        let mut silent = true;
        for (offset, value) in frame.iter_mut().enumerate() {
            *value = padded(start + offset as isize) * window[offset];
            silent &= *value == 0.0;
        }
        if silent {
            continue;
        }
        for (bin, out) in power.iter_mut().enumerate() {
            let (mut real, mut imaginary) = (0f32, 0f32);
            for (offset, value) in frame.iter().enumerate() {
                let turn = (bin * offset) % FFT;
                real += value * cosines[turn];
                imaginary -= value * sines[turn];
            }
            *out = real * real + imaginary * imaginary;
        }
        for (band, weights) in filters.iter().enumerate() {
            mel[band * FRAMES + at] = weights.iter().zip(&power).map(|(w, p)| w * p).sum();
        }
    }
    let logged: Vec<f32> = mel.iter().map(|value| value.max(1e-10).log10()).collect();
    let loudest = logged.iter().copied().fold(f32::MIN, f32::max);
    logged
        .into_iter()
        .map(|value| (value.max(loudest - 8.0) + 4.0) / 4.0)
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// Reference weights from a line-for-line Python transcription of
    /// librosa's Slaney mel filters (band, first bins and their weights).
    #[test]
    fn the_filters_are_whispers_own() {
        let filters = filters();
        let near = |band: usize, bin: usize, expected: f32| {
            let weight = filters[band][bin];
            assert!(
                (weight - expected).abs() < 1e-6,
                "band {band} bin {bin}: {weight} instead of {expected}"
            );
        };
        near(0, 1, 0.024_862_6);
        near(1, 1, 0.001_990_8);
        near(1, 2, 0.022_871_8);
        near(10, 10, 0.019_908_2);
        near(10, 11, 0.004_954_4);
        near(40, 42, 0.005_411_1);
        near(40, 43, 0.014_735_6);
        near(40, 44, 0.006_518_2);
        near(79, 186, 0.000_366_7);
        assert_eq!(filters[0].iter().filter(|w| **w > 0.0).count(), 1);
        assert_eq!(filters[79].iter().filter(|w| **w > 0.0).count(), 14);
    }

    #[test]
    fn silence_is_the_floor_everywhere() {
        let silent = spectrogram(&[]);
        assert_eq!(silent.len(), BANDS * FRAMES);
        assert!(silent
            .iter()
            .all(|value| (*value - (-10.0 + 4.0) / 4.0).abs() < 1e-6));
    }

    #[test]
    fn a_tone_is_loudest_in_its_own_band_and_only_while_it_sounds() {
        let tone: Vec<f32> = (0..RATE)
            .map(|at| (2.0 * std::f32::consts::PI * 1000.0 * at as f32 / RATE as f32).sin() * 0.5)
            .collect();
        let mel = spectrogram(&tone);
        let column = |frame: usize| -> Vec<f32> {
            (0..BANDS).map(|band| mel[band * FRAMES + frame]).collect()
        };
        let sounding = column(50);
        let loudest = (0..BANDS)
            .max_by(|a, b| sounding[*a].total_cmp(&sounding[*b]))
            .unwrap();
        // 1 kHz is 15 Slaney mels; the scale's 81 steps up to 8 kHz put the
        // centre of band 26 there.
        assert!((25..=27).contains(&loudest), "loudest band {loudest}");
        // Everything is held within 8 of the loudest value, scaled by 1/4.
        let floor = mel.iter().copied().fold(f32::MAX, f32::min);
        let top = mel.iter().copied().fold(f32::MIN, f32::max);
        assert!((top - floor - 2.0).abs() < 1e-5);
        assert!(
            sounding[loudest] > top - 0.1,
            "{} of {top}",
            sounding[loudest]
        );
        let quiet = column(400);
        assert!(quiet.iter().all(|value| (*value - floor).abs() < 1e-6));
    }
}
