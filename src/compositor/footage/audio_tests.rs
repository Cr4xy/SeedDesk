use super::*;
use seeddesk_ui::appearance::theme::{self, sounds::Synthesis};

const SECOND: i64 = 1_000_000_000;
/// The wall clock at the first recorded frame.
const ORIGIN: Duration = Duration::from_secs(1_000);
const RATE: usize = STREAM_RATE as usize;

/// A recorded sound file, read back.
pub(in crate::compositor) struct Heard(pub(in crate::compositor) Vec<[i16; 2]>);

impl Heard {
    #[track_caller]
    pub(in crate::compositor) fn read(directory: &Path) -> Self {
        let bytes = std::fs::read(directory.join(AUDIO_FILE)).unwrap();
        let samples = bytes[44..]
            .as_chunks::<4>()
            .0
            .iter()
            .map(|[a, b, c, d]| [i16::from_le_bytes([*a, *b]), i16::from_le_bytes([*c, *d])])
            .collect::<Vec<_>>();
        assert_eq!(bytes[..44], header(samples.len() as u64));
        Self(samples)
    }

    /// The frames from `from` to `to`, in seconds.
    fn within(&self, from: f64, to: f64) -> &[[i16; 2]] {
        let frame = |seconds: f64| (seconds * RATE as f64).round() as usize;
        &self.0[frame(from)..frame(to).min(self.0.len())]
    }

    pub(in crate::compositor) fn silent(&self, from: f64, to: f64) -> bool {
        self.within(from, to).iter().all(|frame| *frame == [0, 0])
    }

    /// The equal-tempered note, by its MIDI number, that sounds loudest
    /// between two instants.
    pub(in crate::compositor) fn note(&self, from: f64, to: f64) -> u8 {
        let heard = self.within(from, to);
        let power = |note: u8| {
            let step = std::f64::consts::TAU * 440.0 * 2_f64.powf((f64::from(note) - 69.0) / 12.0)
                / f64::from(STREAM_RATE);
            let (sine, cosine) =
                heard
                    .iter()
                    .enumerate()
                    .fold((0.0, 0.0), |(sine, cosine), (index, frame)| {
                        // A Hann window keeps a strong note from spilling
                        // into its neighbours.
                        let window = 0.5
                            - 0.5
                                * (std::f64::consts::TAU * index as f64 / heard.len() as f64).cos();
                        let (s, c) = (step * index as f64).sin_cos();
                        let value = (f64::from(frame[0]) + f64::from(frame[1])) * window;
                        (sine + value * s, cosine + value * c)
                    });
            sine * sine + cosine * cosine
        };
        (36..=96)
            .max_by(|one, other| power(*one).total_cmp(&power(*other)))
            .unwrap()
    }
}

/// A journal as the generation writes it: each entry at its nanosecond from
/// the first recorded frame.
fn journal(entries: &[(i64, serde_json::Value)]) -> String {
    entries
        .iter()
        .map(|(at, entry)| {
            let mut line = entry.clone();
            line["wall_nanos"] = (ORIGIN.as_nanos() as u64).checked_add_signed(*at).into();
            format!("{line}\n")
        })
        .collect()
}

fn event(sound: &Sound, pan: f64) -> serde_json::Value {
    serde_json::json!({
        "kind": "event", "event": "demo", "theme": "original",
        "sound": sound, "seed": 7, "pan": pan,
    })
}

/// Original's 440 Hz note alone, at `rate`.
fn note(rate: u32, stereo: bool) -> Sound {
    let Sound::Synthesized(mut synth) = theme::sounds::Sounds::original().resumed else {
        panic!("Original's media key is synthesized")
    };
    synth.rate = rate;
    synth.notes.truncate(1);
    synth.synthesis = stereo.then(|| {
        Box::new(Synthesis {
            stereo: true,
            ..Synthesis::default()
        })
    });
    Sound::Synthesized(synth)
}

