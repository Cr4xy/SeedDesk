//! Optional event synthesizer. No device, clock, filesystem input or unbounded loop.

use super::{between, Envelope, Note, Rendered, Synth, Waveform};
use serde::{Deserialize, Serialize};
use std::f64::consts::{PI, TAU};

#[cfg(test)]
#[path = "sound_synthesis_tests.rs"]
mod tests;

pub const MAX_POPS: u16 = 128;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct RenderOptions {
    pub seed: u64,
    /// -1 left, 0 centre, +1 right. Applied only to opt-in stereo definitions.
    pub pan: f64,
}

fn is_false(value: &bool) -> bool {
    !value
}
fn is_zero(value: &f64) -> bool {
    *value == 0.0
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Synthesis {
    #[serde(default, skip_serializing_if = "is_false")]
    pub stereo: bool,
    /// Applied independently to every voice, before mixing.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter: Option<Filter>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub variation: Option<Variation>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crackle: Option<Crackle>,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Voice {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waveform: Option<Waveform>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub envelope: Option<Envelope>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter: Option<Filter>,
    /// Linear frequency glide, reaching this frequency at the note's end.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub glide_hertz: Option<f64>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub vibrato: Option<Vibrato>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub modulation: Option<Modulation>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub pan: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Vibrato {
    pub hertz: f64,
    pub cents: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Modulation {
    /// Sine phase modulation, equivalent to FM at a constant index. The index
    /// decays exponentially, useful for electric-piano and metallic attacks.
    Fm {
        ratio: f64,
        index: f64,
        decay_ms: f64,
    },
    Ring {
        hertz: f64,
        mix: f64,
    },
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum FilterKind {
    LowPass,
    HighPass,
    BandPass,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Filter {
    pub kind: FilterKind,
    pub hertz: f64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub end_hertz: Option<f64>,
    /// Q: 0.5 is broad, larger values emphasise the cutoff.
    pub resonance: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Variation {
    pub pitch_cents: f64,
    pub timing_ms: f64,
    pub gain: f64,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Crackle {
    pub start_ms: f64,
    pub duration_ms: f64,
    pub pops_per_second: f64,
    pub max_pops: u16,
    pub hertz: [f64; 2],
    pub decay_ms: [f64; 2],
    pub gain: f64,
    pub pan_spread: f64,
}

fn envelope_valid(envelope: Envelope, duration: f64) -> bool {
    match envelope {
        Envelope::RaisedCosine => true,
        Envelope::Bell {
            attack_ms,
            decay_ms,
            release_ms,
            overtone,
            overtone_decay_ms,
        } => {
            [attack_ms, decay_ms, release_ms, overtone_decay_ms]
                .into_iter()
                .all(|v| between(v, 1.0, 3_000.0))
                && attack_ms <= duration
                && release_ms <= duration
                && between(overtone, 0.0, 0.5)
        }
        Envelope::Adsr {
            attack_ms,
            decay_ms,
            sustain,
            release_ms,
        } => {
            [attack_ms, decay_ms, release_ms]
                .into_iter()
                .all(|v| between(v, 0.1, 3_000.0))
                && attack_ms + decay_ms + release_ms <= duration
                && between(sustain, 0.0, 1.0)
        }
    }
}

pub(super) fn filter_valid(filter: Filter) -> bool {
    between(filter.hertz, 20.0, 12_000.0)
        && filter.end_hertz.is_none_or(|v| between(v, 20.0, 12_000.0))
        && between(filter.resonance, 0.5, 8.0)
}

pub(super) fn validate(synth: &Synth) -> Result<(), String> {
    for note in &synth.notes {
        let voice = note.voice.unwrap_or_default();
        if !envelope_valid(synth.envelope, note.duration_ms)
            || voice
                .envelope
                .is_some_and(|v| !envelope_valid(v, note.duration_ms))
            || voice.filter.is_some_and(|v| !filter_valid(v))
            || !between(voice.pan, -1.0, 1.0)
            || voice
                .glide_hertz
                .is_some_and(|v| !between(v, 20.0, 8_000.0))
            || voice
                .vibrato
                .is_some_and(|v| !between(v.hertz, 0.1, 20.0) || !between(v.cents, 0.0, 100.0))
            || voice.modulation.is_some_and(|v| match v {
                Modulation::Fm {
                    ratio,
                    index,
                    decay_ms,
                } => {
                    !between(ratio, 0.125, 8.0)
                        || !between(index, 0.0, 8.0)
                        || !between(decay_ms, 1.0, 3_000.0)
                }
                Modulation::Ring { hertz, mix } => {
                    !between(hertz, 0.1, 8_000.0) || !between(mix, 0.0, 1.0)
                }
            })
        {
            return Err("voice needs bounded pitch, pan, modulation, filter and an envelope fitting the note".into());
        }
    }
    if let Some(engine) = synth.synthesis.as_deref() {
        if engine.filter.is_some_and(|v| !filter_valid(v))
            || engine.variation.is_some_and(|v| {
                !between(v.pitch_cents, 0.0, 50.0)
                    || !between(v.timing_ms, 0.0, 20.0)
                    || !between(v.gain, 0.0, 0.25)
            })
        {
            return Err("synthesis needs bounded filter and pitch/timing/gain variation".into());
        }
        if let Some(c) = engine.crackle {
            if !between(c.start_ms, 0.0, f64::from(synth.milliseconds))
                || !between(c.duration_ms, 1.0, f64::from(synth.milliseconds))
                || c.start_ms + c.duration_ms > f64::from(synth.milliseconds)
                || !between(c.pops_per_second, 0.1, 120.0)
                || !(1..=MAX_POPS).contains(&c.max_pops)
                || !c.hertz.into_iter().all(|v| between(v, 20.0, 8_000.0))
                || c.hertz[0] > c.hertz[1]
                || !c.decay_ms.into_iter().all(|v| between(v, 1.0, 30.0))
                || c.decay_ms[0] > c.decay_ms[1]
                || !between(c.gain, 0.0, 1.0)
                || !between(c.pan_spread, 0.0, 1.0)
            {
                return Err(
                    "crackle needs bounded timing, rate, 1–128 pops, pitch, decay, gain and pan"
                        .into(),
                );
            }
        }
    }
    Ok(())
}

pub(super) fn enhanced(synth: &Synth) -> bool {
    synth.synthesis.is_some()
        || synth.notes.iter().any(|n| n.voice.is_some())
        || matches!(synth.envelope, Envelope::Adsr { .. })
        || matches!(
            synth.waveform,
            Waveform::WhiteNoise | Waveform::PinkNoise | Waveform::BrownNoise
        )
}

/// SplitMix64: fixed integer arithmetic; independent of platform RNGs.
pub(super) struct Random(pub(super) u64);
impl Random {
    pub(super) fn unit(&mut self) -> f64 {
        self.0 = self.0.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = self.0;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        // Open interval: ln() for Poisson intervals is always finite.
        ((z >> 40) as f64 + 0.5) / f64::from(1_u32 << 24)
    }
    pub(super) fn signed(&mut self) -> f64 {
        self.unit() * 2.0 - 1.0
    }
    pub(super) fn range(&mut self, range: [f64; 2]) -> f64 {
        range[0] + (range[1] - range[0]) * self.unit()
    }
}

#[derive(Default)]
pub(super) struct Noise {
    pink: [f64; 3],
    brown: f64,
}
impl Noise {
    pub(super) fn sample(
        &mut self,
        waveform: Waveform,
        phase: f64,
        random: &mut Random,
        index: usize,
    ) -> f64 {
        match waveform {
            Waveform::Sine => phase.sin(),
            Waveform::Triangle => phase.sin().asin() * 2.0 / PI,
            Waveform::Square => {
                if phase.sin() >= 0.0 {
                    1.0
                } else {
                    -1.0
                }
            }
            Waveform::Noise => super::noise(index, (phase / TAU) as u64),
            Waveform::WhiteNoise => random.signed(),
            Waveform::PinkNoise => {
                let white = random.signed();
                // Three independent low-pass bands approximate a -3 dB/octave slope.
                for (state, a) in self.pink.iter_mut().zip([0.997, 0.97, 0.7]) {
                    *state = a * *state + (1.0 - a).sqrt() * white;
                }
                (self.pink.iter().sum::<f64>() + white * 0.2) * 0.18
            }
            Waveform::BrownNoise => {
                self.brown = (self.brown + random.signed() * 0.08) * 0.995;
                self.brown
            }
        }
    }
}

/// Topology-preserving state-variable filter, stable through cutoff sweeps.
#[derive(Default)]
pub(super) struct FilterState {
    ic1: f64,
    ic2: f64,
}
impl FilterState {
    pub(super) fn sample(&mut self, input: f64, g: f64, filter: Filter) -> f64 {
        let k = 1.0 / filter.resonance;
        let a = 1.0 / (1.0 + g * (g + k));
        let v1 = a * (self.ic1 + g * (input - self.ic2));
        let v2 = self.ic2 + g * v1;
        self.ic1 = 2.0 * v1 - self.ic1;
        self.ic2 = 2.0 * v2 - self.ic2;
        match filter.kind {
            FilterKind::LowPass => v2,
            FilterKind::BandPass => v1 * k,
            FilterKind::HighPass => input - k * v1 - v2,
        }
    }
}

pub(super) fn rise(value: f64) -> f64 {
    0.5 - 0.5 * (PI * value.clamp(0.0, 1.0)).cos()
}
fn envelope(envelope: Envelope, ms: f64, duration: f64) -> f64 {
    match envelope {
        Envelope::RaisedCosine => 0.5 - 0.5 * (TAU * ms / duration).cos(),
        Envelope::Bell {
            attack_ms,
            decay_ms,
            release_ms,
            ..
        } => rise(ms / attack_ms) * (-ms / decay_ms).exp() * rise((duration - ms) / release_ms),
        Envelope::Adsr {
            attack_ms,
            decay_ms,
            sustain,
            release_ms,
        } => {
            let level = if ms < attack_ms {
                rise(ms / attack_ms)
            } else if ms < attack_ms + decay_ms {
                1.0 - (1.0 - sustain) * rise((ms - attack_ms) / decay_ms)
            } else {
                sustain
            };
            level * rise((duration - ms) / release_ms)
        }
    }
}

pub(super) fn pan_gains(pan: f64) -> [f64; 2] {
    let angle = (pan.clamp(-1.0, 1.0) + 1.0) * PI / 4.0;
    [angle.cos(), angle.sin()]
}

struct Mix {
    rate: f64,
    channels: usize,
    samples: Vec<f64>,
}
impl Mix {
    fn add(&mut self, frame: usize, value: f64, gains: [f64; 2]) {
        if self.channels == 1 {
            self.samples[frame] += value;
        } else {
            for (sample, gain) in self.samples[frame * 2..frame * 2 + 2].iter_mut().zip(gains) {
                *sample += value * gain;
            }
        }
    }
    fn note(
        &mut self,
        note: &Note,
        synth: &Synth,
        options: RenderOptions,
        index: usize,
        random: &mut Random,
    ) {
        let engine = synth.synthesis.as_deref().copied().unwrap_or_default();
        let voice = note.voice.unwrap_or_default();
        let variation = engine.variation.unwrap_or(Variation {
            pitch_cents: 0.0,
            timing_ms: 0.0,
            gain: 0.0,
        });
        let pitch = 2.0_f64.powf(random.signed() * variation.pitch_cents / 1_200.0);
        let duration = note.duration_ms;
        let start = (note.start_ms + random.signed() * variation.timing_ms)
            .clamp(0.0, f64::from(synth.milliseconds) - duration);
        let gain = note.gain * (1.0 + random.signed() * variation.gain);
        let first = (start / 1_000.0 * self.rate).round() as usize;
        let frames = (duration / 1_000.0 * self.rate).round() as usize;
        let available = self.samples.len() / self.channels;
        let gains = pan_gains(voice.pan + options.pan);
        let waveform = voice.waveform.unwrap_or(synth.waveform);
        let amplitude = voice.envelope.unwrap_or(synth.envelope);
        let filter = voice.filter.or(engine.filter);
        let mut state = FilterState::default();
        let mut noise = Noise::default();
        let mut phase = 0.0;
        for offset in 0..frames.min(available.saturating_sub(first)) {
            let ms = offset as f64 / self.rate * 1_000.0;
            let position = ms / duration;
            let vibrato = voice.vibrato.map_or(1.0, |v| {
                2.0_f64.powf(v.cents * (TAU * v.hertz * ms / 1_000.0).sin() / 1_200.0)
            });
            let hz = (note.hertz
                + (voice.glide_hertz.unwrap_or(note.hertz) - note.hertz) * position)
                * pitch
                * vibrato;
            let modulated = match voice.modulation {
                Some(Modulation::Fm {
                    ratio,
                    index,
                    decay_ms,
                }) => phase + index * (-ms / decay_ms).exp() * (phase * ratio).sin(),
                _ => phase,
            };
            let mut wave = noise.sample(waveform, modulated, random, index);
            if let Envelope::Bell {
                overtone,
                overtone_decay_ms,
                ..
            } = amplitude
            {
                wave += overtone * (-ms / overtone_decay_ms).exp() * (2.0 * phase).sin();
            }
            if let Some(Modulation::Ring { hertz, mix }) = voice.modulation {
                wave *= 1.0 - mix + mix * (TAU * hertz * ms / 1_000.0).sin();
            }
            if let Some(filter) = filter {
                let hz = filter.hertz
                    + (filter.end_hertz.unwrap_or(filter.hertz) - filter.hertz) * position;
                wave = state.sample(wave, (PI * hz / self.rate).tan(), filter);
            }
            // The envelope follows the filter so filter memory cannot click at the cut.
            let value = gain * envelope(amplitude, ms, duration) * wave;
            self.add(first + offset, value, gains);
            phase += TAU * hz / self.rate;
        }
    }

    fn crackle(&mut self, crackle: Crackle, options: RenderOptions, random: &mut Random) {
        let mut ms = crackle.start_ms;
        let end = crackle.start_ms + crackle.duration_ms;
        let available = self.samples.len() / self.channels;
        for _ in 0..crackle.max_pops {
            ms += -random.unit().ln() * 1_000.0 / crackle.pops_per_second;
            if ms >= end {
                break;
            }
            let first = (ms * self.rate / 1_000.0).round() as usize;
            let hz = random.range(crackle.hertz);
            let decay = random.range(crackle.decay_ms);
            let gain = crackle.gain * random.range([0.25, 1.0]);
            let gains = pan_gains(options.pan + crackle.pan_spread * random.signed());
            // Four time constants, at most 120 ms per pop, never beyond the region.
            let duration = (decay * 4.0).min(end - ms);
            let frames = (duration * self.rate / 1_000.0) as usize;
            let mut noise = 0.0;
            for offset in 0..frames.min(available.saturating_sub(first)) {
                let t = offset as f64 / self.rate * 1_000.0;
                noise = noise * 0.65 + random.signed() * 0.35;
                let body = (TAU * hz * t / 1_000.0).sin() * 0.55 + noise * 0.45;
                let env = rise(t / 0.3) * (-t / decay).exp() * rise((duration - t) / 1.0);
                self.add(first + offset, gain * env * body, gains);
            }
        }
    }
}

pub(super) fn render(synth: &Synth, options: RenderOptions) -> Rendered {
    // Caller validates every count/number before any PCM or working allocation.
    let engine = synth.synthesis.as_deref().copied().unwrap_or_default();
    let channels = if engine.stereo { 2 } else { 1 };
    let frames = (synth.rate * synth.milliseconds / 1_000) as usize;
    let mut mix = Mix {
        rate: f64::from(synth.rate),
        channels,
        samples: vec![0.0; frames * channels],
    };
    let mut random = Random(options.seed);
    for (index, note) in synth.notes.iter().enumerate() {
        mix.note(note, synth, options, index, &mut random);
    }
    if let Some(crackle) = engine.crackle {
        mix.crackle(crackle, options, &mut random);
    }
    let peak = mix
        .samples
        .iter()
        .fold(0.0_f64, |peak, v| peak.max(v.abs()));
    // Applied alongside normalization so common gain variation is not cancelled by / peak.
    let attenuation = 1.0 - engine.variation.map_or(0.0, |v| v.gain) * random.unit();
    let scale = if peak > f64::EPSILON {
        synth.gain * attenuation / peak
    } else {
        0.0
    };
    let mut samples = mix
        .samples
        .into_iter()
        .map(|v| (v * scale * f64::from(i16::MAX)).round() as i16)
        .collect::<Vec<_>>();
    if synth.reverse {
        // Reverse frames, preserving left/right order.
        for first in 0..frames / 2 {
            for channel in 0..channels {
                samples.swap(
                    first * channels + channel,
                    (frames - first - 1) * channels + channel,
                );
            }
        }
    }
    Rendered {
        rate: synth.rate,
        channels: channels as u8,
        samples,
    }
}

impl Rendered {
    /// Keep a synthesized event for listening without ever opening a sound device.
    pub fn write_wav(&self, mut output: impl std::io::Write) -> std::io::Result<()> {
        if ![1, 2].contains(&self.channels)
            || ![44_100, 48_000].contains(&self.rate)
            || self.samples.is_empty()
            || !self
                .samples
                .len()
                .is_multiple_of(usize::from(self.channels))
            || self.samples.len()
                > (self.rate * super::MAX_MILLISECONDS / 1_000) as usize
                    * usize::from(self.channels)
        {
            return Err(std::io::Error::new(
                std::io::ErrorKind::InvalidInput,
                "WAV needs bounded mono or stereo event PCM",
            ));
        }
        let size = (self.samples.len() * 2) as u32;
        output.write_all(b"RIFF")?;
        output.write_all(&(36 + size).to_le_bytes())?;
        output.write_all(b"WAVEfmt ")?;
        output.write_all(&16_u32.to_le_bytes())?;
        output.write_all(&1_u16.to_le_bytes())?;
        output.write_all(&u16::from(self.channels).to_le_bytes())?;
        output.write_all(&self.rate.to_le_bytes())?;
        output.write_all(&(self.rate * u32::from(self.channels) * 2).to_le_bytes())?;
        output.write_all(&(u16::from(self.channels) * 2).to_le_bytes())?;
        output.write_all(&16_u16.to_le_bytes())?;
        output.write_all(b"data")?;
        output.write_all(&size.to_le_bytes())?;
        for sample in &self.samples {
            output.write_all(&sample.to_le_bytes())?;
        }
        output.flush()
    }
}
