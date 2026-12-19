//! Plays the theme's named event sounds through the desktop's session client.
//! Original keeps the media keys' gentle two-note rise and its reverse;
//! every other desktop event is silent until a theme supplies it.

#[cfg(test)]
use std::f32::consts::TAU;
#[cfg(any(test, feature = "test-support"))]
use std::sync::OnceLock;

pub use seeddesk_ui::appearance::theme::sounds::Event;

use crate::sound;
#[cfg(any(test, feature = "test-support"))]
use crate::sound::Sound;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Cue {
    Resumed,
    Paused,
}

impl Cue {
    /// This cue as the journal names it.
    pub const fn name(self) -> &'static str {
        match self {
            Cue::Resumed => "resumed",
            Cue::Paused => "paused",
        }
    }
}

/// How many samples of a cue belong to one second. Every sound server takes
/// this rate, and a cue built at it needs no resampling to reach one.
#[cfg(test)]
const RATE: u32 = 48_000;

/// How long a cue lasts. Long enough for two notes to be heard as two, and
/// short enough to be over before a thumb has left the button.
#[cfg(test)]
const MILLISECONDS: u32 = 320;

#[cfg(test)]
const LENGTH: usize = (RATE * MILLISECONDS / 1000) as usize;

/// The two notes, a perfect fifth apart: the most consonant pair after the
/// octave, and the reason two tones sounding together here are gentle rather
/// than an alarm.
#[cfg(test)]
const LOW_HERTZ: f32 = 440.0;
#[cfg(test)]
const HIGH_HERTZ: f32 = 660.0;

/// Where each note begins and ends within the cue, as a fraction of it. They
/// overlap a little, so the second note has begun before the first has quite
/// gone: two notes joined rather than two notes butted together.
#[cfg(test)]
const LOW_SPAN: (f32, f32) = (0.0, 0.56);
#[cfg(test)]
const HIGH_SPAN: (f32, f32) = (0.44, 1.0);

/// The lower note is the quieter of the two, which is what makes the rise a
/// swell as well as a climb — and, played backwards, makes the fall fade.
#[cfg(test)]
const LOW_GAIN: f32 = 0.8;
#[cfg(test)]
const HIGH_GAIN: f32 = 1.0;

/// The loudest sample either cue holds, as a fraction of what the format can
/// state. A cue is an answer, not an announcement: it plays under whatever is
/// already playing rather than over it.
#[cfg(test)]
const PEAK: f32 = 0.16;

/// Built once for the process lifetime; Paused is Resumed reversed so the two cues pair
/// symmetrically.
#[cfg(any(test, feature = "test-support"))]
pub fn samples(cue: Cue) -> &'static [i16] {
    static RESUMED: OnceLock<Vec<i16>> = OnceLock::new();
    static PAUSED: OnceLock<Vec<i16>> = OnceLock::new();
    match cue {
        Cue::Resumed => RESUMED
            .get_or_init(|| {
                seeddesk_ui::appearance::theme::sounds::Sounds::original()
                    .resumed
                    .render()
                    .unwrap()
                    .unwrap()
                    .samples
            })
            .as_slice(),
        Cue::Paused => PAUSED
            .get_or_init(|| {
                let mut falling = samples(Cue::Resumed).to_vec();
                falling.reverse();
                falling
            })
            .as_slice(),
    }
}

#[cfg(any(test, feature = "test-support"))]
pub fn sound(cue: Cue) -> Sound {
    Sound {
        name: cue.name(),
        rate: 48_000,
        channels: 1,
        samples: samples(cue).into(),
    }
}

/// Asks the machine's sound server for one cue, and answers whether anything
/// is going to play it. A desktop with no sound server to play it on is an
/// ordinary desktop: the press did what it was for, and nothing said so.
pub fn play(cue: Cue) -> bool {
    play_event(match cue {
        Cue::Resumed => Event::Resumed,
        Cue::Paused => Event::Paused,
    })
}

pub fn play_event(event: Event) -> bool {
    play_event_with(event, next_seed(), 0.0)
}

/// Position in the enclosing screen: 0 is its left edge, 1 its right edge.
/// Keep the image comfortably inside the speakers; themes opt into stereo.
pub fn play_event_at(event: Event, position: f64) -> bool {
    let pan = if position.is_finite() {
        (position.clamp(0.0, 1.0) * 2.0 - 1.0) * 0.8
    } else {
        0.0
    };
    play_event_with(event, next_seed(), pan)
}

fn next_seed() -> u64 {
    // No wall clock is needed: a process-local event sequence changes each play.
    // Tests can supply a seed explicitly through play_event_with.
    static SEQUENCE: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);
    SEQUENCE.fetch_add(1, std::sync::atomic::Ordering::Relaxed)
}

pub fn play_event_with(event: Event, seed: u64, pan: f64) -> bool {
    if !seeddesk_ui::appearance::event_sounds() {
        return false;
    }
    seeddesk_ui::appearance::theme::with(|theme| {
        let definition = theme.sounds.get(event);
        if matches!(
            definition,
            seeddesk_ui::appearance::theme::sounds::Sound::Silent
        ) {
            return false;
        }
        sound::play_theme(
            event.name(),
            definition.clone(),
            seeddesk_ui::appearance::theme::sounds::RenderOptions { seed, pan },
        )
    })
}

