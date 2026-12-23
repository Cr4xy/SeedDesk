use super::*;
use crate::appearance::theme::sounds::ThemeStream;

const WAVEFORMS: [SynthWaveform; 5] = [
    SynthWaveform::Sine,
    SynthWaveform::Triangle,
    SynthWaveform::Saw,
    SynthWaveform::DampedHarmonic,
    SynthWaveform::FilteredNoiseBurst,
];

fn voice(waveform: SynthWaveform) -> SynthVoice {
    SynthVoice {
        waveform,
        frequency_hz: 440.0,
        duration_ms: 200.0,
        gain: 0.4,
        attack_ms: 5.0,
        decay_ms: 50.0,
        brightness: 0.5,
        pan: 0.0,
    }
}

fn channel(samples: &[f32], index: usize) -> Vec<f32> {
    samples.iter().skip(index).step_by(2).copied().collect()
}

fn peak(samples: &[f32]) -> f32 {
    samples.iter().fold(0.0_f32, |peak, v| peak.max(v.abs()))
}

fn rms(samples: &[f32]) -> f64 {
    let sum: f64 = samples.iter().map(|v| f64::from(*v).powi(2)).sum();
    (sum / samples.len().max(1) as f64).sqrt()
}

/// How much of the signal is in its fastest changes: a brighter sound has
/// more energy in its sample-to-sample differences relative to its level.
fn brightness_of(samples: &[f32]) -> f64 {
    let differences: Vec<f32> = samples.windows(2).map(|w| w[1] - w[0]).collect();
    rms(&differences) / rms(samples)
}

#[test]
fn every_waveform_sounds_finite_bounded_stereo_of_the_voice_duration() {
    for waveform in WAVEFORMS {
        let samples = render_synth_voice(voice(waveform), 7);
        // 200 ms at 48 kHz, two channels.
        assert_eq!(samples.len(), 9_600 * 2, "{waveform:?}");
        assert!(samples.iter().all(|v| v.is_finite()), "{waveform:?}");
        assert!(
            samples.iter().all(|v| (-1.0..=1.0).contains(v)),
            "{waveform:?}"
        );
        assert!(peak(&samples) > 0.05, "{waveform:?} is silent");
        assert!(rms(&samples) > 0.005, "{waveform:?} is nearly silent");
    }
}

#[test]
fn rendering_is_deterministic_for_a_seed() {
    for waveform in WAVEFORMS {
        assert_eq!(
            render_synth_voice(voice(waveform), 11),
            render_synth_voice(voice(waveform), 11),
            "{waveform:?}"
        );
    }
}

#[test]
fn pan_places_the_voice_with_constant_power() {
    for waveform in WAVEFORMS {
        let left = render_synth_voice(
            SynthVoice {
                pan: -1.0,
                ..voice(waveform)
            },
            3,
        );
        assert!(
            channel(&left, 1).iter().all(|v| v.abs() < 1e-6),
            "{waveform:?}"
        );
        assert!(peak(&channel(&left, 0)) > 0.05, "{waveform:?}");

        let right = render_synth_voice(
            SynthVoice {
                pan: 1.0,
                ..voice(waveform)
            },
            3,
        );
        assert!(
            channel(&right, 0).iter().all(|v| v.abs() < 1e-6),
            "{waveform:?}"
        );
        assert!(peak(&channel(&right, 1)) > 0.05, "{waveform:?}");

        let centre = render_synth_voice(voice(waveform), 3);
        let (l, r) = (rms(&channel(&centre, 0)), rms(&channel(&centre, 1)));
        assert!((l - r).abs() < 1e-6, "{waveform:?} {l} {r}");
        // Equal power: each side of the centre carries 1/sqrt(2) of the
        // amplitude a hard-panned voice puts on one side.
        let hard = rms(&channel(&left, 0));
        assert!(
            (l / hard - std::f64::consts::FRAC_1_SQRT_2).abs() < 0.01,
            "{waveform:?}"
        );
    }
}

