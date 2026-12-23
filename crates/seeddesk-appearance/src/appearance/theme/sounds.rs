//! Short, bounded event sounds. Rendering is arithmetic and needs no device.

use serde::{Deserialize, Serialize};

#[path = "sound_synthesis.rs"]
mod synthesis;
pub use synthesis::{
    Crackle, Filter, FilterKind, Modulation, RenderOptions, Synthesis, Variation, Vibrato, Voice,
};

#[path = "sound_ambient.rs"]
mod ambient;
pub use ambient::{
    Ambient, Bed, BedCrackle, Drift, Generator, Keystroke, Layer, Order, Presence, Typing,
    MAX_AMBIENT_GAIN, RATE as STREAM_RATE,
};

#[path = "sound_synth_voices.rs"]
mod synth_voices;
pub use synth_voices::{
    render_synth_voice, SynthMixer, SynthVoice, SynthWaveform, MAX_SYNTH_VOICES_AT_ONCE,
    SYNTH_DURATION_MS, SYNTH_FREQUENCY_HZ, SYNTH_GAIN,
};

#[path = "sound_stream.rs"]
mod stream;
pub use super::sound_wav::{
    theme_sample_fingerprint, DecodedAudio, SampleBank, ThemeBundleAudio, ThemeSampleFingerprint,
};
pub use stream::{BedTarget, ThemeStream, MAX_EVENT_SOUNDS_AT_ONCE};

pub const MAX_MILLISECONDS: u32 = 3_000;
pub const MAX_GAIN: f64 = 0.5;
pub const MAX_NOTES: usize = 16;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Event {
    Notification,
    Warning,
    Unlock,
    Logout,
    DeviceConnected,
    DeviceRemoved,
    Screenshot,
    VolumeStep,
    Resumed,
    Paused,
    Countdown,
    WindowOpen,
    /// A window the person closed through SeedDesk: its close button, Alt+F4
    /// or a menu's Close.
    WindowClose,
    WindowMaximise,
    WindowRestore,
    WindowMinimise,
    WindowUnminimise,
}

impl Event {
    pub const ALL: [Self; 17] = [
        Self::Notification,
        Self::Warning,
        Self::Unlock,
        Self::Logout,
        Self::DeviceConnected,
        Self::DeviceRemoved,
        Self::Screenshot,
        Self::VolumeStep,
        Self::Resumed,
        Self::Paused,
        Self::Countdown,
        Self::WindowOpen,
        Self::WindowClose,
        Self::WindowMaximise,
        Self::WindowRestore,
        Self::WindowMinimise,
        Self::WindowUnminimise,
    ];

    pub const fn name(self) -> &'static str {
        match self {
            Self::Notification => "notification",
            Self::Warning => "warning",
            Self::Unlock => "unlock",
            Self::Logout => "logout",
            Self::DeviceConnected => "device_connected",
            Self::DeviceRemoved => "device_removed",
            Self::Screenshot => "screenshot",
            Self::VolumeStep => "volume_step",
            Self::Resumed => "resumed",
            Self::Paused => "paused",
            Self::Countdown => "countdown",
            Self::WindowOpen => "window_open",
            Self::WindowClose => "window_close",
            Self::WindowMaximise => "window_maximise",
            Self::WindowRestore => "window_restore",
            Self::WindowMinimise => "window_minimise",
            Self::WindowUnminimise => "window_unminimise",
        }
    }
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Sounds {
    pub notification: Sound,
    pub warning: Sound,
    pub unlock: Sound,
    pub logout: Sound,
    pub device_connected: Sound,
    pub device_removed: Sound,
    pub screenshot: Sound,
    pub volume_step: Sound,
    pub resumed: Sound,
    pub paused: Sound,
    pub countdown: Sound,
    /// Written only by a theme that sounds it, so a theme file from before
    /// windows had sounds reads as it always did.
    #[serde(default, skip_serializing_if = "Sound::is_silent")]
    pub window_open: Sound,
    #[serde(default, skip_serializing_if = "Sound::is_silent")]
    pub window_close: Sound,
    #[serde(default, skip_serializing_if = "Sound::is_silent")]
    pub window_maximise: Sound,
    #[serde(default, skip_serializing_if = "Sound::is_silent")]
    pub window_restore: Sound,
    #[serde(default, skip_serializing_if = "Sound::is_silent")]
    pub window_minimise: Sound,
    #[serde(default, skip_serializing_if = "Sound::is_silent")]
    pub window_unminimise: Sound,
    /// An endless quiet background bed, played only while the person turns
    /// Background sounds on. Absent in themes that have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub ambient: Option<Box<Ambient>>,
    /// Per-keystroke sounds, played only while the person turns Typing
    /// sounds on. Absent in themes that have none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub typing: Option<Box<Typing>>,
}

