//! Pure-arithmetic ambient bed and keystroke PCM synthesis; allocates/wakes nothing when off. Never
//! loops: a 64-bit PRNG drives filtered noise/tones, Poisson crackle, episodes, and bounded event
//! [`Sound`]s seamlessly.

use super::synthesis::{filter_valid, pan_gains, rise, FilterState, Noise, Random};
use super::{between, Filter, RenderOptions, SampleBank, Sound, Waveform, MAX_MILLISECONDS};
use serde::{Deserialize, Serialize};
use std::f64::consts::{PI, TAU};
use std::sync::Arc;

#[cfg(test)]
#[path = "sound_ambient_tests.rs"]
mod tests;

/// Every bed and keystroke plays on one stereo stream at this rate.
pub const RATE: u32 = 48_000;
/// The loudest the whole bed is asked to be, as a fraction of full scale.
pub const MAX_AMBIENT_GAIN: f64 = 0.25;
pub const MAX_BEDS: usize = 6;
pub const MAX_LAYERS: usize = 6;
pub const MAX_LAYER_SOUNDS: usize = 4;
/// Scheduled sounds playing at once; a layer firing beyond it stays quiet.
pub const MAX_VOICES: usize = 8;
/// Keystrokes sounding at once; a further one replaces the oldest.
pub const MAX_KEYSTROKES: usize = 6;
/// Crackle pops sounding at once in one bed layer.
pub const MAX_BED_POPS: usize = 16;
/// Seconds of scheduled sound rendered per second of bed, at most: the sum
/// over layers of their longest sound divided by their shortest interval.
pub const MAX_RENDER_LOAD: f64 = 2.0;
/// Drift, presence and filter coefficients change once per this many frames.
const CONTROL_FRAMES: usize = 32;

fn is_zero(value: &f64) -> bool {
    *value == 0.0
}

/// A theme's background bed. Every member is bounded by [`Ambient::validate`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Ambient {
    pub gain: f64,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub beds: Vec<Bed>,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub layers: Vec<Layer>,
}

/// One continuous layer: a tone or noise, crackle, or both.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Bed {
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub waveform: Option<Waveform>,
    /// Pitch of a tone, or how often sample-and-hold `noise` changes. The
    /// coloured noises ignore it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub hertz: Option<f64>,
    pub gain: f64,
    /// With a drift, the cutoff wanders between `hertz` and `end_hertz`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub filter: Option<Filter>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub drift: Option<Drift>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presence: Option<Presence>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub crackle: Option<BedCrackle>,
    #[serde(default, skip_serializing_if = "is_zero")]
    pub pan: f64,
    /// 0 plays one noise in both speakers; 1 plays independent noise in each.
    #[serde(default, skip_serializing_if = "is_zero")]
    pub width: f64,
}

/// A slow random wander: a new target every `seconds`, eased towards.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Drift {
    pub seconds: [f64; 2],
    /// How far level and crackle rate swing either side, 0–1.
    pub depth: f64,
}

/// Episodes: absent for a while, fading in, present for a while, fading out.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Presence {
    pub absent_seconds: [f64; 2],
    pub present_seconds: [f64; 2],
    pub fade_seconds: f64,
}

/// Endless Poisson crackle, the streaming relative of an event's crackle.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct BedCrackle {
    pub pops_per_second: f64,
    pub hertz: [f64; 2],
    pub decay_ms: [f64; 2],
    pub gain: f64,
    pub pan_spread: f64,
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Order {
    #[default]
    Random,
    Cycle,
}

fn is_random(order: &Order) -> bool {
    *order == Order::Random
}

/// Short sounds dropped into the bed at random intervals.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Layer {
    pub sounds: Vec<Sound>,
    #[serde(default, skip_serializing_if = "is_random")]
    pub order: Order,
    pub interval_seconds: [f64; 2],
    pub gain: [f64; 2],
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pan: Option<[f64; 2]>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub presence: Option<Presence>,
}

/// What kind of key went down. Never which character.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Keystroke {
    Ordinary,
    Enter,
    Backspace,
    Space,
}

impl Keystroke {
    pub const ALL: [Self; 4] = [Self::Ordinary, Self::Enter, Self::Backspace, Self::Space];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Ordinary => "typing_ordinary",
            Self::Enter => "typing_enter",
            Self::Backspace => "typing_backspace",
            Self::Space => "typing_space",
        }
    }
}

