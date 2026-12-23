//! The voices a world module may ask for with `audio_play_synth`.
//!
//! A voice is a bounded description, never samples: whoever drains the
//! runner's audio commands synthesises it. Only `world_step` may ask, and it
//! runs once for all displays, so one event sounds once however many
//! displays draw it.
//!
//! The waveforms and bounds are the theme stream's own, so the voice the
//! runner emits is exactly the one the desktop's mixer sounds.

use seeddesk_appearance::appearance::theme::sounds::SynthVoice;
pub use seeddesk_appearance::appearance::theme::sounds::{
    SynthWaveform, SYNTH_DURATION_MS, SYNTH_FREQUENCY_HZ, SYNTH_GAIN,
};

/// The most voices one `world_step` may start.
pub const MAX_SYNTH_VOICES_PER_STEP: usize = 16;

/// The most voices that wait to be drained; more are refused, not dropped.
pub const MAX_QUEUED_AUDIO_COMMANDS: usize = 64;

/// One voice a `world_step` started, every number finite and in its range.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct EmittedSynthVoice {
    pub waveform: SynthWaveform,
    pub frequency_hz: f32,
    pub duration_ms: f32,
    pub gain: f32,
    /// At most the duration, like the decay.
    pub attack_ms: f32,
    pub decay_ms: f32,
    /// From dull (0) to bright (1).
    pub brightness: f32,
    /// From left (-1) to right (1).
    pub pan: f32,
    /// The time of the step that started it.
    pub time_ms: f64,
}

/// The numbers as `audio_play_synth` passes them.
#[derive(Clone, Copy, Debug)]
pub(crate) struct SynthRequest {
    pub(crate) waveform: i32,
    pub(crate) frequency_hz: f32,
    pub(crate) duration_ms: f32,
    pub(crate) gain: f32,
    pub(crate) attack_ms: f32,
    pub(crate) decay_ms: f32,
    pub(crate) brightness: f32,
    pub(crate) pan: f32,
}

impl SynthRequest {
    /// The voice asked for, each number clamped to its range; none for an
    /// unknown waveform or a number that is not finite.
    fn voice(&self, time_ms: f64) -> Option<EmittedSynthVoice> {
        let voice = SynthVoice {
            waveform: SynthWaveform::from_i32(self.waveform)?,
            frequency_hz: self.frequency_hz,
            duration_ms: self.duration_ms,
            gain: self.gain,
            attack_ms: self.attack_ms,
            decay_ms: self.decay_ms,
            brightness: self.brightness,
            pan: self.pan,
        }
        .bounded()?;
        Some(EmittedSynthVoice::new(voice, time_ms))
    }
}

impl EmittedSynthVoice {
    fn new(voice: SynthVoice, time_ms: f64) -> Self {
        Self {
            waveform: voice.waveform,
            frequency_hz: voice.frequency_hz,
            duration_ms: voice.duration_ms,
            gain: voice.gain,
            attack_ms: voice.attack_ms,
            decay_ms: voice.decay_ms,
            brightness: voice.brightness,
            pan: voice.pan,
            time_ms,
        }
    }
}

/// The voice to sound, without the step time that started it.
impl From<EmittedSynthVoice> for SynthVoice {
    fn from(voice: EmittedSynthVoice) -> Self {
        Self {
            waveform: voice.waveform,
            frequency_hz: voice.frequency_hz,
            duration_ms: voice.duration_ms,
            gain: voice.gain,
            attack_ms: voice.attack_ms,
            decay_ms: voice.decay_ms,
            brightness: voice.brightness,
            pan: voice.pan,
        }
    }
}

/// What `audio_play_synth` answers; part of the module interface.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(i32)]
pub enum SynthAnswer {
    Playing = 1,
    /// Sound is off for this theme; nothing is wrong with the request.
    Muted = 0,
    /// Called outside `world_step`.
    NotStepping = -1,
    /// An unknown waveform, or a number that is not finite.
    Invalid = -2,
    /// The step already started [`MAX_SYNTH_VOICES_PER_STEP`] voices.
    StepFull = -3,
    /// [`MAX_QUEUED_AUDIO_COMMANDS`] voices already wait to be drained.
    QueueFull = -4,
}

/// The voices of one step, and what it may still start.
#[derive(Debug, Default)]
pub(crate) struct StepVoices {
    enabled: bool,
    queue_room: usize,
    started: Vec<EmittedSynthVoice>,
}

impl StepVoices {
    /// A step that may play while `queue_room` voices still fit the queue,
    /// or with `None` one that may not play at all.
    pub(crate) fn new(queue_room: Option<usize>) -> Self {
        Self {
            enabled: queue_room.is_some(),
            queue_room: queue_room.unwrap_or(0),
            started: Vec::new(),
        }
    }

    pub(crate) fn play(&mut self, request: &SynthRequest, time_ms: f64) -> SynthAnswer {
        let Some(voice) = request.voice(time_ms) else {
            return SynthAnswer::Invalid;
        };
        if !self.enabled {
            return SynthAnswer::Muted;
        }
        if self.started.len() >= MAX_SYNTH_VOICES_PER_STEP {
            return SynthAnswer::StepFull;
        }
        if self.started.len() >= self.queue_room {
            return SynthAnswer::QueueFull;
        }
        self.started.push(voice);
        SynthAnswer::Playing
    }

    pub(crate) fn into_started(self) -> Vec<EmittedSynthVoice> {
        self.started
    }
}