impl Sounds {
    pub fn get(&self, event: Event) -> &Sound {
        match event {
            Event::Notification => &self.notification,
            Event::Warning => &self.warning,
            Event::Unlock => &self.unlock,
            Event::Logout => &self.logout,
            Event::DeviceConnected => &self.device_connected,
            Event::DeviceRemoved => &self.device_removed,
            Event::Screenshot => &self.screenshot,
            Event::VolumeStep => &self.volume_step,
            Event::Resumed => &self.resumed,
            Event::Paused => &self.paused,
            Event::Countdown => &self.countdown,
            Event::WindowOpen => &self.window_open,
            Event::WindowClose => &self.window_close,
            Event::WindowMaximise => &self.window_maximise,
            Event::WindowRestore => &self.window_restore,
            Event::WindowMinimise => &self.window_minimise,
            Event::WindowUnminimise => &self.window_unminimise,
        }
    }

    pub fn validate(&self) -> Result<(), String> {
        for event in Event::ALL {
            self.get(event)
                .validate()
                .map_err(|reason| format!("The {} sound is invalid: {reason}", event.name()))?;
        }
        if let Some(ambient) = &self.ambient {
            ambient
                .validate()
                .map_err(|reason| format!("The ambient bed is invalid: {reason}"))?;
        }
        if let Some(typing) = &self.typing {
            typing.validate()?;
        }
        Ok(())
    }

    /// Returns `(slot_name, asset_id)` for every [`Sound::Sample`] declared
    /// across event slots, typing sounds, and ambient scheduled layers.
    #[must_use]
    pub fn referenced_sample_assets(&self) -> Vec<(&'static str, &str)> {
        let mut refs = Vec::new();
        for event in Event::ALL {
            if let Sound::Sample { asset, .. } = self.get(event) {
                refs.push((event.name(), asset.as_str()));
            }
        }
        if let Some(typing) = &self.typing {
            if let Sound::Sample { asset, .. } = &typing.ordinary {
                refs.push((Keystroke::Ordinary.name(), asset.as_str()));
            }
            for (key, sound) in [
                (Keystroke::Enter, &typing.enter),
                (Keystroke::Backspace, &typing.backspace),
                (Keystroke::Space, &typing.space),
            ] {
                if let Some(Sound::Sample { asset, .. }) = sound {
                    refs.push((key.name(), asset.as_str()));
                }
            }
        }
        if let Some(ambient) = &self.ambient {
            for layer in &ambient.layers {
                for sound in &layer.sounds {
                    if let Sound::Sample { asset, .. } = sound {
                        refs.push(("ambient", asset.as_str()));
                    }
                }
            }
        }
        refs
    }

    #[must_use]
    pub fn references_sample_asset(&self, asset_id: &str) -> bool {
        self.referenced_sample_assets()
            .iter()
            .any(|(_, id)| *id == asset_id)
    }

    #[must_use]
    pub fn has_sample_assets(&self) -> bool {
        !self.referenced_sample_assets().is_empty()
    }

