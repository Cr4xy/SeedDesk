use super::*;
use crate::appearance::theme::sounds::{Sound, Sounds};
use crate::appearance::theme::tests::mutate_published;
use serde_json::{json, Value};

fn definition() -> Value {
    json!({"kind":"synthesized", "rate":48000, "milliseconds":240,
        "waveform":"sine", "notes":[{"hertz":440.0,"start_ms":0.0,"duration_ms":240.0,"gain":1.0}],
        "envelope":{"kind":"raised_cosine"},"gain":0.2,"reverse":false,
        "synthesis":{"stereo":true}})
}
fn with_voice(voice: Value) -> Value {
    let mut value = definition();
    value["notes"][0]["voice"] = voice;
    value
}
fn sound(value: Value) -> Sound {
    serde_json::from_value(value).unwrap()
}
fn pcm(value: Value, seed: u64, pan: f64) -> Rendered {
    sound(value)
        .render_with(RenderOptions { seed, pan })
        .unwrap()
        .unwrap()
}
fn frames(rendered: &Rendered) -> &[[i16; 2]] {
    rendered.samples.as_chunks::<2>().0
}

#[test]
fn old_definitions_keep_the_same_mono_samples_and_write_no_extensions() {
    for event in super::super::Event::ALL {
        let sound = Sounds::original().get(event).clone();
        let written = serde_json::to_value(&sound).unwrap();
        assert!(written.get("synthesis").is_none());
        if let Some(notes) = written.get("notes").and_then(Value::as_array) {
            assert!(notes.iter().all(|note| note.get("voice").is_none()));
        }
        let Some(rendered) = sound.render().unwrap() else {
            continue;
        };
        assert_eq!(rendered.channels, 1);
        assert_eq!(
            rendered,
            sound
                .render_with(RenderOptions {
                    seed: u64::MAX,
                    pan: -1.0
                })
                .unwrap()
                .unwrap()
        );
        let Sound::Synthesized(synth) = sound else {
            panic!()
        };
        assert_eq!(
            rendered,
            synth.render(),
            "the original arithmetic is the compatibility oracle"
        );
    }
}

#[test]
fn published_extensions_travel_whole_and_unknown_timbres_keep_the_readers_event() {
    use crate::appearance::{theme::Published, Preferences};
    let mut published = Published::of(&Preferences::default());
    published.theme.sounds.notification = sound(with_voice(
        json!({"waveform":"pink_noise","filter":{"kind":"band_pass","hertz":1500.0,"resonance":1.0}}),
    ));
    assert_eq!(
        Published::read(&published.to_bytes().unwrap()).unwrap(),
        published
    );
    let read = mutate_published(&published, |newer| {
        newer["theme"]["sounds"]["notification"]["notes"][0]["voice"]["waveform"] =
            "future_timbre".into();
    })
    .unwrap();
    assert!(read.theme.sounds.notification.is_silent());
    assert_eq!(
        read.theme.sounds.countdown,
        published.theme.sounds.countdown
    );
}

#[test]
fn stereo_pan_and_reversal_preserve_channel_order() {
    let left = pcm(definition(), 1, -1.0);
    let right = pcm(definition(), 1, 1.0);
    assert_eq!(left.channels, 2);
    assert_eq!(left.samples.len(), 240 * 48 * 2);
    assert!(frames(&left).iter().all(|f| f[1] == 0));
    assert!(frames(&right).iter().all(|f| f[0] == 0));
    assert!(frames(&left)
        .iter()
        .zip(frames(&right))
        .all(|(l, r)| l[0] == r[1]));
    let mut reversed = definition();
    reversed["reverse"] = true.into();
    let reverse = pcm(reversed, 1, -1.0);
    assert_eq!(
        reverse.samples,
        frames(&left)
            .iter()
            .rev()
            .flatten()
            .copied()
            .collect::<Vec<_>>()
    );
    assert_eq!(pcm(with_voice(json!({"pan":1.0})), 1, 0.0), right);
}

