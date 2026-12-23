//! The voices a theme's world module asks for with `audio_play_synth`, and
//! the mixer that sounds them on the theme's stereo stream.
//!
//! A voice is a bounded description, never samples. The mixer synthesises
//! each one sample by sample at [`STREAM_RATE`] in stereo, holds at most
//! [`MAX_SYNTH_VOICES_AT_ONCE`] of them in storage it never grows, and passes
//! everything through a limiter, so any number of voices an untrusted theme
//! asks for at full gain stays within full scale and every sample is finite.

use super::synthesis::{pan_gains, rise, FilterState, Random};
use super::{Filter, FilterKind, MAX_GAIN, MAX_MILLISECONDS, STREAM_RATE};
use std::f64::consts::{PI, TAU};
use std::ops::RangeInclusive;

#[cfg(test)]
#[path = "sound_synth_voices_tests.rs"]
mod tests;

pub const SYNTH_FREQUENCY_HZ: RangeInclusive<f32> = 20.0..=16_000.0;
pub const SYNTH_DURATION_MS: RangeInclusive<f32> = 1.0..=MAX_MILLISECONDS as f32;
pub const SYNTH_GAIN: RangeInclusive<f32> = 0.0..=MAX_GAIN as f32;

/// Voices sounding at once; a further one replaces the quietest.
pub const MAX_SYNTH_VOICES_AT_ONCE: usize = 16;

/// Harmonics a tone may have; fewer where higher ones would pass the band
/// limit, so a high saw stays a clean tone rather than folding back.
const MAX_PARTIALS: usize = 48;
/// Harmonics of a struck body.
const STRUCK_PARTIALS: usize = 16;
/// The highest partial, as a fraction of the stream rate (below Nyquist).
const BAND_LIMIT: f64 = 0.45;
/// The shortest fade in and out, so even a voice asking for none never clicks.
const ANTI_CLICK_MS: f64 = 2.0;
/// The loudest the limiter lets the mix through before its soft knee.
const LIMIT: f64 = 0.8;
/// How long the limiter takes to recover from its deepest reduction.
const LIMITER_RELEASE_MS: f64 = 150.0;
/// A harmonic this faint is silent; it is set to zero before its decay
/// takes it into subnormal numbers, which are slow on many processors.
const SILENT_PARTIAL: f64 = 1.0e-15;
/// Below this, what a replaced voice left behind has faded out.
const SILENT_REMAINDER: f64 = 1.0e-6;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SynthWaveform {
    Sine = 0,
    Triangle = 1,
    Saw = 2,
    /// A struck body: harmonics that ring and die away.
    DampedHarmonic = 3,
    FilteredNoiseBurst = 4,
}

impl SynthWaveform {
    pub const fn from_i32(raw: i32) -> Option<Self> {
        match raw {
            0 => Some(Self::Sine),
            1 => Some(Self::Triangle),
            2 => Some(Self::Saw),
            3 => Some(Self::DampedHarmonic),
            4 => Some(Self::FilteredNoiseBurst),
            _ => None,
        }
    }
}

/// One synthesised voice. [`SynthVoice::bounded`] brings every number into
/// its range; the mixer plays nothing else.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SynthVoice {
    pub waveform: SynthWaveform,
    pub frequency_hz: f32,
    pub duration_ms: f32,
    pub gain: f32,
    /// The fade in from silence, at most the duration.
    pub attack_ms: f32,
    /// The fade out to silence at the voice's end, at most the duration.
    pub decay_ms: f32,
    /// From dull (0) to bright (1).
    pub brightness: f32,
    /// From left (-1) to right (1).
    pub pan: f32,
}

impl SynthVoice {
    /// The voice with each number clamped to its range; none when a number
    /// is not finite.
    #[must_use]
    pub fn bounded(self) -> Option<Self> {
        let numbers = [
            self.frequency_hz,
            self.duration_ms,
            self.gain,
            self.attack_ms,
            self.decay_ms,
            self.brightness,
            self.pan,
        ];
        if numbers.iter().any(|number| !number.is_finite()) {
            return None;
        }
        let duration_ms = clamp(self.duration_ms, SYNTH_DURATION_MS);
        Some(Self {
            waveform: self.waveform,
            frequency_hz: clamp(self.frequency_hz, SYNTH_FREQUENCY_HZ),
            duration_ms,
            gain: clamp(self.gain, SYNTH_GAIN),
            attack_ms: self.attack_ms.clamp(0.0, duration_ms),
            decay_ms: self.decay_ms.clamp(0.0, duration_ms),
            brightness: self.brightness.clamp(0.0, 1.0),
            pan: self.pan.clamp(-1.0, 1.0),
        })
    }