    /// The media-key waveform and Stopwatch chime that preceded themes.
    pub fn original() -> Self {
        let resumed = Sound::Synthesized(Synth {
            synthesis: None,
            rate: 48_000,
            milliseconds: 320,
            waveform: Waveform::Sine,
            envelope: Envelope::RaisedCosine,
            gain: 0.16,
            reverse: false,
            notes: vec![
                Note {
                    voice: None,
                    hertz: 440.0,
                    start_ms: 0.0,
                    duration_ms: 179.2,
                    gain: 0.8,
                },
                Note {
                    voice: None,
                    hertz: 660.0,
                    start_ms: 140.8,
                    duration_ms: 179.2,
                    gain: 1.0,
                },
            ],
        });
        let mut paused = resumed.clone();
        if let Sound::Synthesized(synth) = &mut paused {
            synth.reverse = true;
        }
        Self {
            notification: Sound::Silent,
            warning: Sound::Silent,
            unlock: Sound::Silent,
            logout: Sound::Silent,
            device_connected: Sound::Silent,
            device_removed: Sound::Silent,
            screenshot: Sound::Silent,
            volume_step: Sound::Silent,
            resumed,
            paused,
            countdown: Sound::Synthesized(Synth {
                synthesis: None,
                rate: 44_100,
                milliseconds: 2_800,
                waveform: Waveform::Sine,
                envelope: Envelope::Bell {
                    attack_ms: 45.0,
                    decay_ms: 360.0,
                    release_ms: 300.0,
                    overtone: 0.12,
                    overtone_decay_ms: 140.0,
                },
                gain: 0.32,
                reverse: false,
                notes: [440.0, 554.37, 659.25]
                    .into_iter()
                    .enumerate()
                    .map(|(voice, hertz)| Note {
                        voice: None,
                        hertz,
                        start_ms: 280.0 * voice as f64,
                        duration_ms: 1_300.0,
                        gain: 1.0,
                    })
                    .collect(),
            }),
            window_open: Sound::Silent,
            window_close: Sound::Silent,
            window_maximise: Sound::Silent,
            window_restore: Sound::Silent,
            window_minimise: Sound::Silent,
            window_unminimise: Sound::Silent,
            ambient: None,
            typing: None,
        }
    }
}

#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Sound {
    #[default]
    Silent,
    Synthesized(Synth),
    /// A compile-time registry name, never an arbitrary filesystem path.
    Bundled {
        file: String,
        gain: f64,
        /// How far one playing may differ from the next; absent plays the file as recorded.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        variation: Option<Retake>,
        /// Whether it sounds from where its event happened on the screen.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        stereo: bool,
    },
    /// A verified `BundleAssetKind::Audio` WAV sample declared in `theme.bundle.assets`.
    Sample {
        asset: String,
        gain: f64,
        /// How far one playing may differ from the next; absent plays the file as recorded.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        variation: Option<Retake>,
        /// Whether it sounds from where its event happened on the screen.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        stereo: bool,
    },
}

/// What a recording heard many times a day changes from one playing to the next.
#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Retake {
    /// The farthest its pitch, and its pace with it, moves up or down.
    pub pitch_cents: f64,
    /// The most of its gain it may lose.
    pub gain: f64,
}

/// The farthest a recording's pitch may move: past a semitone it stops being the same thing.
const MAX_RETAKE_CENTS: f64 = 100.0;

fn pace(cents: f64) -> f64 {
    (cents / 1_200.0).exp2()
}

#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Synth {
    pub rate: u32,
    pub milliseconds: u32,
    pub waveform: Waveform,
    pub notes: Vec<Note>,
    pub envelope: Envelope,
    /// Peak amplitude after mixing, as a fraction of full scale.
    pub gain: f64,
    pub reverse: bool,
    /// Optional enhanced engine. Absent legacy definitions retain their exact PCM.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub synthesis: Option<Box<Synthesis>>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Note {
    pub hertz: f64,
    pub start_ms: f64,
    pub duration_ms: f64,
    pub gain: f64,
    /// Independent timbre/envelope/pan for an overlapping voice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub voice: Option<Voice>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Waveform {
    Sine,
    Triangle,
    Square,
    /// Noise taking a new value `hertz` times a second: a hiss or a rustle
    /// high up, a crackle low down. The values are whole-number arithmetic
    /// of the note and the step, so every rendering is the same.
    Noise,
    WhiteNoise,
    PinkNoise,
    BrownNoise,
}

