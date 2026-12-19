use super::*;
use crate::appearance::theme::{readability, Published, SHIPPED};
use crate::appearance::{Accent, Preferences};

fn layer(name: &str, values: &[(&str, f64)]) -> Layer {
    let mut layer = example(name).expect("the library has the effect");
    for (parameter, value) in values {
        layer
            .parameters
            .insert((*parameter).to_owned(), Value::Number(*value));
    }
    layer
}

fn compiled(layers: &[Layer], still: bool) -> Program {
    program(layers, still).unwrap().unwrap()
}

#[track_caller]
fn assert_theme_roundtrips(theme: &Theme) {
    assert_eq!(theme.validate(), Ok(()), "{}", theme.name);
    let written = serde_json::to_string_pretty(theme).unwrap();
    assert_eq!(Theme::parse(&written).as_ref(), Ok(theme));
}

fn every_example() -> Vec<Layer> {
    LIBRARY
        .iter()
        .map(|definition| example(definition.name).expect("every effect has an example"))
        .collect()
}

fn every_program_shape() -> Vec<Vec<Layer>> {
    let mut shapes: Vec<Vec<Layer>> = every_example().into_iter().map(|one| vec![one]).collect();
    shapes.push(
        gallery_theme("effect-layers")
            .and_then(|theme| theme.effect)
            .expect("the layered gallery theme has an effect"),
    );
    shapes.push(vec![layer("scanlines", &[("speed", 6.0)])]);
    shapes.push(vec![layer("grain", &[("speed", 2.0)])]);
    shapes.push(vec![
        example("aberration").unwrap(),
        layer("scanlines", &[("speed", 3.0)]),
        example("sweep").unwrap(),
    ]);
    shapes
}

#[test]
fn every_effect_writes_a_whole_program_the_broker_accepts() {
    for layers in every_program_shape() {
        for still in [false, true] {
            let Some(program) = program(&layers, still).expect("the layers are valid") else {
                continue;
            };
            let source = &program.source;
            assert!(!source.contains('$'), "a placeholder is left in {source}");
            assert!(source.len() <= MAX_SOURCE_BYTES);
            assert!(source.contains("vec4 seeddesk_effect(vec2 uv, vec4 composed) {"));
            // What the broker refuses in an effect's source.
            for refused in ["#version", "void main", "\0"] {
                assert!(!source.contains(refused), "{refused:?} in {source}");
            }
            assert!(!source.contains("//"), "comments stay in the templates");
        }
    }
}

#[test]
fn a_still_program_and_every_layer_that_holds_still_never_name_a_moving_uniform() {
    for layers in every_program_shape() {
        if let Some(still) = program(&layers, true).unwrap() {
            assert!(!still.moves(), "{}", still.source);
            for uniform in MOVING_UNIFORMS {
                assert!(!still.source.contains(uniform));
            }
        }
    }
    // Every example holds still, so every one of them is drawn once and
    // left alone until the screen under it changes.
    for one in every_example()
        .into_iter()
        .filter(|one| one.name != "sweep")
    {
        let drawn = compiled(std::slice::from_ref(&one), false);
        assert!(!drawn.moves(), "{} moves at its example's values", one.name);
    }
    let rolling = compiled(&[layer("scanlines", &[("speed", 6.0)])], false);
    assert!(rolling.moves());
    let sweep = compiled(&[layer("sweep", &[])], false);
    assert!(sweep.moves());
    // A sweep only moves, so Reduce motion leaves it out altogether.
    assert_eq!(program(&[layer("sweep", &[])], true), Ok(None));
    let kept = compiled(
        &[layer("scanlines", &[("speed", 6.0)]), layer("sweep", &[])],
        true,
    );
    assert_eq!(kept.layers.len(), 1);
    assert!(!kept.moves());
}