#[test]
fn brightness_makes_the_tone_brighter() {
    // A triangle's harmonics are faint by nature (1/n²), so brightness
    // changes it least.
    for (waveform, at_least) in [
        (SynthWaveform::Triangle, 1.05),
        (SynthWaveform::Saw, 1.3),
        (SynthWaveform::DampedHarmonic, 1.3),
        (SynthWaveform::FilteredNoiseBurst, 1.3),
    ] {
        let at = |brightness: f32| {
            let samples = render_synth_voice(
                SynthVoice {
                    frequency_hz: 220.0,
                    brightness,
                    ..voice(waveform)
                },
                5,
            );
            brightness_of(&channel(&samples, 0))
        };
        let (dull, bright) = (at(0.0), at(1.0));
        assert!(
            bright > dull * at_least,
            "{waveform:?}: dull {dull} bright {bright}"
        );
    }
}

#[test]
fn a_high_saw_stays_within_the_band_limit() {
    // At 16 kHz only the fundamental fits below the band limit, so the saw
    // is a clean tone: no folded-back partials making it rough.
    let high = render_synth_voice(
        SynthVoice {
            frequency_hz: 16_000.0,
            brightness: 1.0,
            ..voice(SynthWaveform::Saw)
        },
        1,
    );
    let sine = render_synth_voice(
        SynthVoice {
            frequency_hz: 16_000.0,
            brightness: 1.0,
            ..voice(SynthWaveform::Sine)
        },
        1,
    );
    let scale = rms(&high) / rms(&sine);
    for (saw, sine) in high.iter().zip(&sine) {
        assert!((f64::from(*saw) - f64::from(*sine) * scale).abs() < 1e-3);
    }
}

#[test]
fn a_voice_with_no_attack_or_decay_still_starts_and_ends_without_a_click() {
    for waveform in WAVEFORMS {
        let samples = render_synth_voice(
            SynthVoice {
                attack_ms: 0.0,
                decay_ms: 0.0,
                gain: *SYNTH_GAIN.end(),
                ..voice(waveform)
            },
            9,
        );
        let left = channel(&samples, 0);
        let loudest = peak(&left);
        assert!(left[0].abs() < 1e-6, "{waveform:?} starts at {}", left[0]);
        assert!(left[left.len() - 1].abs() < loudest * 0.05, "{waveform:?}");
        // The first and last 0.25 ms are still rising and falling.
        for edge in left[..12].iter().chain(&left[left.len() - 12..]) {
            assert!(edge.abs() < loudest * 0.5, "{waveform:?} jumps to {edge}");
        }
    }
}

#[test]
fn numbers_out_of_range_are_clamped_and_unfinite_ones_refused() {
    let wild = SynthVoice {
        waveform: SynthWaveform::Saw,
        frequency_hz: 1.0e9,
        duration_ms: 1.0e9,
        gain: 50.0,
        attack_ms: 1.0e12,
        decay_ms: -4.0,
        brightness: 9.0,
        pan: -7.0,
    }
    .bounded()
    .unwrap();
    assert_eq!(wild.frequency_hz, *SYNTH_FREQUENCY_HZ.end());
    assert_eq!(wild.duration_ms, *SYNTH_DURATION_MS.end());
    assert_eq!(wild.gain, *SYNTH_GAIN.end());
    assert_eq!(wild.attack_ms, wild.duration_ms);
    assert_eq!(wild.decay_ms, 0.0);
    assert_eq!(wild.brightness, 1.0);
    assert_eq!(wild.pan, -1.0);
    let low = SynthVoice {
        frequency_hz: -3.0,
        duration_ms: 0.0,
        gain: -1.0,
        ..voice(SynthWaveform::Sine)
    }
    .bounded()
    .unwrap();
    assert_eq!(low.frequency_hz, *SYNTH_FREQUENCY_HZ.start());
    assert_eq!(low.duration_ms, *SYNTH_DURATION_MS.start());
    assert_eq!(low.gain, 0.0);

    for broken in [
        SynthVoice {
            frequency_hz: f32::NAN,
            ..voice(SynthWaveform::Sine)
        },
        SynthVoice {
            gain: f32::INFINITY,
            ..voice(SynthWaveform::Saw)
        },
        SynthVoice {
            pan: f32::NEG_INFINITY,
            ..voice(SynthWaveform::FilteredNoiseBurst)
        },
    ] {
        assert_eq!(broken.bounded(), None);
        assert!(render_synth_voice(broken, 1).is_empty());
        assert!(!SynthMixer::new(1).play(broken));
    }

    // The widest voice still renders at most the longest event sound.
    let samples = render_synth_voice(wild, 2);
    assert_eq!(samples.len(), 144_000 * 2);
    assert!(samples.iter().all(|v| v.is_finite() && v.abs() <= 1.0));
}

