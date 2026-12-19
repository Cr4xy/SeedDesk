use super::*;

fn build(spec: &Spec, adjust: impl FnOnce(&mut Surroundings)) -> Program {
    let mut surroundings = Surroundings {
        base: Color::rgb(0x0b, 0x18, 0x27),
        day: 0.5,
        rain: false,
        still: false,
        on_battery: false,
    };
    adjust(&mut surroundings);
    program(spec, &surroundings).unwrap()
}

#[test]
fn every_background_writes_a_program_within_the_broker_s_bounds() {
    for definition in LIBRARY {
        let spec = example(definition.name).expect("every background has an example");
        validate(&spec).unwrap();
        assert!(
            slots(definition.parameters) <= OWN_SLOTS,
            "{}",
            definition.name
        );
        for rain in [false, true] {
            let program = build(&spec, |s| s.rain = rain);
            assert!(program.source.len() <= MAX_SOURCE_BYTES);
            assert!(program.source.contains("vec3 seeddesk_background(vec2 uv)"));
            assert!(!program.source.contains("${"), "{}", definition.name);
            assert!(!program.source.contains("void main"));
            assert!((MIN_STEP_MILLIS..=MAX_STEP_MILLIS).contains(&program.step_millis));
            assert_eq!(
                program.moves(),
                program.source.contains("time_seconds"),
                "{}",
                definition.name
            );
        }
    }
}

#[test]
fn reduce_motion_holds_every_background_still_and_battery_slows_its_steps() {
    for definition in LIBRARY {
        let spec = example(definition.name).unwrap();
        let moving = build(&spec, |s| s.rain = true);
        assert!(moving.moves(), "{} moves in its example", definition.name);
        let still = build(&spec, |s| {
            s.rain = true;
            s.still = true;
        });
        assert!(!still.moves());
        assert!(!still.source.contains("time_seconds"));
        assert_eq!(
            still.evaluate([0.3, 0.4], [1920.0, 1080.0], 0.0),
            still.evaluate([0.3, 0.4], [1920.0, 1080.0], 50.0)
        );
        let slow = build(&spec, |s| {
            s.rain = true;
            s.on_battery = true;
        });
        assert_eq!(slow.step_millis, moving.step_millis * BATTERY_SLOWDOWN);
    }
}

#[test]
fn the_desk_moves_only_while_it_rains_and_its_light_follows_the_hour() {
    let spec = example("desk_light").unwrap();
    assert!(!build(&spec, |_| {}).moves(), "a dry desk is drawn once");
    let morning = build(&spec, |s| s.day = 0.33);
    let evening = build(&spec, |s| s.day = 0.74);
    let size = [1920.0, 1080.0];
    // The window's light lies on the right in the morning and on the left
    // toward evening.
    let lit = |program: &Program, x: f32| program.ground([x, 0.5], size, 0.0)[0];
    assert!(lit(&morning, 0.75) > lit(&morning, 0.25));
    assert!(lit(&evening, 0.25) > lit(&evening, 0.75));
}

#[test]
fn the_shared_hash_is_whole_arithmetic_that_repeats_every_64_cells_across() {
    for y in [-3.0, 0.0, 7.0, 250.0] {
        for x in [-70.0, -1.0, 0.0, 5.0, 63.0, 300.0] {
            let value = hash([x, y]);
            assert!((0.0..1.0).contains(&value));
            assert_eq!(value, hash([x + 64.0, y]));
            assert_eq!(value * 257.0, (value * 257.0).round());
        }
    }
}

#[test]
fn a_background_draws_more_than_the_plain_desktop_and_its_ground_keeps_specks_out() {
    let size = [1920.0, 1080.0];
    for definition in LIBRARY {
        let spec = example(definition.name).unwrap();
        let program = build(&spec, |_| {});
        let mut differs = false;
        let mut specked = false;
        for y in 0..60 {
            for x in 0..100 {
                let uv = [(x as f32 + 0.5) / 100.0, (y as f32 + 0.5) / 60.0];
                let drawn = program.evaluate(uv, size, 20.0);
                let ground = program.ground(uv, size, 20.0);
                differs |= drawn
                    .iter()
                    .zip(program.base)
                    .any(|(shown, base)| (shown - base).abs() > 0.02);
                specked |= drawn != ground;
            }
        }
        assert!(differs, "{} draws something", definition.name);
        assert!(specked, "{} has specks", definition.name);
        assert_eq!(extremes(&spec, Color::rgb(0x0b, 0x18, 0x27)).len(), 2);
    }
}

#[test]
fn an_unknown_background_or_parameter_is_refused() {
    let mut spec = example("lava").unwrap();
    spec.name = "disco".into();
    assert!(validate(&spec).unwrap_err().contains("disco"));
    let mut spec = example("lava").unwrap();
    spec.parameters.insert("wobble".into(), Value::Number(1.0));
    assert!(validate(&spec).unwrap_err().contains("wobble"));
    let mut spec = example("lava").unwrap();
    spec.parameters.insert("speed".into(), Value::Number(9.0));
    assert!(validate(&spec).is_err());
}