/// Per-keystroke sounds. A missing kind sounds like an ordinary key.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Typing {
    pub ordinary: Sound,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub enter: Option<Sound>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub backspace: Option<Sound>,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub space: Option<Sound>,
}

impl Typing {
    pub fn get(&self, key: Keystroke) -> &Sound {
        match key {
            Keystroke::Ordinary => None,
            Keystroke::Enter => self.enter.as_ref(),
            Keystroke::Backspace => self.backspace.as_ref(),
            Keystroke::Space => self.space.as_ref(),
        }
        .unwrap_or(&self.ordinary)
    }

    pub fn validate(&self) -> Result<(), String> {
        for key in Keystroke::ALL {
            streamable(self.get(key), true)
                .map_err(|reason| format!("The {} sound is invalid: {reason}", key.name()))?;
        }
        Ok(())
    }
}

/// Mixed into the stream: synthesized at the stream's rate, verified bundle
/// audio sample (resampled to [`RATE`]), or silent.
fn streamable(sound: &Sound, silent: bool) -> Result<(), String> {
    sound.validate()?;
    match sound {
        Sound::Silent if silent => Ok(()),
        Sound::Synthesized(synth) if synth.rate == RATE => Ok(()),
        Sound::Sample { .. } => Ok(()),
        _ => Err(
            "use a sound synthesized at 48,000 samples per second or a bundle audio sample".into(),
        ),
    }
}

fn range_valid(range: [f64; 2], low: f64, high: f64) -> bool {
    range.into_iter().all(|v| between(v, low, high)) && range[0] <= range[1]
}

fn presence_valid(presence: Presence) -> bool {
    range_valid(presence.absent_seconds, 1.0, 600.0)
        && range_valid(presence.present_seconds, 1.0, 600.0)
        && between(presence.fade_seconds, 0.1, 30.0)
}

impl Ambient {
    pub fn validate(&self) -> Result<(), String> {
        if !between(self.gain, 0.0, MAX_AMBIENT_GAIN)
            || self.beds.len() > MAX_BEDS
            || self.layers.len() > MAX_LAYERS
            || self.beds.is_empty() && self.layers.is_empty()
        {
            return Err(
                "the ambient bed needs gain 0–0.25, 1–6 bed layers or 1–6 scheduled layers".into(),
            );
        }
        for bed in &self.beds {
            let tonal = matches!(
                bed.waveform,
                Some(Waveform::Sine | Waveform::Triangle | Waveform::Square | Waveform::Noise)
            );
            if bed.waveform.is_none() && bed.crackle.is_none()
                || tonal != bed.hertz.is_some()
                || bed.hertz.is_some_and(|v| !between(v, 20.0, 8_000.0))
                || !between(bed.gain, 0.0, 1.0)
                || !between(bed.pan, -1.0, 1.0)
                || !between(bed.width, 0.0, 1.0)
                || bed.filter.is_some_and(|v| !filter_valid(v))
                || bed.drift.is_some_and(|v| {
                    !range_valid(v.seconds, 0.05, 120.0) || !between(v.depth, 0.0, 1.0)
                })
                || bed.presence.is_some_and(|v| !presence_valid(v))
                || bed.crackle.is_some_and(|c| {
                    !between(c.pops_per_second, 0.1, 120.0)
                        || !range_valid(c.hertz, 20.0, 8_000.0)
                        || !range_valid(c.decay_ms, 1.0, 30.0)
                        || !between(c.gain, 0.0, 1.0)
                        || !between(c.pan_spread, 0.0, 1.0)
                })
            {
                return Err("a bed layer needs a waveform or crackle, a pitch exactly for tones, and bounded gain, pan, width, filter, drift, presence and crackle".into());
            }
        }
        let mut load = 0.0;
        for layer in &self.layers {
            if layer.sounds.is_empty()
                || layer.sounds.len() > MAX_LAYER_SOUNDS
                || !range_valid(layer.interval_seconds, 0.25, 600.0)
                || !range_valid(layer.gain, 0.0, 1.0)
                || layer.pan.is_some_and(|v| !range_valid(v, -1.0, 1.0))
                || layer.presence.is_some_and(|v| !presence_valid(v))
            {
                return Err("a scheduled layer needs 1–4 sounds, intervals 0.25–600 s and bounded gain, pan and presence".into());
            }
            let mut longest = 0;
            for sound in &layer.sounds {
                streamable(sound, false)?;
                match sound {
                    Sound::Synthesized(synth) => longest = longest.max(synth.milliseconds),
                    Sound::Sample { .. } => longest = longest.max(MAX_MILLISECONDS),
                    _ => {}
                }
            }
            load += f64::from(longest) / 1_000.0 / layer.interval_seconds[0];
        }
        if load > MAX_RENDER_LOAD {
            return Err("the scheduled layers would render more than two seconds of sound every second; lengthen their intervals".into());
        }
        Ok(())
    }
}