/// The noise waveform's value for `note` at its `step`th value, from -1 to 1.
fn noise(note: usize, step: u64) -> f64 {
    let mut x = (note as u64)
        .wrapping_mul(0x9E37_79B9_7F4A_7C15)
        .wrapping_add(step.wrapping_mul(0xBF58_476D_1CE4_E5B9))
        .wrapping_add(0x94D0_49BB_1331_11EB);
    x ^= x >> 30;
    x = x.wrapping_mul(0xBF58_476D_1CE4_E5B9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94D0_49BB_1331_11EB);
    x ^= x >> 31;
    // The top 24 bits, which a f64 holds exactly.
    #[allow(clippy::cast_precision_loss)]
    let unit = (x >> 40) as f64 / f64::from(1_u32 << 24);
    unit * 2.0 - 1.0
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "kind", rename_all = "snake_case", deny_unknown_fields)]
pub enum Envelope {
    RaisedCosine,
    Adsr {
        attack_ms: f64,
        decay_ms: f64,
        sustain: f64,
        release_ms: f64,
    },
    Bell {
        attack_ms: f64,
        decay_ms: f64,
        release_ms: f64,
        overtone: f64,
        overtone_decay_ms: f64,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Rendered {
    pub rate: u32,
    /// One channel for legacy sounds; enhanced stereo is interleaved L, R.
    pub channels: u8,
    pub samples: Vec<i16>,
}

fn between(value: f64, low: f64, high: f64) -> bool {
    value.is_finite() && (low..=high).contains(&value)
}

impl Sound {
    #[must_use]
    pub fn is_silent(&self) -> bool {
        *self == Self::Silent
    }

    pub fn validate(&self) -> Result<(), String> {
        match self {
            Self::Silent => Ok(()),
            Self::Bundled {
                file,
                gain,
                variation,
                stereo,
            } => {
                // A side panned to alone carries both sides' power.
                let most = if *stereo {
                    MAX_GAIN * std::f64::consts::FRAC_1_SQRT_2
                } else {
                    MAX_GAIN
                };
                if !between(*gain, 0.0, most) {
                    return Err("gain must be between 0 and 0.5, or 0.35 in stereo".into());
                }
                let recorded = bundled(file)?;
                let Some(retake) = variation else {
                    return Ok(());
                };
                if !between(retake.pitch_cents, 0.0, MAX_RETAKE_CENTS)
                    || !between(retake.gain, 0.0, 0.25)
                {
                    return Err(
                        "a recording may vary by 0–100 cents and lose 0–0.25 of its gain".into(),
                    );
                }
                let longest = recorded.samples.len() as f64 / pace(-retake.pitch_cents);
                if longest > f64::from(recorded.rate * MAX_MILLISECONDS / 1_000) {
                    return Err("the bundled sound varied exceeds the event-sound bounds".into());
                }
                Ok(())
            }
            Self::Sample {
                asset,
                gain,
                variation,
                stereo,
            } => {
                super::bundle::validate_id(asset, "audio asset")?;
                let most = if *stereo {
                    MAX_GAIN * std::f64::consts::FRAC_1_SQRT_2
                } else {
                    MAX_GAIN
                };
                if !between(*gain, 0.0, most) {
                    return Err("gain must be between 0 and 0.5, or 0.35 in stereo".into());
                }
                if let Some(retake) = variation {
                    if !between(retake.pitch_cents, 0.0, MAX_RETAKE_CENTS)
                        || !between(retake.gain, 0.0, 0.25)
                    {
                        return Err(
                            "a recording may vary by 0–100 cents and lose 0–0.25 of its gain"
                                .into(),
                        );
                    }
                }
                Ok(())
            }
            Self::Synthesized(synth) => {
                if ![44_100, 48_000].contains(&synth.rate)
                    || !(1..=MAX_MILLISECONDS).contains(&synth.milliseconds)
                    || !between(synth.gain, 0.0, MAX_GAIN)
                    || synth.notes.is_empty()
                    || synth.notes.len() > MAX_NOTES
                {
                    return Err("use 44,100 or 48,000 samples per second, up to 3 seconds, 1–16 notes and gain 0–0.5".into());
                }
                for note in &synth.notes {
                    if !between(note.hertz, 20.0, 8_000.0)
                        || !between(note.start_ms, 0.0, f64::from(synth.milliseconds))
                        || !between(note.duration_ms, 1.0, f64::from(synth.milliseconds))
                        || note.start_ms + note.duration_ms
                            > f64::from(synth.milliseconds) + 0.000_001
                        || !between(note.gain, 0.0, 1.0)
                    {
                        return Err(
                            "notes need bounded frequency, duration and gain within the sound"
                                .into(),
                        );
                    }
                    if let Envelope::Bell {
                        attack_ms,
                        decay_ms,
                        release_ms,
                        overtone,
                        overtone_decay_ms,
                    } = synth.envelope
                    {
                        if ![attack_ms, decay_ms, release_ms, overtone_decay_ms]
                            .into_iter()
                            .all(|value| between(value, 1.0, f64::from(MAX_MILLISECONDS)))
                            || attack_ms > note.duration_ms
                            || release_ms > note.duration_ms
                            || !between(overtone, 0.0, 0.5)
                        {
                            return Err(
                                "the bell envelope needs positive bounded fades and overtone 0–0.5"
                                    .into(),
                            );
                        }
                    }
                }
                synthesis::validate(synth)
            }
        }
    }

    pub fn render(&self) -> Result<Option<Rendered>, String> {
        self.render_with(RenderOptions::default())
    }

    /// A supplied seed makes variation repeatable. Mono legacy sounds ignore pan.
    pub fn render_with(&self, options: RenderOptions) -> Result<Option<Rendered>, String> {
        self.render_with_samples(options, None)
    }

    /// Renders this sound, resolving [`Sound::Sample`] clips from `samples`
    /// (falling back cleanly to silence when absent at runtime).
    pub fn render_with_samples(
        &self,
        options: RenderOptions,
        samples: Option<&SampleBank>,
    ) -> Result<Option<Rendered>, String> {
        self.validate()?;
        if !between(options.pan, -1.0, 1.0) {
            return Err("event pan must be finite and between -1 and 1".into());
        }
        match self {
            Self::Silent => Ok(None),
            Self::Synthesized(synth) => Ok(Some(if synthesis::enhanced(synth) {
                synthesis::render(synth, options)
            } else {
                synth.render()
            })),
            Self::Bundled {
                file,
                gain,
                variation,
                stereo,
            } => {
                let recorded = bundled(file)?;
                let mut random = synthesis::Random(options.seed);
                let (step, gain) = variation.map_or((1.0, *gain), |retake| {
                    (
                        pace(retake.pitch_cents * random.signed()),
                        gain * (1.0 - retake.gain * random.unit()),
                    )
                });
                let sides = if *stereo {
                    synthesis::pan_gains(options.pan)
                        .map(|side| side * std::f64::consts::SQRT_2 * gain)
                        .to_vec()
                } else {
                    vec![gain]
                };
                let frames = (recorded.samples.len() as f64 / step) as usize;
                let samples = (0..frames)
                    .flat_map(|frame| {
                        let value = heard_at(&recorded.samples, frame as f64 * step);
                        sides.iter().map(move |side| (value * side).round() as i16)
                    })
                    .collect();
                Ok(Some(Rendered {
                    rate: recorded.rate,
                    channels: if *stereo { 2 } else { 1 },
                    samples,
                }))
            }
            Self::Sample {
                asset,
                gain,
                variation,
                stereo,
            } => {
                let Some(decoded) = samples.and_then(|bank| bank.get(asset)) else {
                    return Ok(None);
                };
                Ok(render_decoded_sample(
                    decoded, *gain, *variation, *stereo, options,
                ))
            }
        }
    }

    /// Renders this sound in the context of `theme`, verifying and decoding a
    /// [`Sound::Sample`] asset under `home` (falling back to silence if the
    /// sample cannot be verified or decoded at runtime).
    pub fn render_for_theme(
        &self,
        theme: &super::Theme,
        options: RenderOptions,
        home: Option<&std::path::Path>,
    ) -> Result<Option<Rendered>, String> {
        self.validate()?;
        if !between(options.pan, -1.0, 1.0) {
            return Err("event pan must be finite and between -1 and 1".into());
        }
        match self {
            Self::Sample { asset, .. } => {
                let Some(audio) = ThemeBundleAudio::for_theme_with_home(theme, asset, home) else {
                    return Ok(None);
                };
                let Ok(decoded) = audio.load_decoded(home) else {
                    return Ok(None);
                };
                let bank = SampleBank::from_entries([(asset.clone(), decoded)]);
                self.render_with_samples(options, Some(&bank))
            }
            _ => self.render_with_samples(options, None),
        }
    }
}

impl Synth {
    fn render(&self) -> Rendered {
        let length = (self.rate * self.milliseconds / 1_000) as usize;
        // Preserve the exact f32 arithmetic of the original media-key cues.
        let mut samples = if matches!(self.envelope, Envelope::RaisedCosine) {
            let mut mixed = vec![0.0_f32; length];
            for (index, note) in self.notes.iter().enumerate() {
                let scaled = |ms: f64| {
                    (ms as f32 / self.milliseconds as f32 * length as f32).round() as usize
                };
                let start = scaled(note.start_ms).min(length);
                let end = scaled(note.start_ms + note.duration_ms).min(length);
                let span_length = (end - start) as f32;
                for (offset, value) in mixed[start..end].iter_mut().enumerate() {
                    let position = offset as f32 / span_length;
                    let envelope = 0.5 - 0.5 * (std::f32::consts::TAU * position).cos();
                    let phase = std::f32::consts::TAU * note.hertz as f32 * offset as f32
                        / self.rate as f32;
                    let wave = match self.waveform {
                        Waveform::Sine => phase.sin(),
                        Waveform::Triangle => phase.sin().asin() * 2.0 / std::f32::consts::PI,
                        Waveform::Square => {
                            if phase.sin() >= 0.0 {
                                1.0
                            } else {
                                -1.0
                            }
                        }
                        Waveform::Noise => {
                            let step = (note.hertz * offset as f64 / f64::from(self.rate)) as u64;
                            noise(index, step) as f32
                        }
                        _ => unreachable!("enhanced waveforms use the enhanced engine"),
                    };
                    *value += note.gain as f32 * envelope * wave;
                }
            }
            let peak = mixed
                .iter()
                .fold(0.0_f32, |peak, value| peak.max(value.abs()));
            let scale = if peak > 0.0 {
                self.gain as f32 / peak * f32::from(i16::MAX)
            } else {
                0.0
            };
            mixed
                .into_iter()
                .map(|value| (value * scale).round() as i16)
                .collect::<Vec<_>>()
        } else {
            let Envelope::Bell {
                attack_ms,
                decay_ms,
                release_ms,
                overtone,
                overtone_decay_ms,
            } = self.envelope
            else {
                unreachable!()
            };
            let mut mixed = vec![0.0_f64; length];
            let rate = f64::from(self.rate);
            let rise =
                |fraction: f64| 0.5 - 0.5 * (std::f64::consts::PI * fraction.clamp(0.0, 1.0)).cos();
            for (index, note) in self.notes.iter().enumerate() {
                let first = (note.start_ms / 1_000.0 * rate).round() as usize;
                let step = std::f64::consts::TAU / rate;
                for (offset, value) in mixed.iter_mut().skip(first).enumerate() {
                    let seconds = offset as f64 / rate;
                    if seconds >= note.duration_ms / 1_000.0 {
                        break;
                    }
                    let phase = step * note.hertz * offset as f64;
                    let wave = match self.waveform {
                        Waveform::Sine => phase.sin(),
                        Waveform::Triangle => phase.sin().asin() * 2.0 / std::f64::consts::PI,
                        Waveform::Square => {
                            if phase.sin() >= 0.0 {
                                1.0
                            } else {
                                -1.0
                            }
                        }
                        Waveform::Noise => noise(index, (note.hertz * seconds) as u64),
                        _ => unreachable!("enhanced waveforms use the enhanced engine"),
                    };
                    *value += note.gain
                        * rise(seconds / (attack_ms / 1_000.0))
                        * (-seconds / (decay_ms / 1_000.0)).exp()
                        * rise((note.duration_ms / 1_000.0 - seconds) / (release_ms / 1_000.0))
                        * (wave
                            + overtone
                                * (-seconds / (overtone_decay_ms / 1_000.0)).exp()
                                * (phase * 2.0).sin());
                }
            }
            let peak = mixed
                .iter()
                .fold(0.0_f64, |peak, value| peak.max(value.abs()));
            let scale = if peak > f64::EPSILON {
                self.gain / peak
            } else {
                0.0
            };
            mixed
                .into_iter()
                .map(|value| {
                    ((value * scale).clamp(-1.0, 1.0) * f64::from(i16::MAX)).round() as i16
                })
                .collect()
        };
        if self.reverse {
            samples.reverse();
        }
        Rendered {
            rate: self.rate,
            channels: 1,
            samples,
        }
    }
}

/// Renders a verified 48 kHz [`DecodedAudio`] clip with gain, optional seeded
/// retake pitch/gain variation, and optional stereo panning, capping duration
/// strictly at [`MAX_MILLISECONDS`].
fn render_decoded_sample(
    decoded: &DecodedAudio,
    gain: f64,
    variation: Option<Retake>,
    stereo: bool,
    options: RenderOptions,
) -> Option<Rendered> {
    let src_channels = usize::from(decoded.channels);
    let src_frames = decoded.frame_count();
    if src_frames == 0 || (src_channels != 1 && src_channels != 2) {
        return None;
    }
    let mut random = synthesis::Random(options.seed);
    let (step, gain) = variation.map_or((1.0, gain), |retake| {
        (
            pace(retake.pitch_cents * random.signed()),
            gain * (1.0 - retake.gain * random.unit()),
        )
    });
    let max_frames = (STREAM_RATE * MAX_MILLISECONDS / 1_000) as usize;
    let out_frames = ((src_frames as f64 / step).floor() as usize).min(max_frames);
    if out_frames == 0 {
        return None;
    }

    let sample_at = |frame: usize, ch: usize| -> f64 {
        let pos = frame as f64 * step;
        if (step - 1.0).abs() <= f64::EPSILON {
            return f64::from(decoded.samples[frame * src_channels + ch]);
        }
        let idx = (pos.floor() as usize).min(src_frames - 1);
        let next = (idx + 1).min(src_frames - 1);
        let frac = pos - idx as f64;
        let s0 = f64::from(decoded.samples[idx * src_channels + ch]);
        let s1 = f64::from(decoded.samples[next * src_channels + ch]);
        s0 + (s1 - s0) * frac
    };
    let to_i16 = |value: f64| -> i16 {
        (value.clamp(-1.0, 1.0) * f64::from(i16::MAX))
            .round()
            .clamp(f64::from(i16::MIN), f64::from(i16::MAX)) as i16
    };

    if src_channels == 2 {
        let (left_scale, right_scale) = if stereo {
            (
                gain * (1.0 - options.pan.max(0.0)),
                gain * (1.0 + options.pan.min(0.0)),
            )
        } else {
            (gain, gain)
        };
        let mut samples = Vec::with_capacity(out_frames * 2);
        for frame in 0..out_frames {
            samples.push(to_i16(sample_at(frame, 0) * left_scale));
            samples.push(to_i16(sample_at(frame, 1) * right_scale));
        }
        Some(Rendered {
            rate: STREAM_RATE,
            channels: 2,
            samples,
        })
    } else if stereo {
        let [left_pan, right_pan] = synthesis::pan_gains(options.pan);
        let (left_scale, right_scale) = (left_pan * gain, right_pan * gain);
        let mut samples = Vec::with_capacity(out_frames * 2);
        for frame in 0..out_frames {
            let value = sample_at(frame, 0);
            samples.push(to_i16(value * left_scale));
            samples.push(to_i16(value * right_scale));
        }
        Some(Rendered {
            rate: STREAM_RATE,
            channels: 2,
            samples,
        })
    } else {
        let mut samples = Vec::with_capacity(out_frames);
        for frame in 0..out_frames {
            samples.push(to_i16(sample_at(frame, 0) * gain));
        }
        Some(Rendered {
            rate: STREAM_RATE,
            channels: 1,
            samples,
        })
    }
}

/// A recording between two of its samples, on the curve through the four around.
fn heard_at(samples: &[i16], at: f64) -> f64 {
    let first = at.floor();
    let t = at - first;
    let sample = |offset: isize| {
        (first as isize + offset)
            .try_into()
            .ok()
            .and_then(|index: usize| samples.get(index))
            .map_or(0.0, |value| f64::from(*value))
    };
    let (before, from, to, after) = (sample(-1), sample(0), sample(1), sample(2));
    if t == 0.0 {
        return from;
    }
    let bend = 2.0 * before - 5.0 * from + 4.0 * to - after;
    let turn = 3.0 * (from - to) + after - before;
    (from + 0.5 * t * (to - before + t * (bend + t * turn)))
        .clamp(f64::from(i16::MIN), f64::from(i16::MAX))
}

/// A deliberately small registry: registering a file embeds it in standalone
/// apps too. Its licence is declared through the ordinary material policy.
fn bundled(name: &str) -> Result<Rendered, String> {
    let bytes: &[u8] = match name {
        "soft-click" => include_bytes!("../../../data/soft-click.wav"),
        "paper-fire" => include_bytes!("../../../data/paper-fire.wav"),
        _ => return Err("choose a sound file bundled with this build".into()),
    };
    // Registered files are canonical mono PCM16 WAVs; arbitrary codecs and
    // filesystem paths never enter the event playback path.
    if bytes.len() < 44
        || &bytes[..4] != b"RIFF"
        || &bytes[8..16] != b"WAVEfmt "
        || bytes[16..20] != 16_u32.to_le_bytes()
        || bytes[20..24] != [1, 0, 1, 0]
        || bytes[32..36] != [2, 0, 16, 0]
        || &bytes[36..40] != b"data"
    {
        return Err("the bundled sound must be mono sixteen-bit PCM WAV".into());
    }
    let rate = u32::from_le_bytes(bytes[24..28].try_into().unwrap());
    let length = u32::from_le_bytes(bytes[40..44].try_into().unwrap()) as usize;
    if ![44_100, 48_000].contains(&rate)
        || length == 0
        || length & 1 != 0
        || length != bytes.len() - 44
        || length / 2 > (rate * MAX_MILLISECONDS / 1_000) as usize
    {
        return Err("the bundled sound exceeds the event-sound bounds".into());
    }
    Ok(Rendered {
        rate,
        channels: 1,
        samples: bytes[44..]
            .as_chunks::<2>()
            .0
            .iter()
            .map(|pair| i16::from_le_bytes([pair[0], pair[1]]))
            .collect(),
    })
}
