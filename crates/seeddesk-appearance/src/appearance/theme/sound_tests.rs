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
        variation: None,
        stereo: false,
    };
    let rendered = sound.render().unwrap().unwrap();
    assert_eq!(rendered.rate, 48_000);
    assert_eq!(rendered.samples.len(), 3_840);
    assert!(rendered.samples.iter().any(|sample| *sample != 0));
    for file in ["/tmp/sound.wav", "../soft-click", "unbundled"] {
        assert!(Sound::Bundled {
            file: file.into(),
            gain: 0.1,
            variation: None,
            stereo: false,
        }
        .render()
        .is_err());
    }
}

/// Paper's fire is a recording: each closing plays it a little higher or lower and louder or
/// softer, from where the window stood, and one seed always alike.
#[test]
fn a_recording_varies_with_its_seed_and_sounds_from_its_place() {
    let fire = crate::appearance::theme::named("paper")
        .expect("Paper ships")
        .sounds
        .window_close;
    let heard = |seed, pan| {
        fire.render_with(RenderOptions { seed, pan })
            .unwrap()
            .expect("Paper's windows are heard burning")
    };
    let power = |rendered: &Rendered, side: usize| {
        rendered
            .samples
            .iter()
            .skip(side)
            .step_by(2)
            .map(|sample| f64::from(*sample).powi(2))
            .sum::<f64>()
    };
    let middle = heard(1, 0.0);
    assert_eq!(middle, heard(1, 0.0));
    assert_eq!(middle.channels, 2);
    assert!((power(&middle, 0) / power(&middle, 1) - 1.0).abs() < 1e-3);
    let left = heard(1, -0.8);
    assert!(power(&left, 0) > 10.0 * power(&left, 1));
    let lengths: std::collections::BTreeSet<usize> =
        (0..8).map(|seed| heard(seed, 0.0).samples.len()).collect();
    assert!(lengths.len() > 4, "its pace varies: {lengths:?}");
    // Recorded for 1.7 s, it keeps within a twentieth of that.
    let seconds = |samples: usize| samples as f64 / 2.0 / 48_000.0;
    assert!(lengths
        .iter()
        .all(|samples| (seconds(*samples) - 1.7).abs() < 0.085));
}