#[track_caller]
fn heard(entries: &[(i64, serde_json::Value)], frames: u64, refresh_mhz: u64) -> Heard {
    let directory = tempfile::tempdir().unwrap();
    let audio = Soundtrack::read(&journal(entries), ORIGIN)
        .unwrap()
        .write(Some(directory.path()), frames, refresh_mhz)
        .unwrap();
    let heard = Heard::read(directory.path());
    assert_eq!(audio.samples, heard.0.len() as u64);
    assert_eq!(
        audio.sha256,
        super::super::player::hex(&Sha256::digest(
            std::fs::read(directory.path().join(AUDIO_FILE)).unwrap()
        ))
    );
    heard
}

#[test]
fn a_recording_without_sounds_is_silence_as_long_as_its_video() {
    for (frames, refresh_mhz, samples) in [
        (90, 30_000, 144_000),
        (1, 60_000, 800),
        (1, 144_000, 333),
        (2, 144_000, 667),
        // A day and an hour at a rate no whole sample fits.
        (5_394_600, 59_940, 4_320_000_000),
    ] {
        assert_eq!(length(frames, refresh_mhz), samples, "{frames} frames");
    }
    let silence = heard(&[], 90, 30_000);
    assert_eq!(silence.0.len(), 144_000);
    assert!(silence.silent(0.0, 3.0));
}

#[test]
fn every_sound_begins_at_its_instant_where_and_as_high_as_it_was_played() {
    let sounds = heard(
        &[
            // Over before the first frame, as a person starting to watch
            // there would have it.
            (-SECOND / 10, event(&note(48_000, false), 0.0)),
            (SECOND / 2, event(&note(48_000, true), -0.8)),
            (SECOND, event(&note(48_000, true), 0.8)),
            (3 * SECOND / 2, event(&note(44_100, false), 0.0)),
        ],
        60,
        30_000,
    );
    assert!(sounds.silent(0.0, 0.5));
    for (begins, louder) in [(0.5, Some(0)), (1.0, Some(1)), (1.5, None)] {
        assert!(!sounds.silent(begins, begins + 0.01));
        // The note lasts 179 ms.
        assert!(sounds.silent(begins + 0.185, begins + 0.5));
        assert_eq!(sounds.note(begins, begins + 0.179), 69);
        let energy = |side: usize| {
            sounds
                .within(begins, begins + 0.179)
                .iter()
                .map(|frame| f64::from(frame[side]).powi(2))
                .sum::<f64>()
        };
        match louder {
            Some(side) => assert!(energy(side) > 5.0 * energy(1 - side)),
            None => assert!((energy(0) - energy(1)).abs() < f64::EPSILON),
        }
    }
}

#[test]
fn no_more_sounds_are_heard_at_once_than_the_desktop_plays() {
    let at_once = |count: usize| {
        heard(
            &vec![(0, event(&note(48_000, false), 0.0)); count],
            30,
            30_000,
        )
        .0
    };
    let most = at_once(MAX_EVENT_SOUNDS_AT_ONCE);
    assert_ne!(at_once(MAX_EVENT_SOUNDS_AT_ONCE - 1), most);
    assert_eq!(at_once(MAX_EVENT_SOUNDS_AT_ONCE + 1), most);
}