    /// Stereo frames the voice lasts at [`STREAM_RATE`].
    #[must_use]
    pub fn frames(&self) -> usize {
        frames_for(f64::from(self.duration_ms))
    }
}

fn clamp(value: f32, range: RangeInclusive<f32>) -> f32 {
    value.clamp(*range.start(), *range.end())
}

fn rate() -> f64 {
    f64::from(STREAM_RATE)
}

fn frames_for(ms: f64) -> usize {
    (ms * rate() / 1_000.0).round().max(1.0) as usize
}

/// How a voice makes its sound: harmonics of one phase, where
/// `weights[n]` is the amplitude of harmonic `n + 1`, multiplied each frame
/// by `decays[n]`; or, with `noise`, filtered noise instead.
struct Tone {
    phase: f64,
    step: f64,
    count: usize,
    weights: [f64; MAX_PARTIALS],
    decays: [f64; MAX_PARTIALS],
    noise: Option<NoiseBurst>,
}

/// Deterministic white noise through a resonant low-pass filter.
struct NoiseBurst {
    random: Random,
    filter: FilterState,
    spec: Filter,
    coefficient: f64,
    scale: f64,
}

impl Tone {
    fn new(voice: &SynthVoice, seed: u64) -> Self {
        let frequency = f64::from(voice.frequency_hz);
        let brightness = f64::from(voice.brightness);
        let dullness = 1.0 - brightness;
        let band = ((BAND_LIMIT * rate() / frequency).floor() as usize).max(1);
        let mut weights = [0.0; MAX_PARTIALS];
        let mut decays = [1.0; MAX_PARTIALS];
        let mut noise = None;
        // A dull voice rolls its upper harmonics off; a bright one keeps them.
        let tilt = |n: f64| (-(n - 1.0) * dullness * 0.35).exp();
        let count = match voice.waveform {
            SynthWaveform::Sine => {
                weights[0] = 1.0;
                1
            }
            SynthWaveform::Triangle => {
                let count = band.min(MAX_PARTIALS);
                for (index, weight) in weights.iter_mut().enumerate().take(count) {
                    let n = index + 1;
                    if n % 2 == 1 {
                        let sign = if (n / 2) % 2 == 0 { 1.0 } else { -1.0 };
                        let n = n as f64;
                        *weight = 8.0 / (PI * PI) * sign / (n * n) * tilt(n);
                    }
                }
                count
            }
            SynthWaveform::Saw => {
                let count = band.min(MAX_PARTIALS);
                for (index, weight) in weights.iter_mut().enumerate().take(count) {
                    let sign = if index % 2 == 0 { 1.0 } else { -1.0 };
                    let n = (index + 1) as f64;
                    *weight = 2.0 / PI * sign / n * tilt(n);
                }
                count
            }
            SynthWaveform::DampedHarmonic => {
                let count = band.min(STRUCK_PARTIALS);
                // The fundamental rings for a good part of the voice; each
                // higher harmonic dies sooner, and sooner still when dull.
                let ring_ms = (f64::from(voice.duration_ms) * 0.35).max(5.0);
                let mut total = 0.0;
                for (index, (weight, decay)) in
                    weights.iter_mut().zip(&mut decays).enumerate().take(count)
                {
                    let n = (index + 1) as f64;
                    *weight = n.powf(-(1.0 + dullness));
                    total += *weight;
                    let ms = ring_ms / n.powf(0.5 + 1.5 * dullness);
                    *decay = (-1.0 / (ms * rate() / 1_000.0)).exp();
                }
                for weight in &mut weights[..count] {
                    *weight /= total;
                }
                count
            }
            SynthWaveform::FilteredNoiseBurst => {
                // Dull: a narrow resonance ringing at the frequency. Bright:
                // a flat band reaching two octaves above it.
                let cutoff = (frequency * 4.0_f64.powf(brightness)).min(BAND_LIMIT * rate());
                let resonance = std::f64::consts::FRAC_1_SQRT_2 + 5.3 * dullness;
                noise = Some(NoiseBurst {
                    random: Random(seed),
                    filter: FilterState::default(),
                    spec: Filter {
                        kind: FilterKind::LowPass,
                        hertz: cutoff,
                        end_hertz: None,
                        resonance,
                    },
                    coefficient: (PI * cutoff / rate()).tan(),
                    scale: 1.0 / resonance.sqrt(),
                });
                0
            }
        };
        Self {
            phase: 0.0,
            step: TAU * frequency / rate(),
            count,
            weights,
            decays,
            noise,
        }
    }

