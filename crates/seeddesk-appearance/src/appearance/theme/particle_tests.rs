//! A theme's particles as its file writes them: optional, bounded, and read
//! gracefully where a newer SeedDesk wrote more than this build draws.
use super::particles::particle_sprites::test_fixtures::{
    faceted_leaded_diamond, svg_chevron_emblem,
};
use super::particles::{
    Birthplace, CustomSprite, Emitter, Event, Particles, Riding, Sprite, SpriteShape, SpriteTone,
    Toward, MAX_CUSTOM_SPRITES, MAX_FLUTTER_HZ, MAX_THEME_CUSTOM_SPRITE_VERTICES,
};
use super::*;
use std::collections::BTreeMap;

fn emitter() -> serde_json::Value {
    serde_json::json!({
        "sprite": "confetti",
        "from": { "line": [[0, 0], [1, 0]] },
        "burst": 30,
        "life_ms": [800, 1200],
        "speed": [100, 300],
        "direction": -90,
        "spread": 90,
        "size": [10, 8],
        "flutter_hz": 1.2,
        "colours": ["#e2703a", "#f2c14e"],
        "pick": true
    })
}

#[test]
fn every_shipped_theme_but_original_sends_particles_flying() {
    for shipped in SHIPPED {
        let theme = named(shipped.name).expect("shipped");
        if shipped.name == ORIGINAL_NAME {
            assert!(theme.particles.is_empty());
            assert!(!shipped.file.contains("\"particles\""));
        } else {
            assert!(!theme.particles.is_empty(), "{}", shipped.name);
        }
    }
    let written = serde_json::to_value(Theme::original()).unwrap();
    assert!(written.get("particles").is_none());
}

#[test]
fn unknown_events_and_sprites_are_read_and_draw_nothing() {
    let mut glitter = emitter();
    glitter["sprite"] = "glitter".into();
    let particles: Particles = serde_json::from_value(serde_json::json!({
        "window_open": [glitter],
        "solar_eclipse": [emitter()]
    }))
    .unwrap();
    particles.validate().unwrap();
    assert_eq!(particles.at(Event::WindowOpen)[0].sprite, Sprite::Unknown);
    assert!(particles.at(Event::Click).is_empty());
}

/// `"from": "button"` is the partner of `"toward": "button"`: particles born at the window's
/// button on the bar, which reads, validates and writes back as it was written.
#[test]
fn particles_may_be_born_at_the_window_s_button_on_the_bar() {
    let mut homing = emitter();
    homing["from"] = "button".into();
    homing["toward"] = "middle".into();
    homing["pull"] = 1.0.into();
    let particles: Particles = serde_json::from_value(serde_json::json!({
        "window_unminimise": [homing.clone()]
    }))
    .unwrap();
    particles.validate().unwrap();
    let read = &particles.at(Event::WindowUnminimise)[0];
    assert_eq!(read.from, Birthplace::Button);
    assert_eq!(read.toward, Some(Toward::Middle));
    assert_eq!(read.rides, Riding::Still);
    let written = serde_json::to_value(read).unwrap();
    assert_eq!(written["from"], "button");
    assert_eq!(
        serde_json::from_value::<Emitter>(written).unwrap(),
        read.clone()
    );
}

/// Kintsugi's, Sci-Fi's and Vitrail's windows coming back from the bar draw their beam or jewels
/// from the button into the arriving window.
#[test]
fn themes_with_a_beam_send_it_from_the_button_into_a_window_coming_back() {
    for name in ["kintsugi", "sci-fi", "vitrail"] {
        let theme = named(name).expect("it ships");
        let homing = theme
            .particles
            .at(Event::WindowUnminimise)
            .iter()
            .filter(|emitter| emitter.from == Birthplace::Button)
            .collect::<Vec<_>>();
        assert!(!homing.is_empty(), "{name}");
        for emitter in homing {
            assert_eq!(emitter.toward, Some(Toward::Middle), "{name}");
            assert_eq!(emitter.rides, Riding::Still, "{name}");
        }
        assert!(
            !theme
                .particles
                .at(Event::WindowUnminimise)
                .iter()
                .any(|emitter| emitter.toward == Some(Toward::Button)),
            "{name}: nothing coming back flies away to the bar"
        );
    }
}