#[test]
fn sixteen_full_gain_voices_are_limited_within_full_scale() {
    let mut mixer = SynthMixer::new(4);
    for index in 0..MAX_SYNTH_VOICES_AT_ONCE {
        assert!(mixer.play(SynthVoice {
            waveform: WAVEFORMS[index % WAVEFORMS.len()],
            frequency_hz: 110.0,
            duration_ms: 400.0,
            gain: *SYNTH_GAIN.end(),
            attack_ms: 0.0,
            decay_ms: 0.0,
            brightness: 1.0,
            pan: 0.0,
        }));
    }
    let mut out = vec![0.0; 48_000];
    mixer.fill(&mut out);
    assert!(out.iter().all(|v| v.is_finite()));
    let loudest = peak(&out);
    assert!(loudest < 1.0, "{loudest}");
    assert!(
        loudest > 0.3,
        "the limiter swells rather than mutes: {loudest}"
    );
    // Sample-to-sample steps stay far from a full-scale slam.
    let jump = out
        .windows(4)
        .map(|w| (w[2] - w[0]).abs().max((w[3] - w[1]).abs()))
        .fold(0.0_f32, f32::max);
    assert!(jump < 0.5, "{jump}");
}

#[test]
fn a_seventeenth_voice_replaces_one_and_a_silent_one_is_refused() {
    let mut mixer = SynthMixer::new(8);
    for _ in 0..MAX_SYNTH_VOICES_AT_ONCE {
        assert!(mixer.play(voice(SynthWaveform::Sine)));
    }
    assert!(mixer.play(voice(SynthWaveform::Saw)));
    assert_eq!(mixer.voices(), MAX_SYNTH_VOICES_AT_ONCE);
    assert!(!mixer.play(SynthVoice {
        gain: 0.0,
        ..voice(SynthWaveform::Sine)
    }));
}

/// Fills `frames` stereo frames of the mixer's output.
fn run(mixer: &mut SynthMixer, frames: usize) -> Vec<f32> {
    let mut out = vec![0.0; frames * 2];
    mixer.fill(&mut out);
    out
}

#[test]
fn a_chord_started_on_a_full_mixer_keeps_every_note_and_takes_dying_tails() {
    let long = SynthVoice {
        duration_ms: 1_000.0,
        decay_ms: 1_000.0,
        ..voice(SynthWaveform::Sine)
    };
    let mut mixer = SynthMixer::new(6);
    for _ in 0..MAX_SYNTH_VOICES_AT_ONCE {
        assert!(mixer.play(long));
    }
    // 300 ms in, every old voice is part way through its fade out.
    run(&mut mixer, 14_400);
    // A chord of four arrives between two fills, as the worker hands over
    // a burst: each new note starts at its first frame, silent so far.
    for _ in 0..4 {
        assert!(mixer.play(long));
    }
    assert_eq!(mixer.voices(), MAX_SYNTH_VOICES_AT_ONCE);
    let fresh = mixer.playing.iter().filter(|p| p.frame == 0).count();
    assert_eq!(fresh, 4, "every note of the chord is kept");
}

#[test]
fn a_voice_still_sounding_outlasts_one_in_its_fade_out() {
    let held = SynthVoice {
        duration_ms: 1_000.0,
        decay_ms: 50.0,
        ..voice(SynthWaveform::Triangle)
    };
    let short = SynthVoice {
        duration_ms: 100.0,
        decay_ms: 50.0,
        ..voice(SynthWaveform::Triangle)
    };
    let mut mixer = SynthMixer::new(12);
    for index in 0..MAX_SYNTH_VOICES_AT_ONCE {
        assert!(mixer.play(if index == 7 { short } else { held }));
    }
    let short_order = mixer.playing[7].order;
    // 80 ms in, the short voice is fading; the others sound in full.
    run(&mut mixer, 3_840);
    assert!(mixer.play(held));
    assert!(mixer.playing.iter().all(|p| p.order != short_order));
    assert_eq!(
        mixer.playing.iter().filter(|p| p.frame == 0).count(),
        1,
        "only the fading voice made room"
    );
}

