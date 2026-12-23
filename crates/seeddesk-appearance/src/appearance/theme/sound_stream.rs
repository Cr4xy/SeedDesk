//! What a theme's continuous stream sounds like: which bed plays, how it
//! fades, and the keystrokes and world-module voices sounded over it. The
//! live desktop feeds it to the sound server; the footage recorder renders
//! the same stream into a file.

use super::{Ambient, Generator, SampleBank, Sound, SynthMixer, SynthVoice};
use std::sync::Arc;

/// The most event sounds heard at once; a further one is dropped rather than
/// played late. Theme instruments such as Soundboard overlap several plucked
/// notes during a fast strum, while this still bounds a wedged sound server.
pub const MAX_EVENT_SOUNDS_AT_ONCE: usize = 16;

const FADE_IN_SECONDS: f64 = 3.0;
const FADE_OUT_SECONDS: f64 = 1.5;

/// How loud the background bed should be, and whether it is cut off there
/// rather than faded.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct BedTarget {
    pub level: f64,
    pub immediate: bool,
}

pub struct ThemeStream {
    seed: u64,
    ambient: Option<Ambient>,
    samples: Arc<SampleBank>,
    generator: Generator,
    synth: SynthMixer,
    last_level: Option<f64>,
}

impl ThemeStream {
    /// A silent stream. Deterministic for a seed.
    #[must_use]
    pub fn new(seed: u64) -> Self {
        let samples = Arc::default();
        Self {
            seed,
            ambient: None,
            generator: without_a_bed(seed, Arc::clone(&samples)),
            synth: SynthMixer::new(seed ^ 0xD1B5_4A32_D192_ED03),
            samples,
            last_level: None,
        }
    }

    /// Updates the pre-decoded bundle audio sample bank for subsequent
    /// keystrokes and scheduled ambient layers without restarting the bed.
    pub fn set_samples(&mut self, samples: Arc<SampleBank>) {
        if !Arc::ptr_eq(&self.samples, &samples) {
            self.samples = Arc::clone(&samples);
            self.generator.set_samples(samples);
        }
    }

    /// Plays `ambient` towards `target`. Another bed than before replaces it
    /// at once; an invalid one leaves only keystrokes and says why, once.
    pub fn settle(&mut self, ambient: Option<&Ambient>, target: BedTarget) -> Result<(), String> {
        let samples = Arc::clone(&self.samples);
        self.settle_with_samples(ambient, samples, target)
    }

    /// Like [`Self::settle`], atomically updating the pre-decoded bundle
    /// sample bank prepared off the audio render thread.
    pub fn settle_with_samples(
        &mut self,
        ambient: Option<&Ambient>,
        samples: Arc<SampleBank>,
        target: BedTarget,
    ) -> Result<(), String> {
        let mut outcome = Ok(());
        let samples_changed = !Arc::ptr_eq(&self.samples, &samples);
        if samples_changed {
            self.samples = Arc::clone(&samples);
        }
        if self.ambient.as_ref() != ambient {
            self.seed = self.seed.wrapping_add(0x9E37_79B9_7F4A_7C15);
            self.generator = Generator::new_with_samples(ambient, Arc::clone(&samples), self.seed)
                .unwrap_or_else(|reason| {
                    outcome = Err(reason);
                    without_a_bed(self.seed, Arc::clone(&samples))
                });
            self.ambient = ambient.cloned();
            self.last_level = None;
        } else if samples_changed {
            self.generator.set_samples(samples);
        }
        if self.last_level != Some(target.level) || target.immediate && self.generator.level() > 0.0
        {
            let seconds = if target.immediate {
                0.0
            } else if target.level > self.generator.level() {
                FADE_IN_SECONDS
            } else {
                FADE_OUT_SECONDS
            };
            self.generator.fade_to(target.level, seconds);
            self.last_level = Some(target.level);
        }
        outcome
    }

    /// Sounds one keystroke; false when it makes no sound.
    pub fn strike(&mut self, sound: &Sound) -> bool {
        self.seed = self.seed.wrapping_add(1);
        self.generator.strike(sound, self.seed)
    }

    /// Sounds one world-module voice; false when it makes no sound.
    pub fn play_synth(&mut self, voice: SynthVoice) -> bool {
        self.synth.play(voice)
    }

    /// Silences every world-module voice at once, leaving the bed and
    /// keystrokes.
    pub fn clear_synth(&mut self) {
        self.synth.clear();
    }

    /// Silences everything at once; the bed fades in afresh when next settled.
    pub fn silence(&mut self) {
        self.generator.silence();
        self.synth.clear();
        self.last_level = None;
    }

    #[must_use]
    pub fn idle(&self) -> bool {
        self.generator.idle() && self.synth.idle()
    }

    /// World-module voices still sound, or what they left still fades.
    #[must_use]
    pub fn synth_sounding(&self) -> bool {
        !self.synth.idle()
    }

    /// Fills interleaved stereo samples at [`super::STREAM_RATE`].
    pub fn fill(&mut self, out: &mut [i16]) {
        self.generator.fill(out);
        self.synth.mix_into(out);
    }
}

fn without_a_bed(seed: u64, samples: Arc<SampleBank>) -> Generator {
    Generator::new_with_samples(None, samples, seed).expect("no bed is always valid")
}