/// Cosine-eased wander between random targets in −1…1.
struct Wander {
    from: f64,
    to: f64,
    at: f64,
    length: f64,
}

impl Wander {
    fn new() -> Self {
        Self {
            from: 0.0,
            to: 0.0,
            at: 0.0,
            length: 0.0,
        }
    }
    fn advance(&mut self, drift: Drift, seconds: f64, random: &mut Random) -> f64 {
        self.at += seconds;
        if self.at >= self.length {
            self.from = self.to;
            self.to = random.signed();
            self.at = 0.0;
            self.length = random.range(drift.seconds);
        }
        self.from + (self.to - self.from) * rise(self.at / self.length)
    }
}

struct Episode {
    present: bool,
    left: f64,
    level: f64,
}

impl Episode {
    fn new(presence: Option<Presence>, random: &mut Random) -> Self {
        match presence {
            // Start part way through an absence, so the first appearance is
            // not the same few seconds into every session.
            Some(presence) => Self {
                present: false,
                left: random.range([0.0, presence.absent_seconds[1]]),
                level: 0.0,
            },
            None => Self {
                present: true,
                left: f64::INFINITY,
                level: 1.0,
            },
        }
    }
    fn advance(&mut self, presence: Option<Presence>, seconds: f64, random: &mut Random) -> f64 {
        let Some(presence) = presence else {
            return 1.0;
        };
        self.left -= seconds;
        if self.left <= 0.0 {
            self.present = !self.present;
            self.left = random.range(if self.present {
                presence.present_seconds
            } else {
                presence.absent_seconds
            });
        }
        let step = seconds / presence.fade_seconds;
        self.level = if self.present {
            (self.level + step).min(1.0)
        } else {
            (self.level - step).max(0.0)
        };
        rise(self.level)
    }
}

struct Pop {
    at: usize,
    frames: usize,
    hertz: f64,
    decay_ms: f64,
    gain: f64,
    gains: [f64; 2],
    noise: f64,
}

struct BedState {
    bed: Bed,
    noise: [Noise; 2],
    filters: [FilterState; 2],
    phase: f64,
    /// Sample-and-hold `noise`'s current value.
    held: Option<f64>,
    wander: Wander,
    episode: Episode,
    pops: Vec<Pop>,
    next_pop: f64,
    // Control-rate values, refreshed every CONTROL_FRAMES.
    level: f64,
    rate: f64,
    coefficient: f64,
    gains: [f64; 2],
}

impl BedState {
    fn new(bed: Bed, random: &mut Random) -> Self {
        Self {
            bed,
            noise: [Noise::default(), Noise::default()],
            filters: [FilterState::default(), FilterState::default()],
            phase: 0.0,
            held: None,
            wander: Wander::new(),
            episode: Episode::new(bed.presence, random),
            pops: Vec::with_capacity(if bed.crackle.is_some() {
                MAX_BED_POPS
            } else {
                0
            }),
            next_pop: 0.0,
            level: 0.0,
            rate: 0.0,
            coefficient: 0.0,
            gains: pan_gains(bed.pan),
        }
    }

