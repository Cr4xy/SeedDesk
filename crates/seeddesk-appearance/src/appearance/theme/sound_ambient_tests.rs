use super::super::Sounds;
use super::*;
use crate::appearance::theme::{tests::shipped_themes, Theme};

const SECOND: usize = RATE as usize * 2;

fn tick() -> Sound {
    let Sound::Synthesized(mut synth) = Sounds::original().resumed else {
        panic!()
    };
    synth.milliseconds = 40;
    synth.notes.truncate(1);
    synth.notes[0].duration_ms = 40.0;
    Sound::Synthesized(synth)
}

fn bed() -> Ambient {
    Ambient {
        gain: 0.1,
        beds: vec![Bed {
            waveform: Some(Waveform::PinkNoise),
            hertz: None,
            gain: 0.8,
            filter: Some(Filter {
                kind: super::super::FilterKind::LowPass,
                hertz: 400.0,
                end_hertz: Some(1_200.0),
                resonance: 0.7,
            }),
            drift: Some(Drift {
                seconds: [0.2, 1.0],
                depth: 0.5,
            }),
            presence: None,
            crackle: Some(BedCrackle {
                pops_per_second: 20.0,
                hertz: [300.0, 3_000.0],
                decay_ms: [2.0, 9.0],
                gain: 0.6,
                pan_spread: 0.5,
            }),
            pan: 0.0,
            width: 0.6,
        }],
        layers: vec![Layer {
            sounds: vec![tick()],
            order: Order::Cycle,
            interval_seconds: [0.5, 0.5],
            gain: [0.5, 1.0],
            pan: Some([-0.5, 0.5]),
            presence: None,
        }],
    }
}

fn played(ambient: &Ambient, seed: u64, frames: usize, block: usize) -> Vec<i16> {
    let mut generator = Generator::new(Some(ambient), seed).unwrap();
    generator.fade_to(1.0, 0.0);
    let mut out = vec![0; frames * 2];
    for chunk in out.chunks_mut(block * 2) {
        generator.fill(chunk);
    }
    out
}

/// The server asks for whatever amounts it likes; the bed must not depend
/// on how it was cut up, or a seed would not reproduce it.
#[test]
fn a_bed_is_deterministic_for_its_seed_whatever_the_block_sizes() {
    let ambient = bed();
    let whole = played(&ambient, 7, SECOND, SECOND);
    assert_eq!(whole, played(&ambient, 7, SECOND, 441));
    assert_eq!(whole, played(&ambient, 7, SECOND, 1));
    assert_ne!(whole, played(&ambient, 8, SECOND, SECOND));
    assert!(whole.iter().any(|v| *v != 0));
}

/// A long run stays bounded and keeps changing: no loop, no decay to silence
/// and no runaway filter.
#[test]
fn a_long_bed_stays_bounded_and_never_repeats_a_second() {
    let ambient = bed();
    let mut generator = Generator::new(Some(&ambient), 3).unwrap();
    generator.fade_to(1.0, 0.0);
    let mut previous = vec![0; SECOND];
    let mut current = vec![0; SECOND];
    for second in 0..60 {
        generator.fill(&mut current);
        assert_ne!(current, previous, "second {second} repeated the last one");
        assert!(current.iter().any(|v| v.unsigned_abs() > 50));
        std::mem::swap(&mut current, &mut previous);
    }
}

#[test]
fn the_bed_fades_in_and_out_and_then_does_nothing() {
    let ambient = bed();
    let mut generator = Generator::new(Some(&ambient), 1).unwrap();
    let mut out = vec![1; 2_000];
    generator.fill(&mut out);
    assert!(out.iter().all(|v| *v == 0), "a new bed starts silent");
    assert!(generator.idle());
    generator.fade_to(1.0, 0.5);
    let mut out = vec![0; SECOND];
    generator.fill(&mut out);
    assert_eq!(generator.level(), 1.0);
    let early = out[..2_000].iter().map(|v| v.unsigned_abs()).max().unwrap();
    let late = out[SECOND - 20_000..]
        .iter()
        .map(|v| v.unsigned_abs())
        .max()
        .unwrap();
    assert!(early < late, "the bed rises from {early} to {late}");
    generator.fade_to(0.0, 0.25);
    generator.fill(&mut out);
    assert_eq!(generator.level(), 0.0);
    assert!(generator.idle());
    generator.fill(&mut out);
    assert!(out.iter().all(|v| *v == 0));
    generator.fade_to(1.0, 0.0);
    generator.fade_to(0.0, 0.0);
    assert!(generator.idle(), "turning it off is immediate");
}