    fn sample(&mut self) -> f64 {
        if let Some(noise) = &mut self.noise {
            let white = noise.random.signed();
            return (noise.filter.sample(white, noise.coefficient, noise.spec) * noise.scale)
                .clamp(-1.0, 1.0);
        }
        // sin(nθ) for every harmonic from one sine and cosine.
        let (sine, cosine) = self.phase.sin_cos();
        let twice_cosine = 2.0 * cosine;
        let (mut previous, mut current) = (0.0, sine);
        let mut sum = 0.0;
        for (weight, decay) in self
            .weights
            .iter_mut()
            .zip(self.decays.iter())
            .take(self.count)
        {
            sum += *weight * current;
            *weight *= *decay;
            if weight.abs() < SILENT_PARTIAL {
                *weight = 0.0;
            }
            let next = twice_cosine * current - previous;
            previous = current;
            current = next;
        }
        self.phase += self.step;
        if self.phase >= TAU {
            self.phase -= TAU;
        }
        sum
    }
}

struct Playing {
    tone: Tone,
    gains: [f64; 2],
    gain: f64,
    frame: usize,
    frames: usize,
    attack: f64,
    release: f64,
    /// When it started, among the mixer's voices.
    order: u64,
    /// The frame it added last, so replacing it can fade that out.
    last: [f64; 2],
}

impl Playing {
    fn new(voice: &SynthVoice, seed: u64, order: u64) -> Self {
        let frames = voice.frames();
        let duration = f64::from(voice.duration_ms);
        let ramp = ANTI_CLICK_MS.min(duration / 2.0);
        let gain = f64::from(voice.gain);
        let [left, right] = pan_gains(f64::from(voice.pan));
        Self {
            tone: Tone::new(voice, seed),
            gains: [left * gain, right * gain],
            gain,
            frame: 0,
            frames,
            attack: frames_for(f64::from(voice.attack_ms).max(ramp)) as f64,
            release: frames_for(f64::from(voice.decay_ms).max(ramp)) as f64,
            order,
            last: [0.0; 2],
        }
    }

    /// How much of its fade out is left: a voice still rising, even one
    /// started this instant, has all of it, and a dying tail little.
    fn remaining(&self) -> f64 {
        ramp((self.frames as f64 - self.frame as f64) / self.release)
    }

    fn envelope(&self) -> f64 {
        ramp(self.frame as f64 / self.attack) * self.remaining()
    }

    /// Adds the next frame into `mixed`; false once the voice has ended.
    fn add(&mut self, mixed: &mut [f64; 2]) -> bool {
        if self.frame >= self.frames {
            return false;
        }
        let value = self.tone.sample() * self.envelope();
        self.frame += 1;
        self.last = if value.is_finite() {
            [value * self.gains[0], value * self.gains[1]]
        } else {
            [0.0; 2]
        };
        mixed[0] += self.last[0];
        mixed[1] += self.last[1];
        self.frame < self.frames
    }
}

/// Synthesised voices on one stereo stream.
pub struct SynthMixer {
    playing: Vec<Playing>,
    seed: u64,
    started: u64,
    /// The limiter's present gain, 1 when it holds nothing back.
    limiter: f64,
    release_step: f64,
    /// What replaced voices last sounded, fading out over
    /// [`ANTI_CLICK_MS`] so replacing one never clicks.
    remainder: [f64; 2],
    remainder_fade: f64,
}

impl SynthMixer {
    /// A silent mixer. Deterministic for a seed.
    #[must_use]
    pub fn new(seed: u64) -> Self {
        Self {
            playing: Vec::with_capacity(MAX_SYNTH_VOICES_AT_ONCE),
            seed,
            started: 0,
            limiter: 1.0,
            release_step: 1.0 / (LIMITER_RELEASE_MS * rate() / 1_000.0),
            remainder: [0.0; 2],
            // Four time constants within the anti-click time.
            remainder_fade: (-4.0 / (ANTI_CLICK_MS * rate() / 1_000.0)).exp(),
        }
    }