#[cfg(test)]
fn rising() -> Vec<i16> {
    let mut mixed = vec![0.0_f32; LENGTH];
    note(&mut mixed, LOW_HERTZ, LOW_SPAN, LOW_GAIN);
    note(&mut mixed, HIGH_HERTZ, HIGH_SPAN, HIGH_GAIN);
    let loudest = mixed
        .iter()
        .fold(0.0_f32, |loudest, sample| loudest.max(sample.abs()));
    // Two notes that overlap add up where they meet, so the mixture is scaled
    // by what it actually reached rather than by what either note asked for.
    let scale = if loudest > 0.0 {
        PEAK / loudest * f32::from(i16::MAX)
    } else {
        0.0
    };
    mixed
        .iter()
        .map(|sample| {
            (sample * scale)
                .round()
                .clamp(f32::from(i16::MIN), f32::from(i16::MAX)) as i16
        })
        .collect()
}

/// Adds one note to the mixture: a sine over the span this note occupies,
/// under a raised cosine that leaves both ends of that span silent.
#[cfg(test)]
fn note(mixed: &mut [f32], hertz: f32, span: (f32, f32), gain: f32) {
    let length = mixed.len();
    let scaled =
        |fraction: f32| (fraction * length as f32).round().clamp(0.0, length as f32) as usize;
    let (start, end) = (scaled(span.0), scaled(span.1));
    let Some(within) = mixed.get_mut(start..end) else {
        return;
    };
    let span_length = within.len() as f32;
    for (offset, sample) in within.iter_mut().enumerate() {
        let position = offset as f32 / span_length;
        let envelope = 0.5 - 0.5 * (TAU * position).cos();
        *sample += gain * envelope * (TAU * hertz * offset as f32 / RATE as f32).sin();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// How often the samples cross zero, which is what says how high the note
    /// carrying them is without a spectrum to read.
    fn crossings(samples: &[i16]) -> usize {
        samples
            .windows(2)
            .filter(|pair| (pair[0] < 0) != (pair[1] < 0))
            .count()
    }

    #[test]
    fn the_paused_cue_is_the_resumed_one_played_backwards() {
        let resumed = samples(Cue::Resumed);
        assert_eq!(resumed, rising(), "Original preserves every old sample");
        let paused = samples(Cue::Paused);
        let backwards: Vec<i16> = resumed.iter().rev().copied().collect();
        assert_eq!(paused, backwards.as_slice());
        assert_ne!(
            paused, resumed,
            "a cue that reads the same both ways round would make the two \
             presses indistinguishable"
        );
        assert_eq!(resumed.len(), LENGTH);
    }

    #[test]
    fn the_resumed_cue_climbs_and_the_paused_one_falls() {
        for (cue, climbing) in [(Cue::Resumed, true), (Cue::Paused, false)] {
            let samples = samples(cue);
            let third = samples.len() / 3;
            let opening = crossings(&samples[..third]);
            let closing = crossings(&samples[samples.len() - third..]);
            assert_eq!(
                closing > opening,
                climbing,
                "{} opens at {opening} crossings and closes at {closing}",
                cue.name()
            );
        }
    }

    /// Asserts silence at both ends and sample-to-sample steps no steeper than the highest note;
    /// starting or ending mid-waveform clicks (at opposite ends when reversed).
    #[test]
    fn neither_cue_begins_or_ends_with_a_click() {
        // The steepest a sine of the higher note can be between two samples,
        // with a little room for the rounding to whole samples.
        let steepest = (TAU * HIGH_HERTZ / RATE as f32 * PEAK * f32::from(i16::MAX) * 1.2) as i32;
        for cue in [Cue::Resumed, Cue::Paused] {
            let samples = samples(cue);
            assert_eq!(samples.first(), Some(&0), "{}", cue.name());
            assert_eq!(samples.last(), Some(&0), "{}", cue.name());
            let step = samples
                .windows(2)
                .map(|pair| (i32::from(pair[1]) - i32::from(pair[0])).abs())
                .max()
                .unwrap_or_default();
            assert!(
                step <= steepest,
                "{} steps by {step} between samples, and nothing here may step \
                 by more than {steepest}",
                cue.name()
            );
        }
    }

    #[test]
    fn both_cues_stay_as_quiet_as_they_were_meant_to() {
        // Rounded up, because a sample is a whole number and the loudest one
        // is allowed to be the whole number the fraction above reaches.
        let allowed = (PEAK * f32::from(i16::MAX)).ceil() as i32;
        for cue in [Cue::Resumed, Cue::Paused] {
            let loudest = samples(cue)
                .iter()
                .map(|sample| i32::from(*sample).abs())
                .max()
                .unwrap_or_default();
            assert!(
                loudest <= allowed,
                "{} reaches {loudest} of the {allowed} it is allowed",
                cue.name()
            );
            assert!(
                loudest * 20 > allowed * 19,
                "{} reaches only {loudest} of the {allowed} it is allowed, \
                 which is a cue nobody will hear",
                cue.name()
            );
        }
    }
}