#[test]
fn parameters_are_packed_in_order_in_1024ths() {
    let layers = gallery_theme("effect-layers").unwrap().effect.unwrap();
    let program = compiled(&layers, false);
    // crt (curvature, glow), scanlines (strength, period, speed),
    // vignette (strength, radius, softness, colour), grain (strength, size,
    // speed).
    assert_eq!(
        program.parameters,
        [61, 82, 123, 3072, 0, 184, 563, 461, 0, 0, 0, 41, 1024, 0, 0, 0]
    );
    assert!(program
        .source
        .contains("vec3(theme_parameters[2].x, theme_parameters[2].y, theme_parameters[2].z)"));
    let colour = Layer {
        name: "sweep".into(),
        parameters: numbers(
            &[("strength", 0.1), ("width", 0.1), ("period", 10.0)],
            &[("colour", Color::rgb(255, 128, 0))],
        ),
    };
    assert_eq!(
        compiled(&[colour], false).parameters,
        [102, 102, 10240, 1024, 514, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0, 0]
    );
}

#[test]
fn a_theme_s_effect_is_refused_unless_every_layer_is_whole_and_within_its_bounds() {
    let refused = |layers: Vec<Layer>, says: &str| {
        let reason = validate(&layers).expect_err(says);
        assert!(reason.contains(says), "{reason:?} does not say {says:?}");
    };
    refused(Vec::new(), "write null");
    refused(
        vec![Layer {
            name: "plasma".into(),
            parameters: BTreeMap::new(),
        }],
        "\"plasma\", which SeedDesk does not have; it has scanlines, vignette, grain",
    );
    refused(
        vec![example("grain").unwrap(), example("grain").unwrap()],
        "names \"grain\" twice",
    );
    let mut unknown = example("vignette").unwrap();
    unknown.parameters.insert("hue".into(), Value::Number(0.5));
    refused(vec![unknown], "has no parameter \"hue\"");
    let mut missing = example("vignette").unwrap();
    missing.parameters.remove("softness");
    refused(vec![missing], "does not give softness");
    refused(
        vec![layer("vignette", &[("strength", 0.9)])],
        "strength is 0.9, outside 0 to 0.6",
    );
    refused(
        vec![layer("grain", &[("size", 2.5)])],
        "a whole number from 1 to 4",
    );
    let mut wrong = example("vignette").unwrap();
    wrong.parameters.insert("colour".into(), Value::Number(1.0));
    refused(vec![wrong], "colour should be a colour written #rrggbb");
    refused(
        vec![example("vignette").unwrap(), example("crt").unwrap()],
        "lists crt after vignette",
    );
    // Rolling lines faster than three a second are refused for every theme.
    let rolling = vec![layer("scanlines", &[("speed", 12.0), ("period", 3.0)])];
    refused(rolling.clone(), "change 4.0 times a second");
    assert!((fastest_change(&rolling) - 4.0).abs() < 1e-6);
    // Two layers with colours fill more than the broker's sixteen slots.
    refused(
        vec![
            example("crt").unwrap(),
            example("scanlines").unwrap(),
            example("vignette").unwrap(),
            example("sweep").unwrap(),
        ],
        "take 17 parameters",
    );
    for layers in every_program_shape() {
        assert_eq!(validate(&layers), Ok(()));
    }
}

#[test]
fn nothing_in_the_library_can_flash_more_than_three_times_a_second() {
    for definition in LIBRARY {
        let mut layer = example(definition.name).unwrap();
        for parameter in definition.parameters {
            if let Kind::Number { most, .. } = parameter.kind {
                if parameter.name == "speed" {
                    layer
                        .parameters
                        .insert(parameter.name.into(), Value::Number(most));
                }
            }
        }
        let layers = [layer];
        assert!(
            resolve(&layers, false, false).is_ok(),
            "{}",
            definition.name
        );
        if validate(&layers).is_ok() {
            assert!(fastest_change(&layers) <= MAX_CHANGES_PER_SECOND);
        }
    }
    let fastest = layer("sweep", &[("period", 4.0)]);
    let resolved = resolve(&[fastest], false, false).unwrap();
    assert!((LIBRARY[resolved[0].effect].changes_per_second)(&resolved[0].values) <= 0.25);
}

