//! Converts 48 kHz 16-bit stereo audio to 16 kHz mono for the speech model: averages channels and
//! low-pass filters before 3x decimation so nothing above 8 kHz aliases into the speech band.

pub const RATE: usize = 16_000;
pub const RECORDED_RATE: usize = 48_000;
const FACTOR: usize = RECORDED_RATE / RATE;
/// Filter length: long enough to fall away steeply between 7 and 8 kHz.
const TAPS: usize = 63;
const CUTOFF: f64 = 7_000.0 / RECORDED_RATE as f64;

/// A windowed-sinc low-pass filter, normalized so that a steady level passes
/// unchanged.
fn filter() -> [f32; TAPS] {
    let mut taps = [0f64; TAPS];
    let middle = (TAPS - 1) as f64 / 2.0;
    for (at, tap) in taps.iter_mut().enumerate() {
        let x = at as f64 - middle;
        let sinc = if x == 0.0 {
            2.0 * CUTOFF
        } else {
            (2.0 * std::f64::consts::PI * CUTOFF * x).sin() / (std::f64::consts::PI * x)
        };
        let hamming =
            0.54 - 0.46 * (2.0 * std::f64::consts::PI * at as f64 / (TAPS - 1) as f64).cos();
        *tap = sinc * hamming;
    }
    let sum: f64 = taps.iter().sum();
    taps.map(|tap| (tap / sum) as f32)
}

/// 48 kHz 16-bit little-endian stereo frames as 16 kHz mono samples between
/// -1 and 1. A trailing partial frame is ignored.
pub fn listened(recorded: &[u8]) -> Vec<f32> {
    let mono: Vec<f32> = recorded
        .as_chunks::<4>()
        .0
        .iter()
        .map(|frame| {
            let left = i16::from_le_bytes([frame[0], frame[1]]);
            let right = i16::from_le_bytes([frame[2], frame[3]]);
            (f32::from(left) + f32::from(right)) / 65_536.0
        })
        .collect();
    downsampled(&mono)
}

pub fn downsampled(mono: &[f32]) -> Vec<f32> {
    let mut out = Vec::with_capacity(mono.len() / FACTOR);
    let mut downsampler = Downsampler::default();
    downsampler.push(mono, &mut out);
    downsampler.finish(&mut out);
    out
}

/// [`downsampled`] for sound that arrives a piece at a time, holding only
/// the few samples its filter still reads: what it gives is the same as
/// downsampling the whole at once.
pub struct Downsampler {
    taps: [f32; TAPS],
    /// The samples still read, the first of them `first` into the sound.
    held: Vec<f32>,
    first: usize,
    arrived: usize,
    given: usize,
}

impl Default for Downsampler {
    fn default() -> Self {
        Self {
            taps: filter(),
            held: Vec::new(),
            first: 0,
            arrived: 0,
            given: 0,
        }
    }
}

impl Downsampler {
    pub fn push(&mut self, mono: &[f32], out: &mut Vec<f32>) {
        let half = TAPS / 2;
        self.held.extend_from_slice(mono);
        self.arrived += mono.len();
        // A sample is whole once everything its filter reads has arrived.
        while self.given * FACTOR + half < self.arrived {
            out.push(self.sample(self.given * FACTOR));
            self.given += 1;
        }
        let needed = (self.given * FACTOR).saturating_sub(half);
        if needed > self.first {
            self.held
                .drain(..(needed - self.first).min(self.held.len()));
            self.first = needed;
        }
    }

    pub fn finish(mut self, out: &mut Vec<f32>) {
        while self.given < self.arrived / FACTOR {
            out.push(self.sample(self.given * FACTOR));
            self.given += 1;
        }
    }

    fn sample(&self, centre: usize) -> f32 {
        let half = TAPS / 2;
        self.taps
            .iter()
            .enumerate()
            .filter_map(|(at, tap)| {
                let index = (centre + at).checked_sub(half)?;
                self.held
                    .get(index.checked_sub(self.first)?)
                    .map(|sample| sample * tap)
            })
            .sum()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tone(hertz: f64, seconds: f64) -> Vec<f32> {
        (0..(RECORDED_RATE as f64 * seconds) as usize)
            .map(|at| {
                (2.0 * std::f64::consts::PI * hertz * at as f64 / RECORDED_RATE as f64).sin() as f32
            })
            .collect()
    }

    /// The loudest sample away from the edges, where the filter has whole
    /// input to work with.
    fn level(samples: &[f32]) -> f32 {
        samples[100..samples.len() - 100]
            .iter()
            .fold(0f32, |most, sample| most.max(sample.abs()))
    }

    #[test]
    fn speech_frequencies_pass_and_what_the_slower_rate_cannot_carry_does_not() {
        let speech = downsampled(&tone(440.0, 0.5));
        assert_eq!(speech.len(), RATE / 2);
        assert!((level(&speech) - 1.0).abs() < 0.02, "{}", level(&speech));
        let voice = downsampled(&tone(3_000.0, 0.5));
        assert!((level(&voice) - 1.0).abs() < 0.02, "{}", level(&voice));
        let hiss = downsampled(&tone(12_000.0, 0.5));
        assert!(level(&hiss) < 0.01, "{}", level(&hiss));
    }

    #[test]
    fn both_channels_are_heard_and_a_partial_frame_is_ignored() {
        let mut recorded = Vec::new();
        for _ in 0..300 {
            recorded.extend_from_slice(&16_384i16.to_le_bytes());
            recorded.extend_from_slice(&(-16_384i16).to_le_bytes());
        }
        let cancelled = listened(&recorded);
        assert_eq!(cancelled.len(), 100);
        assert!(cancelled.iter().all(|sample| sample.abs() < 1e-6));

        let mut recorded = Vec::new();
        for _ in 0..300 {
            recorded.extend_from_slice(&16_384i16.to_le_bytes());
            recorded.extend_from_slice(&16_384i16.to_le_bytes());
        }
        recorded.push(7);
        let steady = listened(&recorded);
        assert_eq!(steady.len(), 100);
        assert!((steady[50] - 0.5).abs() < 1e-3, "{}", steady[50]);
    }

    #[test]
    fn sound_downsampled_in_pieces_is_the_whole_downsampled() {
        let sound: Vec<f32> = (0..10_000)
            .map(|at| ((at * 7_919) % 1_000) as f32 / 1_000.0 - 0.5)
            .collect();
        let whole = downsampled(&sound);
        let mut pieces = Vec::new();
        let mut downsampler = Downsampler::default();
        for piece in sound.chunks(997) {
            downsampler.push(piece, &mut pieces);
        }
        downsampler.finish(&mut pieces);
        assert_eq!(pieces.len(), sound.len() / FACTOR);
        assert_eq!(pieces, whole);
    }
}