#[test]
fn keystrokes_sound_with_or_without_a_bed_and_never_pile_up() {
    let mut generator = Generator::new(None, 0).unwrap();
    assert!(generator.strike(&tick(), 1));
    assert!(!generator.idle());
    let mut out = vec![0; 4_800];
    generator.fill(&mut out);
    assert!(out.iter().any(|v| *v != 0));
    assert!(
        generator.idle(),
        "a finished keystroke leaves nothing to play"
    );
    for seed in 0..(MAX_KEYSTROKES as u64 * 3) {
        assert!(generator.strike(&tick(), seed));
    }
    assert_eq!(generator.keystrokes.len(), MAX_KEYSTROKES);
    assert!(
        !generator.strike(&Sounds::original().countdown, 0),
        "44.1 kHz cannot join the stream"
    );
    assert!(!generator.strike(&Sound::Silent, 0));
}

#[test]
fn invalid_beds_are_refused_before_any_generator_exists() {
    let refuse = |mutate: &dyn Fn(&mut Ambient)| {
        let mut ambient = bed();
        mutate(&mut ambient);
        assert!(ambient.validate().is_err(), "{ambient:?}");
        assert!(Generator::new(Some(&ambient), 0).is_err());
    };
    for gain in [-0.1, MAX_AMBIENT_GAIN + 0.01, f64::NAN] {
        refuse(&|ambient| ambient.gain = gain);
    }
    refuse(&|ambient| {
        ambient.beds.clear();
        ambient.layers.clear();
    });
    refuse(&|ambient| ambient.beds = vec![ambient.beds[0]; MAX_BEDS + 1]);
    refuse(&|ambient| ambient.beds[0].waveform = Some(Waveform::Sine));
    refuse(&|ambient| {
        ambient.beds[0].waveform = None;
        ambient.beds[0].crackle = None;
    });
    refuse(&|ambient| {
        ambient.beds[0].drift = Some(Drift {
            seconds: [2.0, 1.0],
            depth: 0.5,
        });
    });
    refuse(&|ambient| {
        ambient.beds[0].presence = Some(Presence {
            absent_seconds: [0.0, 10.0],
            present_seconds: [5.0, 10.0],
            fade_seconds: 1.0,
        });
    });
    refuse(&|ambient| ambient.layers[0].interval_seconds = [0.1, 1.0]);
    refuse(&|ambient| ambient.layers[0].sounds = vec![Sound::Silent]);
    refuse(&|ambient| ambient.layers[0].sounds = vec![Sounds::original().countdown]);
    // A 320 ms sound twice a second in each of four layers is 2.56 s of
    // rendering a second: above the bound.
    refuse(&|ambient| {
        ambient.layers = vec![
            Layer {
                sounds: vec![Sounds::original().resumed],
                order: Order::Random,
                interval_seconds: [0.5, 1.0],
                gain: [1.0, 1.0],
                pan: None,
                presence: None,
            };
            4
        ];
    });
}

#[test]
fn older_theme_files_read_without_a_bed_or_keystrokes_and_write_none() {
    let original = Theme::original();
    assert!(original.sounds.ambient.is_none() && original.sounds.typing.is_none());
    let written = serde_json::to_value(&original.sounds).unwrap();
    assert!(written.get("ambient").is_none() && written.get("typing").is_none());
}

#[test]
fn a_missing_keystroke_kind_sounds_like_an_ordinary_key() {
    let typing = Typing {
        ordinary: tick(),
        enter: None,
        backspace: Some(Sound::Silent),
        space: None,
    };
    typing.validate().unwrap();
    assert_eq!(typing.get(Keystroke::Enter), &tick());
    assert_eq!(typing.get(Keystroke::Backspace), &Sound::Silent);
    let mut slow = typing.clone();
    slow.space = Some(Sounds::original().countdown);
    assert!(slow.validate().is_err());
}