#[test]
fn grain_is_whole_number_arithmetic_every_renderer_computes_exactly() {
    // The same steps in integers: the single-precision noise matches them
    // wherever a display can stand, at any frame.
    let integer = |x: i64, y: i64, frame: i64| {
        let mut a = x % 1021;
        let mut b = y % 1019;
        let g = frame % 1013;
        let mut largest = 0;
        let mut step = |value: i64, modulus: i64| {
            largest = largest.max(value);
            value % modulus
        };
        a = step(a * a + b + 17, 1009);
        b = step(b * b + a + 29, 1013);
        let mut v = step(a * b + g * 7, 1021);
        v = step(v * v + a + b, 1019);
        v = step(v * v + g, 1009);
        (v, largest)
    };
    let mut largest = 0;
    for (x, y, frame) in (0..8192).step_by(7).flat_map(|x| {
        (0..8192)
            .step_by(331)
            .map(move |y| (x, y, (x * 13 + y) % 1013))
    }) {
        let (expected, reached) = integer(x, y, frame);
        largest = largest.max(reached);
        #[allow(clippy::cast_precision_loss)]
        let noise = grain::noise([x as f32, y as f32], frame as f32);
        #[allow(clippy::cast_precision_loss)]
        let expected = expected as f32 / 1008.0;
        assert_eq!(noise.to_bits(), expected.to_bits(), "{x}, {y}, {frame}");
    }
    assert!(largest < 1 << 20, "an intermediate reached {largest}");
    // The very largest each step can reach stays below 2^20 too.
    let steps: [i64; 5] = [
        1020 * 1020 + 1018 + 17,
        1018 * 1018 + 1008 + 29,
        1008 * 1012 + 1012 * 7,
        1020 * 1020 + 1008 + 1012,
        1018 * 1018 + 1012,
    ];
    assert!(steps.iter().all(|step| *step < 1 << 20), "{steps:?}");
}

#[test]
fn the_curved_glass_never_cuts_off_what_the_desktop_drew() {
    // Walk the screen's edge at the steepest curvature allowed: everything
    // it shows there lies on or beyond the edge of what was drawn, so the
    // whole drawing stands inside the glass.
    for step in 0..=1000 {
        let along = step as f32 / 1000.0;
        for edge in [[along, 0.0], [along, 1.0], [0.0, along], [1.0, along]] {
            let shown = crt::bulge(edge, 0.2);
            let outside = shown
                .iter()
                .any(|coordinate| *coordinate <= 1e-6 || *coordinate >= 1.0 - 1e-6);
            assert!(
                outside,
                "the edge at {edge:?} shows {shown:?}, inside the drawing"
            );
        }
    }
    for uv in [[0.25_f32, 0.75_f32], [0.5, 0.5], [0.9, 0.1]] {
        let shown = crt::bulge(uv, 0.0);
        assert!((shown[0] - uv[0]).abs() < 1e-6 && (shown[1] - uv[1]).abs() < 1e-6);
    }
}

#[test]
fn an_effect_at_nothing_leaves_the_screen_as_it_was() {
    let nothing = [
        layer("scanlines", &[("strength", 0.0)]),
        layer("vignette", &[("strength", 0.0)]),
        layer("grain", &[("strength", 0.0)]),
        layer("sweep", &[("strength", 0.0)]),
        layer("cathedral", &[("strength", 0.0)]),
    ];
    let uniforms = Uniforms {
        time_seconds: 3.25,
        output_size: [640.0, 480.0],
    };
    let colour = [0.2, 0.4, 0.6, 1.0];
    for one in nothing {
        let program = compiled(&[one], false);
        for uv in [[0.01, 0.01], [0.5, 0.5], [0.99, 0.3]] {
            let shown = program.evaluate(uv, colour, &uniforms, &|_| colour);
            for (shown, colour) in shown.iter().zip(colour) {
                assert!((shown - colour).abs() < 1e-6);
            }
        }
    }
    let flat = compiled(
        &[
            layer("aberration", &[("offset", 0.0)]),
            layer("crt", &[("curvature", 0.0), ("glow", 0.0)]),
        ],
        false,
    );
    let picture = |uv: [f32; 2]| [uv[0], uv[1], 0.5, 1.0];
    for uv in [[0.3_f32, 0.6_f32], [0.5, 0.5]] {
        let shown = flat.evaluate(uv, picture(uv), &uniforms, &picture);
        for (shown, drawn) in shown.iter().zip(picture(uv)) {
            assert!((shown - drawn).abs() < 1e-5);
        }
    }
}