    fn control(&mut self, random: &mut Random) {
        let seconds = CONTROL_FRAMES as f64 / f64::from(RATE);
        let presence = self.episode.advance(self.bed.presence, seconds, random);
        let (wander, depth) = match self.bed.drift {
            Some(drift) => (self.wander.advance(drift, seconds, random), drift.depth),
            None => (0.0, 0.0),
        };
        self.level = self.bed.gain * presence * (1.0 + depth * wander).max(0.0);
        self.rate = presence * (1.0 + depth * wander).max(0.0);
        if let Some(filter) = self.bed.filter {
            let position = if self.bed.drift.is_some() {
                0.5 + 0.5 * wander
            } else {
                0.0
            };
            let hertz =
                filter.hertz + (filter.end_hertz.unwrap_or(filter.hertz) - filter.hertz) * position;
            self.coefficient = (PI * hertz / f64::from(RATE)).tan();
        }
    }

    fn source(&mut self, channel: usize, random: &mut Random) -> f64 {
        let Some(waveform) = self.bed.waveform else {
            return 0.0;
        };
        let value = match waveform {
            Waveform::Sine | Waveform::Triangle | Waveform::Square | Waveform::Noise => {
                // One oscillator, panned; its phase stays wrapped so precision
                // never decays however long the bed plays.
                let step = self.bed.hertz.unwrap_or(440.0) / f64::from(RATE);
                let value = match waveform {
                    Waveform::Sine => (TAU * self.phase).sin(),
                    Waveform::Triangle => 1.0 - 4.0 * (self.phase - 0.5).abs(),
                    Waveform::Square => {
                        if self.phase < 0.5 {
                            1.0
                        } else {
                            -1.0
                        }
                    }
                    _ => match self.held {
                        Some(held) if self.phase + step < 1.0 => held,
                        _ => *self.held.insert(random.signed()),
                    },
                };
                self.phase = (self.phase + step).fract();
                value
            }
            coloured => self.noise[channel].sample(coloured, 0.0, random, 0),
        };
        match self.bed.filter {
            Some(filter) => self.filters[channel].sample(value, self.coefficient, filter),
            None => value,
        }
    }

    fn frame(&mut self, random: &mut Random) -> [f64; 2] {
        let mut out = [0.0; 2];
        if self.bed.waveform.is_some() {
            let tonal = self.bed.hertz.is_some();
            let left = self.source(0, random);
            if tonal {
                out = [left * self.gains[0], left * self.gains[1]];
            } else if self.bed.width > 0.0 {
                let right = self.source(1, random);
                let mid = (left + right) * 0.5;
                let width = self.bed.width;
                out = [
                    (mid + (left - mid) * width) * self.gains[0],
                    (mid + (right - mid) * width) * self.gains[1],
                ];
            } else {
                out = [left * self.gains[0], left * self.gains[1]];
            }
            out = [out[0] * self.level, out[1] * self.level];
        }
        if let Some(crackle) = self.bed.crackle {
            self.next_pop -= 1.0 / f64::from(RATE);
            if self.next_pop <= 0.0 {
                if self.rate > 0.0 && self.pops.len() < MAX_BED_POPS {
                    let decay_ms = random.range(crackle.decay_ms);
                    self.pops.push(Pop {
                        at: 0,
                        frames: (decay_ms * 4.0 * f64::from(RATE) / 1_000.0) as usize,
                        hertz: random.range(crackle.hertz),
                        decay_ms,
                        gain: self.bed.gain
                            * crackle.gain
                            * random.range([0.25, 1.0])
                            * self.rate.min(1.0),
                        gains: pan_gains(self.bed.pan + crackle.pan_spread * random.signed()),
                        noise: 0.0,
                    });
                }
                // Exponential intervals at the drifting rate; an absent
                // episode waits a moment and asks again.
                self.next_pop = if self.rate > 0.0 {
                    -random.unit().ln() / (crackle.pops_per_second * self.rate)
                } else {
                    0.05
                }
                .min(60.0);
            }
            let rate = f64::from(RATE);
            self.pops.retain_mut(|pop| {
                let t = pop.at as f64 / rate * 1_000.0;
                pop.noise = pop.noise * 0.65 + random.signed() * 0.35;
                let body = (TAU * pop.hertz * t / 1_000.0).sin() * 0.55 + pop.noise * 0.45;
                let duration = pop.frames as f64 / rate * 1_000.0;
                let value = pop.gain
                    * rise(t / 0.3)
                    * (-t / pop.decay_ms).exp()
                    * rise((duration - t) / 1.0)
                    * body;
                out[0] += value * pop.gains[0];
                out[1] += value * pop.gains[1];
                pop.at += 1;
                pop.at < pop.frames
            });
        }
        out
    }
}

