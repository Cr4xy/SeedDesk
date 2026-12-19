//! A theme's particles as its file writes them: optional, bounded, and read
//! gracefully where a newer SeedDesk wrote more than this build draws.
use super::particles::{Emitter, Event, Particles, Sprite, MAX_FLUTTER_HZ};
use super::*;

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

#[test]
fn particles_past_their_bounds_are_refused() {
    let read = |value: serde_json::Value| -> Emitter { serde_json::from_value(value).unwrap() };
    let fine = read(emitter());
    let at = |emitters: Vec<Emitter>| {
        Particles([("window_open".to_owned(), emitters)].into_iter().collect())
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
