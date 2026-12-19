use super::sounds::*;
use super::tests::{mutate_published, shipped_themes};
use super::Published;
use crate::appearance::Preferences;

#[test]
fn every_shipped_sound_is_bounded_and_deterministic() {
    for theme in shipped_themes() {
        for event in Event::ALL {
            let sound = theme.sounds.get(event);
            sound.validate().unwrap();
            let rendered = sound.render().unwrap();
            assert_eq!(rendered, sound.render().unwrap());
            if let Some(rendered) = rendered {
                if let Some(directory) = std::env::var_os("SEEDDESK_APP_FRAME_DIR") {
                    let directory = std::path::PathBuf::from(directory).join(&theme.name);
                    std::fs::create_dir_all(&directory).unwrap();
                    for seed in 0..3 {
                        let sample = sound
                            .render_with(RenderOptions { seed, pan: 0.0 })
                            .unwrap()
                            .unwrap();
                        let mut output = seeddesk_atomic_file::Replacing::create(
                            directory.join(format!("{}-{seed}.wav", event.name())),
                        )
                        .unwrap();
                        sample
                            .write_wav(std::io::BufWriter::new(&mut output))
                            .unwrap();
                        output.commit().unwrap();
                    }
                }
                assert!(
                    rendered.samples.len()
                        <= (rendered.rate * MAX_MILLISECONDS / 1_000) as usize
                            * usize::from(rendered.channels)
                );
                assert!(rendered
                    .samples
                    .iter()
                    .all(|sample| f64::from(sample.unsigned_abs())
                        <= (MAX_GAIN * f64::from(i16::MAX)).ceil()));
            }
        }
    }
}

#[test]
fn invalid_parameters_are_refused_before_any_sample_allocation() {
    let Sound::Synthesized(original) = Sounds::original().resumed else {
        panic!()
    };
    let refuse = |mutate: &dyn Fn(&mut Synth)| {
        let mut synth = original.clone();
        mutate(&mut synth);
        assert!(Sound::Synthesized(synth).render().is_err());
    };
    for duration in [0, MAX_MILLISECONDS + 1, u32::MAX] {
        refuse(&|synth| synth.milliseconds = duration);
    }
    for gain in [-1.0, MAX_GAIN + 0.01, f64::NAN, f64::INFINITY] {
        refuse(&|synth| synth.gain = gain);
    }
    for hertz in [0.0, 8_001.0, f64::NAN] {
        refuse(&|synth| synth.notes[0].hertz = hertz);
    }
    for duration in [-1.0, 0.0, 321.0, f64::INFINITY] {
        refuse(&|synth| synth.notes[0].duration_ms = duration);
    }
    refuse(&|synth| synth.rate = u32::MAX);
    refuse(&|synth| synth.notes.clear());
    refuse(&|synth| synth.notes = vec![synth.notes[0]; MAX_NOTES + 1]);
    refuse(&|synth| {
        synth.envelope = Envelope::Bell {
            attack_ms: 0.0,
            decay_ms: 1.0,
            release_ms: 1.0,
            overtone: 0.1,
            overtone_decay_ms: 1.0,
        };
    });
}

#[test]
fn waveforms_envelopes_and_reversal_keep_their_bounds() {
    for waveform in [
        Waveform::Sine,
        Waveform::Triangle,
        Waveform::Square,
        Waveform::Noise,
    ] {
        for mut sound in [Sounds::original().resumed, Sounds::original().countdown] {
            let Sound::Synthesized(synth) = &mut sound else {
                panic!()
            };
            synth.waveform = waveform;
            let forward = sound.render().unwrap().unwrap();
            let Sound::Synthesized(synth) = &mut sound else {
                panic!()
            };
            synth.reverse = true;
            let backward = sound.render().unwrap().unwrap();
            assert_eq!(
                backward.samples,
                forward.samples.iter().rev().copied().collect::<Vec<_>>()
            );
            assert_eq!(forward.samples.first(), Some(&0));
            assert_eq!(forward.samples.last(), Some(&0));
        }
    }
}