struct LayerState {
    layer: Layer,
    /// Seconds until the layer next fires.
    wait: f64,
    next: usize,
    episode: Episode,
}

struct Voice {
    samples: Vec<i16>,
    channels: usize,
    at: usize,
    gain: f64,
    gains: [f64; 2],
}

impl Voice {
    fn new(rendered: super::Rendered, gain: f64, pan: f64) -> Self {
        Self {
            channels: usize::from(rendered.channels),
            samples: rendered.samples,
            at: 0,
            gain,
            // A stereo rendering was already panned by the synthesizer.
            gains: if rendered.channels == 2 {
                [1.0, 1.0]
            } else {
                pan_gains(pan)
            },
        }
    }
    /// Adds this voice's next frame; false once it has finished.
    fn add(&mut self, out: &mut [f64; 2]) -> bool {
        let scale = self.gain / f64::from(i16::MAX);
        if self.channels == 2 {
            out[0] += f64::from(self.samples[self.at]) * scale;
            out[1] += f64::from(self.samples[self.at + 1]) * scale;
        } else {
            let value = f64::from(self.samples[self.at]) * scale;
            out[0] += value * self.gains[0];
            out[1] += value * self.gains[1];
        }
        self.at += self.channels;
        self.at < self.samples.len()
    }
}

/// A soft knee above half scale, so a crowded moment rounds off rather than
/// clipping; quieter material passes unchanged.
fn soft_clip(value: f64) -> f64 {
    let magnitude = value.abs();
    if magnitude <= 0.5 {
        value
    } else {
        value.signum() * (0.5 + 0.5 * ((magnitude - 0.5) / 0.5).tanh())
    }
}

/// The stream's source: an optional bed and any keystrokes, as interleaved
/// stereo PCM16 at [`RATE`]. Deterministic for a seed.
pub struct Generator {
    gain: f64,
    random: Random,
    beds: Vec<BedState>,
    layers: Vec<LayerState>,
    samples: Arc<SampleBank>,
    voices: Vec<Voice>,
    keystrokes: Vec<Voice>,
    level: f64,
    target: f64,
    step: f64,
    countdown: usize,
}

impl Generator {
    /// A generator for a validated bed, or for keystrokes alone. The bed
    /// starts silent; ask for it with [`Generator::fade_to`].
    pub fn new(ambient: Option<&Ambient>, seed: u64) -> Result<Self, String> {
        Self::new_with_samples(ambient, Arc::default(), seed)
    }

    /// Like [`Self::new`], supplying pre-decoded bundle audio samples loaded
    /// off the audio render thread.
    pub fn new_with_samples(
        ambient: Option<&Ambient>,
        samples: Arc<SampleBank>,
        seed: u64,
    ) -> Result<Self, String> {
        if let Some(ambient) = ambient {
            ambient.validate()?;
        }
        let mut random = Random(seed);
        let beds = ambient
            .map(|a| {
                a.beds
                    .iter()
                    .map(|bed| BedState::new(*bed, &mut random))
                    .collect()
            })
            .unwrap_or_default();
        let layers = ambient
            .map(|a| {
                a.layers
                    .iter()
                    .map(|layer| LayerState {
                        wait: random.range([0.0, layer.interval_seconds[1]]),
                        next: 0,
                        episode: Episode::new(layer.presence, &mut random),
                        layer: layer.clone(),
                    })
                    .collect()
            })
            .unwrap_or_default();
        Ok(Self {
            gain: ambient.map_or(0.0, |a| a.gain),
            random,
            beds,
            layers,
            samples,
            voices: Vec::new(),
            keystrokes: Vec::new(),
            level: 0.0,
            target: 0.0,
            step: 0.0,
            countdown: 0,
        })
    }

    /// Replaces the pre-decoded bundle sample bank without disturbing an
    /// active bed or doing filesystem work.
    pub fn set_samples(&mut self, samples: Arc<SampleBank>) {
        self.samples = samples;
    }