#[test]
fn variation_and_poisson_crackles_are_seeded_and_bounded() {
    let mut value = definition();
    value["synthesis"]["variation"] = json!({"pitch_cents":18.0,"timing_ms":8.0,"gain":0.1});
    value["synthesis"]["crackle"] = json!({"start_ms":0.0,"duration_ms":240.0,
        "pops_per_second":100.0,"max_pops":24,"hertz":[300.0,4000.0],"decay_ms":[2.0,12.0],"gain":0.8,"pan_spread":0.7});
    assert_eq!(pcm(value.clone(), 42, 0.0), pcm(value.clone(), 42, 0.0));
    assert_ne!(pcm(value.clone(), 42, 0.0), pcm(value.clone(), 43, 0.0));
    for seed in [0, 1, 42, u64::MAX] {
        let rendered = pcm(value.clone(), seed, 0.5);
        assert!(rendered.samples.iter().any(|v| *v != 0));
        assert!(rendered
            .samples
            .iter()
            .all(|v| i32::from(*v).abs() <= (0.2 * f64::from(i16::MAX)).ceil() as i32));
    }
    // With the tonal layer silent, all activity is strictly inside the region.
    value["notes"][0]["gain"] = 0.0.into();
    value["synthesis"]["crackle"]["start_ms"] = 50.0.into();
    value["synthesis"]["crackle"]["duration_ms"] = 100.0.into();
    let rendered = pcm(value, 42, 0.0);
    assert!(rendered.samples[..50 * 48 * 2].iter().all(|v| *v == 0));
    assert!(rendered.samples[150 * 48 * 2..].iter().all(|v| *v == 0));
}

#[test]
fn noise_colours_have_progressively_less_high_frequency_energy() {
    let roughness = |waveform| {
        let mut noise = Noise::default();
        let mut random = Random(17);
        let samples = (0..48_000)
            .map(|_| noise.sample(waveform, 0.0, &mut random, 0))
            .collect::<Vec<_>>();
        let energy = samples.iter().map(|v| v * v).sum::<f64>();
        samples
            .windows(2)
            .map(|v| (v[1] - v[0]).powi(2))
            .sum::<f64>()
            / energy
    };
    let white = roughness(Waveform::WhiteNoise);
    let pink = roughness(Waveform::PinkNoise);
    let brown = roughness(Waveform::BrownNoise);
    assert!(
        white > pink * 2.0 && pink > brown * 2.0,
        "{white} {pink} {brown}"
    );
}

#[test]
fn filters_select_their_passbands_and_sweeps_change_the_sound() {
    let response = |kind, hertz: f64| {
        let mut state = FilterState::default();
        let filter = Filter {
            kind,
            hertz: 1000.0,
            end_hertz: None,
            resonance: 0.707,
        };
        (0..48_000)
            .map(|i| {
                let sample = state.sample(
                    (TAU * hertz * f64::from(i) / 48_000.0).sin(),
                    (PI * 1000.0 / 48_000.0).tan(),
                    filter,
                );
                if i > 1000 {
                    sample * sample
                } else {
                    0.0
                }
            })
            .sum::<f64>()
    };
    assert!(response(FilterKind::LowPass, 100.0) > response(FilterKind::LowPass, 6000.0) * 20.0);
    assert!(response(FilterKind::HighPass, 6000.0) > response(FilterKind::HighPass, 100.0) * 20.0);
    assert!(response(FilterKind::BandPass, 1000.0) > response(FilterKind::BandPass, 100.0) * 20.0);
    let mut fixed = definition();
    fixed["waveform"] = "white_noise".into();
    fixed["synthesis"]["filter"] = json!({"kind":"low_pass","hertz":5000.0,"resonance":1.5});
    let mut swept = fixed.clone();
    swept["synthesis"]["filter"]["end_hertz"] = 100.0.into();
    assert_ne!(pcm(fixed, 5, 0.0), pcm(swept, 5, 0.0));
}

#[test]
fn pitch_glide_vibrato_modulation_and_independent_layers_are_audible() {
    let plain = pcm(definition(), 5, 0.0);
    for voice in [
        json!({"glide_hertz":1760.0}),
        json!({"vibrato":{"hertz":7.0,"cents":60.0}}),
        json!({"modulation":{"kind":"fm","ratio":2.0,"index":3.0,"decay_ms":100.0}}),
        json!({"modulation":{"kind":"ring","hertz":70.0,"mix":0.8}}),
    ] {
        assert_ne!(plain, pcm(with_voice(voice), 5, 0.0));
    }
    let mut value = with_voice(json!({"pan":-1.0}));
    let mut other = value["notes"][0].clone();
    other["voice"] = json!({"pan":1.0,"waveform":"brown_noise","envelope":{"kind":"adsr","attack_ms":5.0,"decay_ms":40.0,"sustain":0.2,"release_ms":50.0}});
    value["notes"].as_array_mut().unwrap().push(other);
    let layered = pcm(value, 5, 0.0);
    assert!(frames(&layered).iter().any(|v| v[0] != v[1]));
    assert_eq!(
        envelope(
            Envelope::Adsr {
                attack_ms: 10.0,
                decay_ms: 20.0,
                sustain: 0.3,
                release_ms: 30.0
            },
            10.0,
            240.0
        ),
        1.0
    );
}