#[test]
fn the_background_bed_plays_on_from_before_the_first_frame_until_it_is_cut() {
    let soundboard = theme::named("soundboard").unwrap().sounds;
    let bed = |ambient: Option<&Ambient>, level: f64| {
        serde_json::json!({
            "kind": "bed", "ambient": ambient, "level": level, "immediate": ambient.is_none(),
        })
    };
    let ambient = soundboard.ambient.as_deref();
    let loudness = |heard: &Heard, from: f64, to: f64| {
        heard
            .within(from, to)
            .iter()
            .map(|frame| f64::from(frame[0]).powi(2))
            .sum::<f64>()
    };
    let playing = heard(
        &[
            (-4 * SECOND, bed(ambient, 1.0)),
            (2 * SECOND, bed(None, 0.0)),
        ],
        90,
        30_000,
    );
    assert!(!playing.silent(0.0, 0.1));
    assert!(playing.silent(2.0, 3.0));
    // One that begins with the video fades in.
    let beginning = heard(&[(0, bed(ambient, 1.0))], 90, 30_000);
    assert!(loudness(&beginning, 0.0, 0.5) * 4.0 < loudness(&beginning, 2.5, 3.0));
    // A key struck over silence is heard from its own sample on.
    let key = serde_json::json!({
        "kind": "keystroke", "event": "typing_enter", "theme": "soundboard",
        "sound": soundboard.typing.as_ref().unwrap().get(theme::sounds::Keystroke::Enter),
    });
    let typed = heard(&[(SECOND, key)], 90, 30_000);
    assert!(typed.silent(0.0, 1.0));
    assert!(!typed.silent(1.0, 1.01));
    assert!(typed.silent(1.2, 3.0));
}

#[test]
fn footage_mixes_verified_bundle_sample_events_and_keystrokes_and_silences_missing_samples() {
    use seeddesk_ui::appearance::theme::bundle::{
        BundleAsset, BundleAssetKind, BundleFonts, ThemeBundleSpec, BUNDLE_SCHEMA,
    };
    use seeddesk_ui::appearance::theme::{bundle_assets, repository, sounds::Sound, Theme};
    use std::sync::Arc;

    let home = tempfile::tempdir().unwrap();
    let commit = "0123456789abcdef0123456789abcdef01234567";
    let samples: Vec<i16> = (0..4_800)
        .map(|i| (((i as f64 / 48_000.0) * 660.0 * std::f64::consts::TAU).sin() * 20_000.0) as i16)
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
    let bundle_root = repository::bundle_dir(home.path(), "demo", "footagebell", commit);
    std::fs::create_dir_all(bundle_root.join("assets")).unwrap();
    seeddesk_atomic_file::write(bundle_root.join("assets/chime.wav"), &wav).unwrap();

    let reference = repository::reference("demo", "footagebell").unwrap();
    let sample_sound = Sound::Sample {
        asset: "chime".into(),
        gain: 0.3,
        variation: None,
        stereo: false,
    };
    let mut theme = Theme::original();
    theme.name = reference.clone();
    theme.label = "FootageBell".into();
    theme.sounds.notification = sample_sound.clone();
    theme.bundle = Some(ThemeBundleSpec {
        bundle_schema: BUNDLE_SCHEMA,
        assets: vec![BundleAsset {
            id: "chime".into(),
            kind: BundleAssetKind::Audio,
            path: "assets/chime.wav".into(),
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
        theme: Arc::new(theme),
    });
    repository::adopt_available(Arc::new(next));
    repository::adopt_bundle_home(Some(home.path().to_path_buf()));

    let event = serde_json::json!({
        "kind": "event",
        "event": "notification",
        "theme": reference,
        "sound": sample_sound,
        "seed": 0,
        "pan": 0.0,
    });
    let key = serde_json::json!({
        "kind": "keystroke",
        "event": "typing_ordinary",
        "theme": reference,
        "sound": sample_sound,
    });
    let mix = heard(&[(SECOND / 2, event), (SECOND, key)], 60, 30_000);
    assert!(mix.silent(0.0, 0.45));
    assert!(!mix.silent(0.5, 0.55));
    assert!(!mix.silent(1.0, 1.05));

    // Missing/unknown theme falls back cleanly to silence without failing footage rendering.
    let missing_event = serde_json::json!({
        "kind": "event",
        "event": "notification",
        "theme": "repository:demo:missing",
        "sound": sample_sound,
        "seed": 0,
        "pan": 0.0,
    });
    let silent = heard(&[(SECOND / 2, missing_event)], 60, 30_000);
    assert!(silent.silent(0.0, 2.0));

    repository::adopt_bundle_home(previous_home);
    repository::adopt_available(previous_available);
}