    /// Moves the bed's level linearly to `level` (0–1) over `seconds`; zero
    /// seconds is at once. Keystrokes are unaffected.
    pub fn fade_to(&mut self, level: f64, seconds: f64) {
        self.target = level.clamp(0.0, 1.0);
        let frames = (seconds.max(0.0) * f64::from(RATE)).max(1.0);
        self.step = (self.target - self.level).abs() / frames;
        if seconds <= 0.0 {
            self.level = self.target;
            if self.target == 0.0 {
                self.voices.clear();
            }
        }
    }

    /// Silences everything at once: the bed, its scheduled sounds and any
    /// keystroke still sounding.
    pub fn silence(&mut self) {
        self.fade_to(0.0, 0.0);
        self.keystrokes.clear();
    }

    #[must_use]
    pub fn level(&self) -> f64 {
        self.level
    }

    #[must_use]
    pub fn idle(&self) -> bool {
        self.level == 0.0 && self.target == 0.0 && self.keystrokes.is_empty()
    }

    pub fn strike(&mut self, sound: &Sound, seed: u64) -> bool {
        if streamable(sound, true).is_err() {
            return false;
        }
        let Ok(Some(rendered)) =
            sound.render_with_samples(RenderOptions { seed, pan: 0.0 }, Some(&self.samples))
        else {
            return false;
        };
        if self.keystrokes.len() >= MAX_KEYSTROKES {
            self.keystrokes.remove(0);
        }
        self.keystrokes.push(Voice::new(rendered, 1.0, 0.0));
        true
    }

    fn fire(&mut self, index: usize, presence: f64) {
        let layer = &mut self.layers[index];
        let choice = match layer.layer.order {
            Order::Cycle => {
                let choice = layer.next;
                layer.next = (layer.next + 1) % layer.layer.sounds.len();
                choice
            }
            Order::Random => ((self.random.unit() * layer.layer.sounds.len() as f64) as usize)
                .min(layer.layer.sounds.len() - 1),
        };
        let gain = self.random.range(layer.layer.gain) * presence;
        let pan = layer
            .layer
            .pan
            .map_or(0.0, |range| self.random.range(range));
        let seed = self.random.0 ^ 0xA076_1D64_78BD_642F;
        self.random.unit();
        if self.voices.len() >= MAX_VOICES {
            return;
        }
        if let Ok(Some(rendered)) = layer.layer.sounds[choice]
            .render_with_samples(RenderOptions { seed, pan }, Some(&self.samples))
        {
            self.voices.push(Voice::new(rendered, gain, pan));
        }
    }

    fn control(&mut self) {
        let seconds = CONTROL_FRAMES as f64 / f64::from(RATE);
        for bed in &mut self.beds {
            bed.control(&mut self.random);
        }
        for index in 0..self.layers.len() {
            let layer = &mut self.layers[index];
            let presence = layer
                .episode
                .advance(layer.layer.presence, seconds, &mut self.random);
            layer.wait -= seconds;
            if layer.wait <= 0.0 {
                layer.wait = self.random.range(layer.layer.interval_seconds);
                if presence > 0.0 {
                    self.fire(index, presence);
                }
            }
        }
    }

    /// Fills interleaved stereo samples; an odd final sample is left silent.
    pub fn fill(&mut self, out: &mut [i16]) {
        for frame in out.chunks_mut(2) {
            let bed_running = self.level > 0.0 || self.target > 0.0;
            let mut mixed = [0.0; 2];
            if bed_running {
                if self.countdown == 0 {
                    self.control();
                    self.countdown = CONTROL_FRAMES;
                }
                self.countdown -= 1;
                for bed in &mut self.beds {
                    let [left, right] = bed.frame(&mut self.random);
                    mixed[0] += left;
                    mixed[1] += right;
                }
                self.voices.retain_mut(|voice| voice.add(&mut mixed));
                let scale = self.gain * self.level;
                mixed = [mixed[0] * scale, mixed[1] * scale];
                if self.level < self.target {
                    self.level = (self.level + self.step).min(self.target);
                } else if self.level > self.target {
                    self.level = (self.level - self.step).max(self.target);
                    if self.level == 0.0 {
                        self.voices.clear();
                    }
                }
            }
            self.keystrokes.retain_mut(|voice| voice.add(&mut mixed));
            for (sample, value) in frame.iter_mut().zip(mixed) {
                *sample = (soft_clip(value) * f64::from(i16::MAX)).round() as i16;
            }
            if frame.len() == 1 {
                frame[0] = 0;
            }
        }
    }
}