#[test]
fn particles_past_their_bounds_are_refused() {
    let read = |value: serde_json::Value| -> Emitter { serde_json::from_value(value).unwrap() };
    let fine = read(emitter());
    let at = |emitters: Vec<Emitter>| Particles {
        sprites: BTreeMap::new(),
        events: [("window_open".to_owned(), emitters)].into_iter().collect(),
    };
    at(vec![fine.clone(); 4]).validate().unwrap();
    assert!(at(vec![fine.clone(); 5]).validate().is_err());
    let crowded = Emitter {
        burst: 161,
        ..fine.clone()
    };
    assert!(at(vec![crowded]).validate().is_err());
    let fluttering = Emitter {
        flutter_hz: MAX_FLUTTER_HZ + 0.5,
        ..fine.clone()
    };
    assert!(at(vec![fluttering]).validate().is_err());
    let fastest = Emitter {
        flutter_hz: MAX_FLUTTER_HZ,
        ..fine.clone()
    };
    at(vec![fastest]).validate().unwrap();
    for refused in [
        Emitter {
            colours: Vec::new(),
            ..fine.clone()
        },
        Emitter {
            life_ms: [0, 100],
            ..fine.clone()
        },
        Emitter {
            size: [0.0, 0.0],
            ..fine.clone()
        },
        Emitter {
            speed: [10.0, f32::NAN],
            ..fine.clone()
        },
        Emitter {
            glow: 1.5,
            ..fine.clone()
        },
    ] {
        assert!(at(vec![refused]).validate().is_err());
    }
    let mut original = Theme::original().clone();
    original.particles = at(vec![fine]);
    assert!(
        original.validate().is_err(),
        "Original sends nothing flying"
    );
}

#[test]
fn a_published_theme_keeps_the_particles_this_build_can_draw() {
    let mut newer = emitter();
    newer["sparkle_mode"] = "rainbow".into();
    let drawable = Particles::drawable(
        serde_json::json!({ "window_close": [newer, emitter()], "unlock": "soon" }),
    );
    assert_eq!(drawable.at(Event::WindowClose).len(), 1);
    assert!(drawable.at(Event::Unlock).is_empty());
    let mut paper = named("paper").expect("Paper ships");
    paper.particles = drawable.clone();
    let document = Published {
        accent: crate::appearance::Accent::default(),
        theme: paper,
    };
    let read = Published::read(&document.to_bytes().unwrap()).unwrap();
    assert_eq!(read.theme.particles, drawable);
}

#[test]
fn custom_sprites_parse_validate_default_sprite_and_degrade_in_published() {
    let mut custom_emitter = emitter();
    custom_emitter.as_object_mut().unwrap().remove("sprite");
    custom_emitter["custom_sprite"] = "faceted-diamond".into();

    let diamond_json = serde_json::to_value(faceted_leaded_diamond()).unwrap();
    let chevron_json = serde_json::to_value(svg_chevron_emblem()).unwrap();
    let particles: Particles = serde_json::from_value(serde_json::json!({
        "sprites": {
            "faceted-diamond": diamond_json,
            "chevron": chevron_json
        },
        "window_open": [custom_emitter]
    }))
    .unwrap();
    particles.validate().unwrap();
    assert_eq!(particles.at(Event::WindowOpen)[0].sprite, Sprite::Dot);
    assert_eq!(
        particles.at(Event::WindowOpen)[0].custom_sprite.as_deref(),
        Some("faceted-diamond")
    );
    assert!(particles.sprite("faceted-diamond").is_some());

    // Round-trip preserves custom sprites, while empty sprites map stays omitted.
    let serialized = serde_json::to_value(&particles).unwrap();
    assert!(serialized.get("sprites").is_some());
    let roundtrip: Particles = serde_json::from_value(serialized).unwrap();
    assert_eq!(roundtrip, particles);

    let plain: Particles =
        serde_json::from_value(serde_json::json!({ "window_open": [emitter()] })).unwrap();
    assert!(serde_json::to_value(&plain)
        .unwrap()
        .get("sprites")
        .is_none());

    // Emitter referencing undefined custom_sprite is strictly refused by validate().
    let mut dangling = emitter();
    dangling["custom_sprite"] = "missing-sprite".into();
    let bad: Particles = serde_json::from_value(serde_json::json!({
        "window_open": [dangling]
    }))
    .unwrap();
    assert!(bad.validate().is_err());

    // > MAX_CUSTOM_SPRITES is strictly refused.
    let mut too_many = BTreeMap::new();
    for i in 0..=MAX_CUSTOM_SPRITES {
        too_many.insert(format!("sprite-{i}"), faceted_leaded_diamond());
    }
    assert!(Particles {
        sprites: too_many,
        events: BTreeMap::new(),
    }
    .validate()
    .is_err());

    // Original refuses orphan custom sprites too.
    let mut original = Theme::original().clone();
    original.particles.sprites.insert(
        "diamond".into(),
        CustomSprite {
            tumble_shade: false,
            shapes: vec![SpriteShape::Circle {
                center: [0.0, 0.0],
                radius: 0.5,
                tone: SpriteTone::Own,
                opacity: 1.0,
                cut: false,
            }],
        },
    );
    assert!(original.validate().is_err());

    // Omitting both `sprite` and `custom_sprite` is strictly rejected (P-c).
    let mut neither = emitter();
    neither.as_object_mut().unwrap().remove("sprite");
    assert!(
        serde_json::from_value::<Emitter>(neither.clone()).is_err(),
        "emitter omitting both sprite and custom_sprite must fail deserialization"
    );

    // Published::read / Particles::drawable drops unreadable/invalid sprites; an emitter with an
    // invalid custom_sprite and NO explicit valid built-in sprite is dropped, while one with an
    // explicit valid built-in sprite falls back to that built-in sprite (P-d).
    let mut use_good = emitter();
    use_good.as_object_mut().unwrap().remove("sprite");
    use_good["custom_sprite"] = "good".into();

    let mut use_future_no_fallback = emitter();
    use_future_no_fallback
        .as_object_mut()
        .unwrap()
        .remove("sprite");
    use_future_no_fallback["custom_sprite"] = "future".into();

    let mut use_future_unknown_builtin = emitter();
    use_future_unknown_builtin["sprite"] = "glitter".into();
    use_future_unknown_builtin["custom_sprite"] = "future".into();

    let mut use_missing_with_fallback = emitter();
    use_missing_with_fallback["sprite"] = "star".into();
    use_missing_with_fallback["custom_sprite"] = "ghost".into();

    let drawable = Particles::drawable(serde_json::json!({
        "sprites": {
            "good": serde_json::to_value(faceted_leaded_diamond()).unwrap(),
            "future": { "shapes": [], "hologram_mode": true },
            "Bad Key": serde_json::to_value(faceted_leaded_diamond()).unwrap()
        },
        "window_open": [
            use_good,
            use_future_no_fallback,
            use_future_unknown_builtin,
            use_missing_with_fallback,
            neither,
            emitter()
        ]
    }));
    drawable.validate().unwrap();
    assert_eq!(drawable.sprites.len(), 1);
    assert!(drawable.sprite("good").is_some());
    assert_eq!(drawable.at(Event::WindowOpen).len(), 3);
    assert_eq!(
        drawable.at(Event::WindowOpen)[0].custom_sprite.as_deref(),
        Some("good")
    );
    assert_eq!(drawable.at(Event::WindowOpen)[1].custom_sprite, None);
    assert_eq!(drawable.at(Event::WindowOpen)[1].sprite, Sprite::Star);
    assert_eq!(drawable.at(Event::WindowOpen)[2].custom_sprite, None);
    assert_eq!(drawable.at(Event::WindowOpen)[2].sprite, Sprite::Confetti);

    // Full Published::read round-trip drops bad custom sprites/emitters without rejecting theme.
    let mut paper = named("paper").expect("Paper ships");
    paper.particles = drawable.clone();
    let document = Published {
        accent: crate::appearance::Accent::default(),
        theme: paper,
    };
    let read = Published::read(&document.to_bytes().unwrap()).unwrap();
    assert_eq!(read.theme.particles, drawable);
}