#[test]
fn bundled_files_are_embedded_bounded_and_never_filesystem_paths() {
    let sound = Sound::Bundled {
        file: "soft-click".into(),
        gain: 0.5,
    };
    let rendered = sound.render().unwrap().unwrap();
    assert_eq!(rendered.rate, 48_000);
    assert_eq!(rendered.samples.len(), 3_840);
    assert!(rendered.samples.iter().any(|sample| *sample != 0));
    for file in ["/tmp/sound.wav", "../soft-click", "unbundled"] {
        assert!(Sound::Bundled {
            file: file.into(),
            gain: 0.1
        }
        .render()
        .is_err());
    }
}

#[test]
fn event_sounds_are_on_by_default_and_only_off_is_written() {
    let preferences = Preferences::default();
    let written = serde_json::to_value(&preferences).unwrap();
    assert!(preferences.event_sounds);
    assert!(written.get("event_sounds").is_none());
    assert!(
        serde_json::from_value::<Preferences>(written)
            .unwrap()
            .event_sounds
    );
    let off = Preferences {
        event_sounds: false,
        ..preferences
    };
    let written = serde_json::to_value(&off).unwrap();
    assert_eq!(written["event_sounds"], false);
    assert_eq!(serde_json::from_value::<Preferences>(written).unwrap(), off);
}

#[test]
fn publication_preserves_whole_sound_variants_and_refuses_bad_gain() {
    let mut published = Published::of(&Preferences::default());
    published.theme.sounds.notification = published.theme.sounds.resumed.clone();
    published.theme.sounds.paused = Sound::Silent;
    published.theme.sounds.warning = Sound::Bundled {
        file: "soft-click".into(),
        gain: 0.3,
    };
    let bytes = published.to_bytes().unwrap();
    assert_eq!(Published::read(&bytes).unwrap(), published);
    assert!(mutate_published(&published, |bad| {
        bad["theme"]["sounds"]["warning"]["gain"] = 9.0.into();
    })
    .is_err());
    // A waveform a newer SeedDesk has keeps this build's own sound for that
    // event, and the rest of the theme is still read.
    let read = mutate_published(&published, |newer| {
        newer["theme"]["sounds"]["notification"]["waveform"] = "pluck".into();
    })
    .unwrap();
    assert_eq!(read.theme.sounds.notification, Sound::Silent);
    assert_eq!(read.theme.sounds.warning, published.theme.sounds.warning);
}

#[test]
fn noise_is_deterministic_and_changes_as_often_as_its_notes_ask() {
    let rustle = |hertz: f64| {
        Sound::Synthesized(Synth {
            synthesis: None,
            rate: 48_000,
            milliseconds: 200,
            waveform: Waveform::Noise,
            notes: vec![Note {
                voice: None,
                hertz,
                start_ms: 0.0,
                duration_ms: 200.0,
                gain: 1.0,
            }],
            envelope: Envelope::RaisedCosine,
            gain: 0.2,
            reverse: false,
        })
        .render()
        .unwrap()
        .unwrap()
    };
    assert_eq!(rustle(4_000.0), rustle(4_000.0));
    let changes = |rendered: &Rendered| {
        rendered
            .samples
            .windows(2)
            .filter(|pair| (pair[0] > 0) != (pair[1] > 0))
            .count()
    };
    assert!(changes(&rustle(6_000.0)) > changes(&rustle(60.0)) * 10);
    let peak = rustle(4_000.0)
        .samples
        .iter()
        .map(|sample| i32::from(*sample).abs())
        .max()
        .unwrap();
    assert!(peak <= (0.2 * f64::from(i16::MAX)).ceil() as i32);
}

/// The window sounds are silent unless a theme writes them, so a theme file
/// from before them reads as it did, and Original writes neither.
#[test]
fn window_sounds_are_written_only_by_a_theme_that_sounds_them() {
    let original = serde_json::to_value(Sounds::original()).expect("written");
    assert!(original.get("window_open").is_none());
    assert!(original.get("window_close").is_none());
    let read: Sounds = serde_json::from_value(original).expect("read back");
    assert_eq!(read.window_open, Sound::Silent);
    let mut sounding = Sounds::original();
    sounding.window_close = sounding.resumed.clone();
    let written = serde_json::to_value(&sounding).expect("written");
    assert_eq!(written["window_close"]["kind"], "synthesized");
}