#[test]
fn invalid_extensions_and_nonfinite_values_are_refused() {
    let mut bad = Vec::new();
    for voice in [
        json!({"pan":1.01}),
        json!({"glide_hertz":8001.0}),
        json!({"vibrato":{"hertz":100.0,"cents":0.0}}),
        json!({"vibrato":{"hertz":1.0,"cents":101.0}}),
        json!({"modulation":{"kind":"fm","ratio":9.0,"index":2.0,"decay_ms":4.0}}),
        json!({"modulation":{"kind":"ring","hertz":20.0,"mix":2.0}}),
        json!({"envelope":{"kind":"adsr","attack_ms":120.0,"decay_ms":80.0,"sustain":0.5,"release_ms":80.0}}),
    ] {
        bad.push(sound(with_voice(voice)));
    }
    for filter in [
        json!({"kind":"low_pass","hertz":0.0,"resonance":1.0}),
        json!({"kind":"band_pass","hertz":1000.0,"end_hertz":12001.0,"resonance":1.0}),
        json!({"kind":"high_pass","hertz":1000.0,"resonance":8.1}),
    ] {
        let mut value = definition();
        value["synthesis"]["filter"] = filter;
        bad.push(sound(value));
    }
    let valid = json!({"start_ms":0.0,"duration_ms":240.0,"pops_per_second":20.0,"max_pops":20,"hertz":[200.0,800.0],"decay_ms":[2.0,10.0],"gain":0.8,"pan_spread":0.2});
    for (key, invalid) in [
        ("max_pops", json!(129)),
        ("max_pops", json!(0)),
        ("pops_per_second", json!(121.0)),
        ("duration_ms", json!(241.0)),
        ("hertz", json!([200.0, 100.0])),
        ("decay_ms", json!([1.0, 31.0])),
    ] {
        let mut value = definition();
        value["synthesis"]["crackle"] = valid.clone();
        value["synthesis"]["crackle"][key] = invalid;
        bad.push(sound(value));
    }
    for number in [f64::NAN, f64::INFINITY, f64::NEG_INFINITY] {
        let Sound::Synthesized(mut synth) = sound(definition()) else {
            panic!()
        };
        synth.notes[0].voice = Some(Voice {
            pan: number,
            ..Voice::default()
        });
        bad.push(Sound::Synthesized(synth));
        assert!(sound(definition())
            .render_with(RenderOptions {
                seed: 0,
                pan: number
            })
            .is_err());
    }
    for sound in bad {
        assert!(sound.render().is_err(), "{sound:?}");
    }
}

#[test]
fn largest_valid_mix_is_finite_bounded_and_wav_keeps_stereo_metadata() {
    let mut value = definition();
    value["milliseconds"] = 3000.into();
    value["gain"] = 0.5.into();
    value["notes"][0]["duration_ms"] = 3000.0.into();
    value["notes"][0]["voice"] = json!({"filter":{"kind":"low_pass","hertz":12000.0,"end_hertz":20.0,"resonance":8.0},
        "modulation":{"kind":"fm","ratio":8.0,"index":8.0,"decay_ms":3000.0},"vibrato":{"hertz":20.0,"cents":100.0}});
    value["notes"] = json!(vec![value["notes"][0].clone(); 16]);
    value["synthesis"]["crackle"] = json!({"start_ms":0.0,"duration_ms":3000.0,"pops_per_second":120.0,"max_pops":128,"hertz":[20.0,8000.0],"decay_ms":[30.0,30.0],"gain":1.0,"pan_spread":1.0});
    let rendered = pcm(value, 17, 0.0);
    assert_eq!(rendered.samples.len(), 288_000);
    assert!(rendered
        .samples
        .iter()
        .all(|v| i32::from(*v).abs() <= 16384));
    let mut wav = Vec::new();
    rendered.write_wav(&mut wav).unwrap();
    assert_eq!(&wav[22..24], &2_u16.to_le_bytes());
    assert_eq!(&wav[40..44], &576_000_u32.to_le_bytes());
    assert_eq!(wav.len(), 576_044);
}
