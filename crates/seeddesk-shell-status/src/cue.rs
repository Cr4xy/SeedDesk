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
    let home = seeddesk_ui::appearance::theme::repository::bundle_home();
    seeddesk_ui::appearance::theme::with(|theme| {
        let definition = theme.sounds.get(event);
        if matches!(
            definition,
            seeddesk_ui::appearance::theme::sounds::Sound::Silent
        ) {
            return false;
        }
        let sample = match definition {
            seeddesk_ui::appearance::theme::sounds::Sound::Sample { asset, .. } => {
                seeddesk_ui::appearance::theme::sounds::ThemeBundleAudio::for_theme_with_home(
                    theme,
                    asset,
                    home.as_deref(),
                )
            }
            _ => None,
        };
        sound::play_theme_with_sample(
            event.name(),
            definition.clone(),
            seeddesk_ui::appearance::theme::sounds::RenderOptions { seed, pan },
            sample,
            home,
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

    #[test]
    fn sample_backed_event_sound_plays_verified_wav_and_falls_back_to_silence_on_corruption() {
        use seeddesk_ui::appearance::theme::bundle::{
            BundleAsset, BundleAssetKind, BundleFonts, ThemeBundleSpec, BUNDLE_SCHEMA,
        };
        use seeddesk_ui::appearance::theme::{
            bundle_assets, repository, sounds::Sound as ThemeSound, Published, Theme, ThemeName,
        };
        use seeddesk_ui::appearance::{self, Accent, Snapshot};
        use std::sync::Arc;

        let home = std::env::temp_dir().join(format!(
            "seeddesk-shell-status-wav-{}-{}",
            std::process::id(),
            line!()
        ));
        let _ = std::fs::remove_dir_all(&home);
        let commit = "0123456789abcdef0123456789abcdef01234567";
        let samples: Vec<i16> = (0..4_800)
            .map(|i| {
                (((i as f64 / 48_000.0) * 520.0 * std::f64::consts::TAU).sin() * 18_000.0) as i16
            })
            .collect();
        let data_bytes = (samples.len() * 2) as u32;
        let mut wav = Vec::with_capacity(44 + data_bytes as usize);
        wav.extend_from_slice(b"RIFF");
        wav.extend_from_slice(&(36 + data_bytes).to_le_bytes());
        wav.extend_from_slice(b"WAVEfmt ");
        wav.extend_from_slice(&16_u32.to_le_bytes());
        wav.extend_from_slice(&1_u16.to_le_bytes());
        wav.extend_from_slice(&1_u16.to_le_bytes());
        wav.extend_from_slice(&48_000_u32.to_le_bytes());
        wav.extend_from_slice(&96_000_u32.to_le_bytes());
        wav.extend_from_slice(&2_u16.to_le_bytes());
        wav.extend_from_slice(&16_u16.to_le_bytes());
        wav.extend_from_slice(b"data");
        wav.extend_from_slice(&data_bytes.to_le_bytes());
        for s in samples {
            wav.extend_from_slice(&s.to_le_bytes());
        }
        let sha = bundle_assets::sha256_hex(&wav);
        let bundle_root = repository::bundle_dir(&home, "demo", "bell", commit);
        std::fs::create_dir_all(bundle_root.join("assets")).unwrap();
        seeddesk_atomic_file::write(bundle_root.join("assets/bell.wav"), &wav).unwrap();

        let reference = repository::reference("demo", "bell").unwrap();
        let mut theme = Theme::original();
        theme.name = reference.clone();
        theme.label = "Bell".into();
        theme.sounds.notification = ThemeSound::Sample {
            asset: "bell".into(),
            gain: 0.3,
            variation: None,
            stereo: false,
        };
        theme.bundle = Some(ThemeBundleSpec {
            bundle_schema: BUNDLE_SCHEMA,
            assets: vec![BundleAsset {
                id: "bell".into(),
                kind: BundleAssetKind::Audio,
                path: "assets/bell.wav".into(),
                sha256: sha,
                max_bytes: wav.len() as u64,
            }],
            materials: Vec::new(),
            wasm: None,
            accent: None,
            background_image: None,
            fonts: BundleFonts::default(),
        });

        let previous_available = repository::available();
        let previous_home = repository::bundle_home();
        let mut next = (*previous_available).clone();
        next.themes.push(repository::AvailableTheme {
            reference: reference.clone(),
            repository: Some("demo".into()),
            commit: Some(commit.into()),
            preview_owner: None,
            request: None,
            theme: Arc::new(theme.clone()),
        });
        repository::adopt_available(Arc::new(next));
        repository::adopt_bundle_home(Some(home.clone()));

        let mut snap = Snapshot::default();
        snap.preferences.theme = ThemeName::new(&reference).unwrap();
        snap.theme = Some(Arc::new(Published {
            accent: Accent::ORIGINAL,
            theme: theme.clone(),
        }));
        appearance::adopt(snap.clone());

        let before = sound::recordings().len();
        assert!(play_event_with(Event::Notification, 0, 0.0));
        let recorded = sound::recordings();
        assert_eq!(recorded.len(), before + 1);
        let last = recorded.last().unwrap();
        assert_eq!(last.name, Event::Notification.name());
        assert_eq!(last.rate, 48_000);
        assert!(last.samples.iter().any(|&s| s != 0));

        // Corrupt WAV on disk falls back gracefully to silence without crashing.
        seeddesk_atomic_file::write(bundle_root.join("assets/bell.wav"), b"not wav").unwrap();
        let mut bad_theme = theme;
        bad_theme.bundle.as_mut().unwrap().assets[0].sha256 = "0".repeat(64);
        let mut bad_avail = (*previous_available).clone();
        bad_avail.themes.push(repository::AvailableTheme {
            reference: reference.clone(),
            repository: Some("demo".into()),
            commit: Some(commit.into()),
            preview_owner: None,
            request: None,
            theme: Arc::new(bad_theme.clone()),
        });
        repository::adopt_available(Arc::new(bad_avail));
        snap.theme = Some(Arc::new(Published {
            accent: Accent::ORIGINAL,
            theme: bad_theme,
        }));
        appearance::adopt(snap);
        assert!(!play_event_with(Event::Notification, 0, 0.0));

        appearance::adopt(Snapshot::default());
        repository::adopt_bundle_home(previous_home);
        repository::adopt_available(previous_available);
        let _ = std::fs::remove_dir_all(&home);
    }
}