/// A theme that lays an effect and takes a person's accent is held through
/// its effect under a lattice of chosen colours too: the accent derivation
/// measures without the effect.
#[test]
fn every_shipped_theme_stays_readable_through_its_effect() {
    for shipped in SHIPPED {
        let theme = Theme::parse(shipped.file).expect("every shipped theme parses");
        let mut chosen = vec![Accent::default()];
        if theme.effect.is_some() && !theme.keeps_own_accent {
            for red in [0, 128, 255] {
                for green in [0, 128, 255] {
                    for blue in [0, 128, 255] {
                        chosen.push(Accent::from_rgb([red, green, blue]));
                    }
                }
            }
        }
        for accent in chosen {
            let resolved = theme.clone().resolved(accent);
            let short = readability::shortfalls(&resolved, false);
            assert!(
                short.is_empty(),
                "{} under {accent:?}: {}",
                theme.name,
                short
                    .iter()
                    .map(ToString::to_string)
                    .collect::<Vec<_>>()
                    .join("; ")
            );
        }
    }
}

/// Original and Paper sit right at 4.51:1 vs 4.5:1, so any shading effect fails the checker; themes
/// using effects need headroom above each ratio.
/// Example effects stay gentle enough to keep 7:1 pairs at or above the required ratio.
#[test]
fn every_effect_s_example_keeps_text_with_room_to_spare_readable() {
    for base in ["original", "paper"] {
        let theme = crate::appearance::theme::named(base).unwrap();
        let colours = readability::colours(&theme);
        let colour = |path: &str| colours.get(path).copied();
        for one in every_example() {
            let reading = Reading::of(std::slice::from_ref(&one));
            let mut measured = 0;
            for pair in readability::pairs() {
                let (Some(needed), Some(ink), Some(ground)) =
                    (pair.need.ratio(), colour(pair.ink), colour(pair.ground))
                else {
                    continue;
                };
                let surface = ground.standing_on(pair.under.and_then(colour), theme.scheme);
                let drawn = ink.over(surface);
                if contrast_ratio(drawn, surface) < 7.0 {
                    continue;
                }
                measured += 1;
                let ratio = reading.worst_ratio(drawn, surface);
                assert!(
                    ratio + 1e-9 >= needed,
                    "{} on {base}: {} on {} reads {ratio:.2}:1 where it needs {needed}:1",
                    one.name,
                    pair.ink,
                    pair.ground
                );
            }
            assert!(measured > 20, "{base} has text with room to spare");
        }
    }
    let mut original = Theme::original();
    original.effect = Some(vec![example("scanlines").unwrap()]);
    assert!(!readability::shortfalls(&original, false).is_empty());
}

#[test]
fn the_checker_refuses_an_effect_that_drops_a_pair_below_what_it_needs() {
    let mut paper = crate::appearance::theme::named("paper").unwrap();
    paper.effect = Some(vec![layer(
        "vignette",
        &[("strength", 0.6), ("radius", 0.0), ("softness", 0.6)],
    )]);
    assert!(!readability::shortfalls(&paper, false).is_empty());
    let mut original = Theme::original();
    original.effect = Some(vec![layer("scanlines", &[("strength", 0.5)])]);
    assert!(!readability::shortfalls(&original, false).is_empty());
    original.effect = Some(vec![layer("grain", &[("strength", 0.15)])]);
    assert!(!readability::shortfalls(&original, false).is_empty());
    paper.effect = Some(vec![layer("crt", &[("glow", 0.3)])]);
    assert!(!readability::shortfalls(&paper, false).is_empty());
}