#[test]
fn replacing_a_voice_fades_what_it_left_rather_than_cutting_it() {
    // Quiet enough that the limiter never acts, so each step is the voices'.
    let quiet = SynthVoice {
        frequency_hz: 50.0,
        duration_ms: 1_000.0,
        gain: 0.03,
        attack_ms: 0.0,
        decay_ms: 0.0,
        ..voice(SynthWaveform::Sine)
    };
    let mut mixer = SynthMixer::new(14);
    for _ in 0..MAX_SYNTH_VOICES_AT_ONCE {
        assert!(mixer.play(quiet));
    }
    // 105 ms of 50 Hz: every voice is at the crest of its sine.
    let before = run(&mut mixer, 5_040);
    let crest = before[before.len() - 2];
    assert!(crest > 0.3, "{crest}");
    assert!(mixer.play(quiet), "the oldest of equals is replaced");
    let after = run(&mut mixer, 2);
    // A cut would drop by the replaced voice's share, about 0.021.
    assert!((after[0] - crest).abs() < 0.004, "{crest} -> {}", after[0]);
    // What it left dies away within a few milliseconds.
    run(&mut mixer, 480);
    assert_eq!(mixer.remainder, [0.0; 2]);
}

#[test]
fn a_struck_body_lets_its_faintest_harmonics_fall_to_zero() {
    let mut mixer = SynthMixer::new(3);
    assert!(mixer.play(SynthVoice {
        frequency_hz: 20.0,
        duration_ms: 3_000.0,
        brightness: 0.0,
        ..voice(SynthWaveform::DampedHarmonic)
    }));
    run(&mut mixer, 120_000);
    let weights = &mixer.playing[0].tone.weights;
    assert!(weights
        .iter()
        .all(|w| *w == 0.0 || w.abs() >= SILENT_PARTIAL));
    assert!(weights.iter().all(|w| !w.is_subnormal()));
    assert!(weights.contains(&0.0), "the highest have died");
}

#[test]
fn the_mixer_goes_idle_once_its_voices_end_and_clear_silences_at_once() {
    let mut mixer = SynthMixer::new(2);
    assert!(mixer.idle());
    assert!(mixer.play(voice(SynthWaveform::DampedHarmonic)));
    assert!(!mixer.idle());
    let mut out = vec![0.0; 9_600 * 2];
    mixer.fill(&mut out);
    assert_eq!(mixer.voices(), 0);
    assert!(mixer.idle());

    assert!(mixer.play(voice(SynthWaveform::Saw)));
    mixer.clear();
    assert!(mixer.idle());
    let mut out = vec![1.0; 64];
    mixer.fill(&mut out);
    assert!(out.iter().all(|v| *v == 0.0));
}

#[test]
fn the_theme_stream_sounds_voices_over_its_bed_and_then_rests() {
    let mut stream = ThemeStream::new(1);
    assert!(stream.idle());
    let mut quiet = vec![0_i16; 256];
    stream.fill(&mut quiet);
    assert!(quiet.iter().all(|v| *v == 0));

    assert!(stream.play_synth(voice(SynthWaveform::Triangle)));
    assert!(!stream.idle());
    let mut out = vec![0_i16; 9_600 * 2];
    stream.fill(&mut out);
    assert!(out.iter().any(|v| v.unsigned_abs() > 1_000));
    assert!(stream.idle());

    assert!(stream.play_synth(voice(SynthWaveform::FilteredNoiseBurst)));
    stream.clear_synth();
    assert!(stream.idle());
    assert!(stream.play_synth(voice(SynthWaveform::Sine)));
    stream.silence();
    assert!(stream.idle());
    let mut out = vec![0_i16; 256];
    stream.fill(&mut out);
    assert!(out.iter().all(|v| *v == 0));
}