#[test]
fn a_recording_is_refused_a_gain_or_a_variation_past_its_bounds() {
    let recording = |gain, pitch_cents, lost, stereo| Sound::Bundled {
        file: "paper-fire".into(),
        gain,
        variation: Some(Retake {
            pitch_cents,
            gain: lost,
        }),
        stereo,
    };
    assert!(recording(0.35, 100.0, 0.25, true).validate().is_ok());
    for refused in [
        recording(0.4, 10.0, 0.1, true),
        recording(0.6, 10.0, 0.1, false),
        recording(0.1, 101.0, 0.1, true),
        recording(0.1, f64::NAN, 0.1, true),
        recording(0.1, 10.0, 0.3, true),
    ] {
        assert!(refused.validate().is_err(), "{refused:?}");
    }
    // Written as before it could vary, a recording says nothing new.
    let plain = serde_json::json!({ "kind": "bundled", "file": "soft-click", "gain": 0.3 });
    let read: Sound = serde_json::from_value(plain.clone()).unwrap();
    assert_eq!(serde_json::to_value(read).unwrap(), plain);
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
        variation: None,
        stereo: false,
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

fn make_pcm16_wav(rate: u32, channels: u16, samples: &[i16]) -> Vec<u8> {
    let data_bytes = (samples.len() * 2) as u32;
    let block_align = channels * 2;
    let byte_rate = rate * u32::from(block_align);
    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16_u32.to_le_bytes());
    out.extend_from_slice(&1_u16.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&16_u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for &sample in samples {
        out.extend_from_slice(&sample.to_le_bytes());
    }
    out
}

fn make_f32_wav(rate: u32, channels: u16, samples: &[f32]) -> Vec<u8> {
    let data_bytes = (samples.len() * 4) as u32;
    let block_align = channels * 4;
    let byte_rate = rate * u32::from(block_align);
    let mut out = Vec::with_capacity(44 + data_bytes as usize);
    out.extend_from_slice(b"RIFF");
    out.extend_from_slice(&(36 + data_bytes).to_le_bytes());
    out.extend_from_slice(b"WAVE");
    out.extend_from_slice(b"fmt ");
    out.extend_from_slice(&16_u32.to_le_bytes());
    out.extend_from_slice(&3_u16.to_le_bytes());
    out.extend_from_slice(&channels.to_le_bytes());
    out.extend_from_slice(&rate.to_le_bytes());
    out.extend_from_slice(&byte_rate.to_le_bytes());
    out.extend_from_slice(&block_align.to_le_bytes());
    out.extend_from_slice(&32_u16.to_le_bytes());
    out.extend_from_slice(b"data");
    out.extend_from_slice(&data_bytes.to_le_bytes());
    for &sample in samples {
        out.extend_from_slice(&sample.to_le_bytes());
    }
    out
}

#[test]
fn wav_decoder_supports_pcm16_f32_stereo_and_resamples_to_48khz_with_strict_bounds() {
    use super::sound_wav::{decode_wav_resampled, validate_wav_pcm};

    // 1. 24 kHz mono PCM16 resamples cleanly to 48 kHz (2x frame count).
    let pcm_in: Vec<i16> = (0..240)
        .map(|i| (((i as f64 / 24.0) * std::f64::consts::TAU).sin() * 16_000.0) as i16)
        .collect();
    let wav24 = make_pcm16_wav(24_000, 1, &pcm_in);
    validate_wav_pcm(&wav24, 1_024 * 1_024, u64::from(MAX_MILLISECONDS)).unwrap();
    let decoded = decode_wav_resampled(&wav24, 1_024 * 1_024, u64::from(MAX_MILLISECONDS)).unwrap();
    assert_eq!(decoded.rate, STREAM_RATE);
    assert_eq!(decoded.channels, 1);
    assert_eq!(decoded.frame_count(), 480);
    assert!(decoded.samples.iter().all(|s| s.is_finite()));

    // 2. 44.1 kHz stereo IEEE float32 decodes & resamples preserving channel separation.
    let mut f32_in = Vec::with_capacity(441 * 2);
    for _ in 0..441 {
        f32_in.push(0.5);
        f32_in.push(-0.25);
    }
    let wav_f32 = make_f32_wav(44_100, 2, &f32_in);
    let stereo =
        decode_wav_resampled(&wav_f32, 1_024 * 1_024, u64::from(MAX_MILLISECONDS)).unwrap();
    assert_eq!(stereo.rate, STREAM_RATE);
    assert_eq!(stereo.channels, 2);
    assert_eq!(stereo.frame_count(), 480);
    assert!((stereo.samples[0] - 0.5).abs() < 1e-4);
    assert!((stereo.samples[1] + 0.25).abs() < 1e-4);

    // 3. Non-finite float samples (NaN / Inf) are refused before use.
    let wav_nan = make_f32_wav(48_000, 1, &[0.1, f32::NAN, 0.2]);
    assert!(validate_wav_pcm(&wav_nan, 1_024 * 1_024, u64::from(MAX_MILLISECONDS)).is_err());
    assert!(decode_wav_resampled(&wav_nan, 1_024 * 1_024, u64::from(MAX_MILLISECONDS)).is_err());

    let wav_inf = make_f32_wav(48_000, 1, &[0.1, f32::INFINITY, 0.2]);
    assert!(validate_wav_pcm(&wav_inf, 1_024 * 1_024, u64::from(MAX_MILLISECONDS)).is_err());

    // 4. Duration exceeding MAX_MILLISECONDS (3000 ms) is refused.
    let too_long = make_pcm16_wav(8_000, 1, &vec![1_000_i16; 8_000 * 3 + 8]);
    let err =
        validate_wav_pcm(&too_long, 4 * 1_024 * 1_024, u64::from(MAX_MILLISECONDS)).unwrap_err();
    assert!(
        err.is_over_limit(),
        "over-duration should report over_limit: {err}"
    );

    // 5. Truncated data chunk is refused.
    let truncated = &wav24[..wav24.len() - 7];
    assert!(validate_wav_pcm(truncated, 1_024 * 1_024, u64::from(MAX_MILLISECONDS)).is_err());
}

#[test]
fn sample_sound_validation_theme_crosscheck_published_compat_and_stream_mixing() {
    use super::bundle::{
        AssetDecodeBudgets, BundleAsset, BundleAssetKind, BundleFonts, ThemeBundleSpec,
        BUNDLE_SCHEMA,
    };
    use super::repository::AvailableTheme;
    use super::{bundle_assets, repository, Theme};
    use std::sync::Arc;

    // 1. Gain and Retake bounds + minimal JSON round-trip.
    let plain = serde_json::json!({ "kind": "sample", "asset": "chime", "gain": 0.35 });
    let read: Sound = serde_json::from_value(plain.clone()).unwrap();
    assert_eq!(serde_json::to_value(&read).unwrap(), plain);
    read.validate().expect("valid sample sound");

    for bad in [
        Sound::Sample {
            asset: "chime".into(),
            gain: -0.01,
            variation: None,
            stereo: false,
        },
        Sound::Sample {
            asset: "chime".into(),
            gain: MAX_GAIN + 0.01,
            variation: None,
            stereo: false,
        },
        Sound::Sample {
            asset: "chime".into(),
            gain: f64::NAN,
            variation: None,
            stereo: false,
        },
        Sound::Sample {
            asset: "../escape".into(),
            gain: 0.2,
            variation: None,
            stereo: false,
        },
        Sound::Sample {
            asset: "chime".into(),
            gain: 0.4,
            variation: Some(Retake {
                pitch_cents: 20.0,
                gain: 0.1,
            }),
            stereo: true,
        },
    ] {
        assert!(bad.validate().is_err(), "{bad:?}");
    }

    // 2. Theme::validate cross-checks Sound::Sample against bundle.assets (kind == Audio).
    let home = std::env::temp_dir().join(format!(
        "seeddesk-bundle-audio-test-{}-{}",
        std::process::id(),
        line!()
    ));
    let _ = std::fs::remove_dir_all(&home);
    let commit = "fedcba9876543210fedcba9876543210fedcba98";
    let tone: Vec<i16> = (0..4_800)
        .map(|i| (((i as f64 / 48_000.0) * 440.0 * std::f64::consts::TAU).sin() * 20_000.0) as i16)
        .collect();
    let wav = make_pcm16_wav(48_000, 1, &tone);
    let wav_sha = bundle_assets::sha256_hex(&wav);
    let bundle_root = repository::bundle_dir(&home, "demo", "chimes", commit);
    std::fs::create_dir_all(bundle_root.join("assets")).unwrap();
    seeddesk_atomic_file::write(bundle_root.join("assets/chime.wav"), &wav).unwrap();

    let reference = repository::reference("demo", "chimes").unwrap();
    let mut theme = Theme::original();
    theme.name = reference.clone();
    theme.label = "Chimes".into();
    theme.sounds.notification = Sound::Sample {
        asset: "chime".into(),
        gain: 0.3,
        variation: None,
        stereo: false,
    };
    theme.sounds.typing = Some(Box::new(Typing {
        ordinary: Sound::Sample {
            asset: "chime".into(),
            gain: 0.2,
            variation: None,
            stereo: false,
        },
        enter: None,
        backspace: None,
        space: None,
    }));

    // Missing bundle fails Theme::validate.
    assert!(theme.validate().is_err());

    // Wrong asset kind (Texture instead of Audio) fails Theme::validate.
    theme.bundle = Some(ThemeBundleSpec {
        bundle_schema: BUNDLE_SCHEMA,
        assets: vec![BundleAsset {
            id: "chime".into(),
            kind: BundleAssetKind::Texture,
            path: "assets/chime.wav".into(),
            sha256: wav_sha.clone(),
            max_bytes: wav.len() as u64,
        }],
        materials: Vec::new(),
        wasm: None,
        accent: None,
        background_image: None,
        fonts: BundleFonts::default(),
    });
    assert!(theme.validate().is_err());

    // Declared Audio asset passes Theme::validate.
    theme.bundle.as_mut().unwrap().assets[0].kind = BundleAssetKind::Audio;
    theme.validate().expect("valid sample-backed theme");

    // 3. Published::read preserves Sound::Sample even though Published strips `bundle`,
    //    and skips unknown future Sound variants cleanly.
    let published = Published {
        accent: super::Accent::ORIGINAL,
        theme: theme.clone(),
    };
    let bytes = published.to_bytes().unwrap();
    let reread = Published::read(&bytes).unwrap();
    assert!(reread.theme.bundle.is_none());
    assert_eq!(reread.theme.sounds.notification, theme.sounds.notification);
    let unknown = mutate_published(&published, |doc| {
        doc["theme"]["sounds"]["warning"] = serde_json::json!({
            "kind": "future_granular_v9",
            "gain": 0.2
        });
    })
    .unwrap();
    assert_eq!(unknown.theme.sounds.warning, Sound::Silent);
    assert_eq!(unknown.theme.sounds.notification, theme.sounds.notification);

    // 4. Verified SampleBank loading, SHA-256 mismatch refusal, and trust budget enforcement.
    let previous_available = repository::available();
    let mut next_available = (*previous_available).clone();
    next_available.themes.push(AvailableTheme {
        reference: reference.clone(),
        repository: Some("demo".into()),
        commit: Some(commit.into()),
        preview_owner: None,
        request: None,
        theme: Arc::new(theme.clone()),
    });
    repository::adopt_available(Arc::new(next_available));

    let audio = ThemeBundleAudio::for_theme_with_home(&reread.theme, "chime", Some(&home)).unwrap();
    let mut bad_sha = audio.clone();
    bad_sha.sha256 = "0".repeat(64);
    assert!(bad_sha.load_decoded(Some(&home)).is_err());

    // Over STRICT_UNTRUSTED max_audio_bytes (2 MiB) is refused.
    let oversize_samples =
        vec![0_i16; (AssetDecodeBudgets::STRICT_UNTRUSTED.max_audio_bytes as usize / 2) + 16];
    let oversize_wav = make_pcm16_wav(192_000, 1, &oversize_samples);
    seeddesk_atomic_file::write(bundle_root.join("assets/huge.wav"), &oversize_wav).unwrap();
    let big_audio = ThemeBundleAudio {
        path: "assets/huge.wav".into(),
        sha256: bundle_assets::sha256_hex(&oversize_wav),
        max_bytes: oversize_wav.len() as u64,
        ..audio
    };
    assert!(big_audio.load_decoded(Some(&home)).is_err());

    // Valid SampleBank renders non-silent PCM and mixes into ThemeStream.
    let bank = Arc::new(SampleBank::load_for_theme(&reread.theme, Some(&home)));
    assert_eq!(bank.len(), 1);
    let rendered = theme
        .sounds
        .notification
        .render_with_samples(RenderOptions::default(), Some(&bank))
        .unwrap()
        .expect("renders decoded sample");
    assert_eq!(rendered.rate, STREAM_RATE);
    assert!(rendered.samples.iter().any(|&s| s != 0));

    // Missing sample falls back gracefully to None (silence) without error.
    let missing = theme
        .sounds
        .notification
        .render_with_samples(RenderOptions::default(), Some(&SampleBank::default()))
        .unwrap();
    assert!(missing.is_none());

    // ThemeStream accepts SampleBank and mixes Sound::Sample keystrokes.
    let mut stream = ThemeStream::new(42);
    stream
        .settle_with_samples(
            theme.sounds.ambient.as_deref(),
            bank,
            BedTarget {
                level: 1.0,
                immediate: true,
            },
        )
        .unwrap();
    let strike_sound = theme.sounds.typing.as_ref().unwrap().ordinary.clone();
    assert!(stream.strike(&strike_sound));
    let mut mix = vec![0i16; 2048];
    stream.fill(&mut mix);
    assert!(mix.iter().any(|&s| s != 0));

    repository::adopt_available(previous_available);
    let _ = std::fs::remove_dir_all(&home);
}

#[test]
fn published_shipped_theme_keeps_local_base_sound_when_newer_build_names_unknown_sample_asset() {
    use super::published::Published;
    use super::{carried, named, Theme};
    use crate::appearance::Accent;

    // Exercise both a shipped theme that carries a bundle (if present) and Original.
    let mut targets = vec![Theme::original()];
    if let Some(bundled) = carried()
        .iter()
        .filter_map(|shipped| named(shipped.name))
        .find(|theme| theme.bundle.is_some())
    {
        targets.push(bundled);
    }
    for base in targets {
        let mut doc: serde_json::Value = serde_json::from_slice(
            &Published {
                accent: Accent::ORIGINAL,
                theme: base.clone(),
            }
            .to_bytes()
            .unwrap(),
        )
        .unwrap();
        let future_sample = serde_json::json!({
            "kind": "sample",
            "asset": "future_asset_not_in_this_build",
            "gain": 0.25,
            "stereo": false
        });
        let sounds = doc["theme"]["sounds"].as_object_mut().unwrap();
        sounds.insert("notification".into(), future_sample.clone());
        sounds.insert(
            "typing".into(),
            serde_json::json!({
                "ordinary": future_sample,
            }),
        );
        let bytes = serde_json::to_vec(&doc).unwrap();
        let read = Published::read(&bytes).expect(
            "unknown Sound::Sample asset ID on a newer shipped theme must degrade per slot, not fail the whole theme",
        );
        assert_eq!(read.theme.sounds.notification, base.sounds.notification);
        assert_eq!(read.theme.sounds.typing, base.sounds.typing);
    }
}