#[test]
fn the_checker_measures_a_pattern_at_its_worst_point() {
    // White on black reads 21:1. Scanlines a quarter deep leave the text on
    // a trough row three quarters as bright, beside a crest of the ground.
    let lines = Reading::of(&[layer("scanlines", &[("strength", 0.25), ("period", 2.0)])]);
    let expected = (luminance([191, 191, 191]) + 0.05) / 0.05;
    let measured = lines.worst_ratio([255, 255, 255], [0, 0, 0]);
    assert!(
        (measured - expected).abs() < 0.05,
        "{measured} for {expected}"
    );
    // A vignette shading the corners halfway to black leaves white text in
    // the very corner pixel half as bright.
    let corner = Reading::of(&[layer(
        "vignette",
        &[("strength", 0.5), ("radius", 0.0), ("softness", 0.5)],
    )]);
    let expected = (luminance([128, 128, 128]) + 0.05) / 0.05;
    let measured = corner.worst_ratio([255, 255, 255], [0, 0, 0]);
    assert!(
        (measured - expected).abs() < 0.3,
        "{measured} for {expected}"
    );
    // A sweep is measured as its band crosses each point.
    let sweep = Reading::of(&[layer("sweep", &[("strength", 0.25)])]);
    assert!(sweep.worst_ratio([0, 0, 0], [255, 255, 255]) < 21.0);
}

#[test]
fn original_and_paper_lay_no_effect_and_a_theme_s_effect_is_written_down_whole() {
    for shipped in SHIPPED {
        let theme = Theme::parse(shipped.file).unwrap();
        if ["original", "paper"].contains(&shipped.name) {
            assert_eq!(theme.effect, None, "{} lays an effect", theme.name);
            // Written down as no effect, last of the required fields; an
            // optional field such as `scenes` may follow it.
            assert!(
                shipped.file.contains("\n  \"effect\": null\n}")
                    || shipped.file.contains("\n  \"effect\": null,\n"),
                "{} writes no effect",
                shipped.name
            );
        } else if theme.effect.is_some() {
            assert_theme_roundtrips(&theme);
        }
    }
    for name in gallery_names() {
        let theme = gallery_theme(&name).expect("every gallery name makes a theme");
        assert_theme_roundtrips(&theme);
    }
    let mut theme = Theme::original();
    theme.effect = Some(vec![Layer {
        name: "plasma".into(),
        parameters: BTreeMap::new(),
    }]);
    let written = serde_json::to_string(&theme).unwrap();
    assert!(Theme::parse(&written).is_err());
}

#[test]
fn a_published_effect_is_drawn_whole_or_not_at_all() {
    let preferences = Preferences {
        theme: crate::appearance::theme::ThemeName::new("effect-layers").unwrap(),
        accent: Accent::default(),
        ..Preferences::default()
    };
    let mut published = Published {
        accent: preferences.accent,
        theme: gallery_theme("effect-layers").unwrap(),
    };
    let read = Published::read(&published.to_bytes().unwrap()).unwrap();
    assert_eq!(read.theme.effect, published.theme.effect);
    // An effect a newer SeedDesk added is left out, and the rest of the
    // theme is still drawn.
    published.theme.effect = None;
    let mut bytes: serde_json::Value =
        serde_json::from_slice(&published.to_bytes().unwrap()).unwrap();
    bytes["theme"]["effect"] = serde_json::json!([
        {"name": "scanlines", "parameters": {"strength": 0.1, "period": 3.0, "speed": 0.0}},
        {"name": "plasma", "parameters": {}}
    ]);
    let read = Published::read(&serde_json::to_vec(&bytes).unwrap()).unwrap();
    assert_eq!(read.theme.effect, None);
    assert_eq!(read.theme.palette, published.theme.palette);
    // A document from before effects existed keeps this build's own.
    bytes["theme"].as_object_mut().unwrap().remove("effect");
    let read = Published::read(&serde_json::to_vec(&bytes).unwrap()).unwrap();
    assert_eq!(read.theme.effect, None);
}

#[test]
fn screen_effects_are_on_by_default_and_only_off_is_written() {
    let plain = serde_json::to_string(&Preferences::default()).unwrap();
    assert!(!plain.contains("screen_effects"));
    let read: Preferences = serde_json::from_str(&plain).unwrap();
    assert!(read.screen_effects);
    let off = Preferences {
        screen_effects: false,
        ..Preferences::default()
    };
    let written = serde_json::to_string(&off).unwrap();
    assert!(written.contains("\"screen_effects\":false"));
    assert_eq!(serde_json::from_str::<Preferences>(&written).unwrap(), off);
}