#[test]
fn theme_vertex_complexity_budget_and_drawable_sixteen_entry_total_cap_hold() {
    let big_sprite = |radius: f32| CustomSprite {
        tumble_shade: false,
        shapes: (0..3)
            .map(|k| SpriteShape::Polygon {
                points: (0..64)
                    .map(|i| {
                        let a = i as f32 * std::f32::consts::TAU / 64.0;
                        let r = radius * (1.0 - 0.1 * k as f32);
                        [a.cos() * r, a.sin() * r]
                    })
                    .collect(),
                tone: SpriteTone::Own,
                opacity: 1.0,
                cut: false,
            })
            .collect(),
    };

    // 5 * 192 = 960 <= 1024 passes; 6 * 192 = 1152 > 1024 is refused by validate().
    let mut within = BTreeMap::new();
    for i in 0..5 {
        within.insert(format!("s{i}"), big_sprite(0.8));
    }
    Particles {
        sprites: within.clone(),
        events: BTreeMap::new(),
    }
    .validate()
    .unwrap();

    within.insert("s5".into(), big_sprite(0.8));
    const { assert!(5 * 192 <= MAX_THEME_CUSTOM_SPRITE_VERTICES) };
    const { assert!(6 * 192 > MAX_THEME_CUSTOM_SPRITE_VERTICES) };
    assert!(Particles {
        sprites: within,
        events: BTreeMap::new(),
    }
    .validate()
    .is_err());

    // Particles::drawable() inspects at most MAX_CUSTOM_SPRITES (16) raw entries TOTAL
    // (valid or invalid), so a valid entry placed after 16 invalid entries is never touched.
    let mut hostile_sprites = serde_json::Map::new();
    for i in 0..MAX_CUSTOM_SPRITES {
        // Keys sort alphabetically before "zzz-valid" in serde_json's BTreeMap.
        hostile_sprites.insert(
            format!("aaa-bad-{i:03}"),
            serde_json::json!({ "shapes": [] }),
        );
    }
    for i in 0..64 {
        hostile_sprites.insert(
            format!("zzz-valid-{i:03}"),
            serde_json::to_value(faceted_leaded_diamond()).unwrap(),
        );
    }
    let drained = Particles::drawable(serde_json::json!({ "sprites": hostile_sprites }));
    assert!(
        drained.sprites.is_empty(),
        "drawable() must stop after inspecting {MAX_CUSTOM_SPRITES} raw entries"
    );
}