fn write_wav(path: &std::path::Path, samples: &[i16]) {
    let mut bytes = Vec::with_capacity(44 + samples.len() * 2);
    let size = (samples.len() * 2) as u32;
    bytes.extend_from_slice(b"RIFF");
    bytes.extend_from_slice(&(36 + size).to_le_bytes());
    bytes.extend_from_slice(b"WAVEfmt ");
    bytes.extend_from_slice(&16_u32.to_le_bytes());
    bytes.extend_from_slice(&1_u16.to_le_bytes());
    bytes.extend_from_slice(&2_u16.to_le_bytes());
    bytes.extend_from_slice(&RATE.to_le_bytes());
    bytes.extend_from_slice(&(RATE * 4).to_le_bytes());
    bytes.extend_from_slice(&4_u16.to_le_bytes());
    bytes.extend_from_slice(&16_u16.to_le_bytes());
    bytes.extend_from_slice(b"data");
    bytes.extend_from_slice(&size.to_le_bytes());
    for sample in samples {
        bytes.extend_from_slice(&sample.to_le_bytes());
    }
    let mut output = seeddesk_atomic_file::Replacing::create(path).unwrap();
    std::io::Write::write_all(&mut output, &bytes).unwrap();
    output.commit().unwrap();
}

fn maybe_save_wav(
    directory: Option<&std::path::Path>,
    theme_name: &str,
    file_name: &str,
    samples: &[i16],
) {
    if let Some(directory) = directory {
        let directory = directory.join(theme_name);
        std::fs::create_dir_all(&directory).unwrap();
        write_wav(&directory.join(file_name), samples);
    }
}

const BURST: &str = "the quick brown fox\u{8}\u{8}x jumps\n";

fn burst(typing: &Typing, seed: u64) -> Vec<i16> {
    let mut generator = Generator::new(None, seed).unwrap();
    let mut out = Vec::new();
    let mut block = vec![0; 2 * RATE as usize / 1_000 * 20];
    for (index, character) in BURST.chars().enumerate() {
        let key = match character {
            '\n' => Keystroke::Enter,
            '\u{8}' => Keystroke::Backspace,
            ' ' => Keystroke::Space,
            _ => Keystroke::Ordinary,
        };
        assert!(
            generator.strike(typing.get(key), seed + index as u64) || typing.get(key).is_silent()
        );
        // 90–170 ms between keys, about 80 words a minute.
        for _ in 0..(5 + (index * 7) % 4) {
            generator.fill(&mut block);
            out.extend_from_slice(&block);
        }
    }
    for _ in 0..40 {
        generator.fill(&mut block);
        out.extend_from_slice(&block);
    }
    out
}

/// Every shipped bed and keyboard is valid and bounded; with
/// SEEDDESK_APP_FRAME_DIR set, it also writes a 20 s bed and a typing burst
/// per theme for listening.
#[test]
fn every_shipped_bed_and_keyboard_is_bounded_and_deterministic() {
    let directory = std::env::var_os("SEEDDESK_APP_FRAME_DIR").map(std::path::PathBuf::from);
    for theme in shipped_themes() {
        if let Some(ambient) = &theme.sounds.ambient {
            let seconds = if directory.is_some() { 20 } else { 3 };
            let samples = played(ambient, 11, RATE as usize * seconds, 4_800);
            assert_eq!(
                samples[..SECOND],
                played(ambient, 11, RATE as usize, RATE as usize)[..]
            );
            assert!(samples.iter().any(|v| *v != 0), "{} is silent", theme.name);
            let rms = (samples.iter().map(|v| f64::from(*v).powi(2)).sum::<f64>()
                / samples.len() as f64)
                .sqrt()
                / f64::from(i16::MAX);
            assert!(
                rms < 0.08,
                "{}'s bed is a background, at {rms} RMS",
                theme.name
            );
            maybe_save_wav(directory.as_deref(), &theme.name, "ambient.wav", &samples);
        }
        if let Some(typing) = &theme.sounds.typing {
            let samples = burst(typing, 5);
            assert_eq!(samples, burst(typing, 5));
            assert!(samples.iter().any(|v| *v != 0));
            maybe_save_wav(directory.as_deref(), &theme.name, "typing.wav", &samples);
        }
    }
}

#[test]
fn only_original_stays_without_a_personality() {
    for theme in shipped_themes() {
        let personal = theme.sounds.ambient.is_some() && theme.sounds.typing.is_some();
        assert_eq!(personal, theme.name != "original", "{}", theme.name);
    }
}