    /// Starts `voice`; false when it makes no sound. With
    /// [`MAX_SYNTH_VOICES_AT_ONCE`] already sounding, it replaces the one
    /// with the least of its fade out left at its gain, the oldest of equal
    /// ones; a voice still rising counts as whole, so a chord started at
    /// once keeps every note while dying tails make room.
    pub fn play(&mut self, voice: SynthVoice) -> bool {
        let Some(voice) = voice.bounded() else {
            return false;
        };
        if voice.gain <= 0.0 {
            return false;
        }
        self.seed = self.seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
        self.started = self.started.wrapping_add(1);
        let playing = Playing::new(&voice, self.seed, self.started);
        if self.playing.len() < MAX_SYNTH_VOICES_AT_ONCE {
            self.playing.push(playing);
        } else if let Some(quietest) = self.playing.iter_mut().min_by(|a, b| {
            (a.remaining() * a.gain)
                .total_cmp(&(b.remaining() * b.gain))
                .then(a.order.cmp(&b.order))
        }) {
            self.remainder[0] += quietest.last[0];
            self.remainder[1] += quietest.last[1];
            *quietest = playing;
        }
        true
    }

    /// Silences every voice at once.
    pub fn clear(&mut self) {
        self.playing.clear();
        self.limiter = 1.0;
        self.remainder = [0.0; 2];
    }

    /// Voices sounding now.
    #[must_use]
    pub fn voices(&self) -> usize {
        self.playing.len()
    }

    /// Nothing sounds and the limiter has let go, so the mixer leaves the
    /// stream untouched.
    #[must_use]
    pub fn idle(&self) -> bool {
        self.playing.is_empty() && self.limiter >= 1.0 && self.remainder == [0.0; 2]
    }

    fn voices_frame(&mut self) -> [f64; 2] {
        let mut mixed = self.remainder;
        for value in &mut self.remainder {
            *value *= self.remainder_fade;
            if value.abs() < SILENT_REMAINDER {
                *value = 0.0;
            }
        }
        self.playing.retain_mut(|voice| voice.add(&mut mixed));
        mixed
    }

    /// Holds `frame` within full scale: a reduction taken at once and let go
    /// slowly, then a soft knee, so a burst of voices swells rather than
    /// clips.
    fn limit(&mut self, frame: [f64; 2]) -> [f64; 2] {
        let frame = frame.map(|value| if value.is_finite() { value } else { 0.0 });
        let peak = frame[0].abs().max(frame[1].abs());
        let wanted = if peak > LIMIT { LIMIT / peak } else { 1.0 };
        self.limiter = if wanted < self.limiter {
            wanted
        } else {
            (self.limiter + self.release_step).min(wanted)
        };
        frame.map(|value| soft_clip(value * self.limiter))
    }

    /// Overwrites interleaved stereo samples with the voices alone, from -1
    /// to 1; an odd final sample is left silent.
    pub fn fill(&mut self, out: &mut [f32]) {
        let (frames, rest) = out.as_chunks_mut::<2>();
        for frame in frames {
            let voices = self.voices_frame();
            *frame = self.limit(voices).map(|value| value as f32);
        }
        rest.fill(0.0);
    }

    /// Adds the voices to interleaved stereo samples already holding the
    /// rest of the stream, limiting the sum. Leaves them untouched while
    /// [`Self::idle`].
    pub fn mix_into(&mut self, out: &mut [i16]) {
        if self.idle() {
            return;
        }
        let full = f64::from(i16::MAX);
        for frame in out.as_chunks_mut::<2>().0 {
            let voices = self.voices_frame();
            let mixed = [
                f64::from(frame[0]) / full + voices[0],
                f64::from(frame[1]) / full + voices[1],
            ];
            for (sample, value) in frame.iter_mut().zip(self.limit(mixed)) {
                *sample = (value * full).round() as i16;
            }
        }
    }
}

/// The interleaved stereo samples of `voice` alone, from -1 to 1; nothing
/// when it makes no sound. At most [`MAX_MILLISECONDS`] of PCM.
#[must_use]
pub fn render_synth_voice(voice: SynthVoice, seed: u64) -> Vec<f32> {
    let mut mixer = SynthMixer::new(seed);
    let Some(frames) = voice.bounded().map(|voice| voice.frames()) else {
        return Vec::new();
    };
    if !mixer.play(voice) {
        return Vec::new();
    }
    let mut out = vec![0.0; frames * 2];
    mixer.fill(&mut out);
    out
}

/// A raised-cosine rise from 0 to 1, without the cosine outside it.
fn ramp(value: f64) -> f64 {
    if value <= 0.0 {
        0.0
    } else if value >= 1.0 {
        1.0
    } else {
        rise(value)
    }
}

/// Linear to half scale, then a smooth knee that never reaches full scale.
fn soft_clip(value: f64) -> f64 {
    let magnitude = value.abs();
    let clipped = if magnitude <= 0.5 {
        value
    } else {
        value.signum() * (0.5 + 0.5 * ((magnitude - 0.5) / 0.5).tanh())
    };
    clipped.clamp(-1.0, 1.0)
}
