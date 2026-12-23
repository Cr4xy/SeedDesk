//! Synthesised sound, from `world_step` only.

use crate::ffi;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum SynthWaveform {
    Sine = 0,
    Triangle = 1,
    Saw = 2,
    /// A struck body: harmonics that ring and die away.
    DampedHarmonic = 3,
    FilteredNoiseBurst = 4,
}

impl SynthWaveform {
    #[must_use]
    pub const fn from_i32(raw: i32) -> Option<Self> {
        Some(match raw {
            0 => Self::Sine,
            1 => Self::Triangle,
            2 => Self::Saw,
            3 => Self::DampedHarmonic,
            4 => Self::FilteredNoiseBurst,
            _ => return None,
        })
    }
}

/// One voice. The host clamps every number into its range
/// ([`SYNTH_FREQUENCY_HZ`](crate::SYNTH_FREQUENCY_HZ),
/// [`SYNTH_DURATION_MS`](crate::SYNTH_DURATION_MS),
/// [`SYNTH_GAIN`](crate::SYNTH_GAIN)).
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct SynthVoice {
    pub waveform: SynthWaveform,
    pub frequency_hz: f32,
    pub duration_ms: f32,
    pub gain: f32,
    /// The fade in, at most the duration, like the decay.
    pub attack_ms: f32,
    /// The fade out at the voice's end.
    pub decay_ms: f32,
    /// From dull (0) to bright (1).
    pub brightness: f32,
    /// From left (-1) to right (1).
    pub pan: f32,
}

/// What became of a voice.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum SynthAnswer {
    Playing = 1,
    /// Sound is off for this theme; nothing is wrong with the voice.
    Muted = 0,
    /// Called outside `world_step`.
    NotStepping = -1,
    /// A number that is not finite, or a waveform the host does not know.
    Invalid = -2,
    /// The step already started
    /// [`MAX_SYNTH_VOICES_PER_STEP`](crate::MAX_SYNTH_VOICES_PER_STEP) voices.
    StepFull = -3,
    /// Too many voices already wait to be played.
    QueueFull = -4,
}

impl SynthAnswer {
    /// The answer `code` stands for; a code newer than this SDK is a refusal.
    #[must_use]
    pub const fn from_code(code: i32) -> Self {
        match code {
            0 => Self::Muted,
            -1 => Self::NotStepping,
            -3 => Self::StepFull,
            -4 => Self::QueueFull,
            code if code > 0 => Self::Playing,
            _ => Self::Invalid,
        }
    }
}

/// Plays `voice` once, however many displays show the theme.
pub fn play_synth(voice: &SynthVoice) -> SynthAnswer {
    // SAFETY: takes no pointer.
    SynthAnswer::from_code(unsafe {
        ffi::audio_play_synth(
            voice.waveform as i32,
            voice.frequency_hz,
            voice.duration_ms,
            voice.gain,
            voice.attack_ms,
            voice.decay_ms,
            voice.brightness,
            voice.pan,
        )
    })
}
