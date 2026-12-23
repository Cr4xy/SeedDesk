//! The theme's motion and the faces a surface eases, on a clock the tests
//! name instant by instant.

use super::super::theme::effect_material::{EffectMaterial, MaterialName};
use super::super::theme::motion::{
    travelled, Curve, Easing, Flash, Minimise, Morph, Motion, Reveal, Scale, Settle, Step, Steps,
    SwitchStyle, Transition, MAX_STAGGER, MAX_WINDOW_CLOSE_DURATION_MS, MAX_WINDOW_DURATION_MS,
    MIN_FLASH_HALF_MS,
};
use super::super::theme::{named, Color, Published, Theme, ThemeName, SHIPPED};
use super::super::{adopt, Preferences, Snapshot};
use super::*;
use crate::appearance::skin::{Area, Family, Kind, Look, State};
use serde_json::{json, Value};

const MS: u64 = 1_000;

fn choosing(theme: &str, reduced_motion: bool) {
    adopt(Snapshot {
        preferences: Preferences {
            theme: ThemeName::new(theme).expect("a theme name"),
            reduced_motion,
            ..Preferences::default()
        },
        ..Snapshot::default()
    });
}

fn button() -> Look {
    Look::new(Family::Widgets)
        .rest(Color::rgb(0, 0, 0))
        .hover(Color::rgb(200, 100, 40))
        .pressed(Color::rgb(40, 80, 240))
}

const AREA: Area = Area::new(10, 20, 80, 24);

fn face(faces: &mut Faces, state: State, now: u64) -> Option<Color> {
    faces
        .settle(Kind::Button, AREA, &button(), state, now)
        .face(state)
}

#[test]
fn original_runs_exactly_the_animations_it_always_drew_and_nothing_new() {
    choosing("original", false);
    let motion = Theme::original().motion;
    assert_eq!(motion, Motion::ORIGINAL);
    for (name, runs) in [
        ("hover", running(|motion| motion.hover).is_some()),
        ("press", running(|motion| motion.press).is_some()),
        ("menu_open", running(|motion| motion.menu_open).is_some()),
        ("menu_close", running(|motion| motion.menu_close).is_some()),
        (
            "notification",
            running(|motion| motion.notification).is_some(),
        ),
        (
            "window_open",
            running(|motion| motion.window_open).is_some(),
        ),
        (
            "window_close",
            running(|motion| motion.window_close).is_some(),
        ),
        (
            "window_minimise",
            running(|motion| motion.window_minimise).is_some(),
        ),
        (
            "window_unminimise",
            running(|motion| motion.window_unminimise).is_some(),
        ),
        (
            "window_maximise",
            running(|motion| motion.window_maximise).is_some(),
        ),
        (
            "window_restore",
            running(|motion| motion.window_restore).is_some(),
        ),
    ] {
        assert!(!runs, "Original runs no {name} transition");
    }
    let float = running(|motion| motion.menu_button).expect("the Menu button floats");
    assert_eq!(float.rise.duration_micros(), 240_000);
    assert_eq!(float.fall.duration_micros(), 200_000);
    assert_eq!(float.breath_ms, 1_500);
    assert_eq!((float.lift, float.bob), (2.0, 1.0));
    let outline = running(|motion| motion.launch_outline).expect("the outline travels");
    assert_eq!(outline.duration_micros(), 140_000);
    let flash = running(|motion| motion.attention).expect("a waiting button flashes");
    assert_eq!((flash.flashes, flash.half_micros()), (7, 500_000));
    assert_eq!(flash.micros(), 7_000_000);
    let growth = running(|motion| motion.pointer_growth).expect("the arrow settles");
    assert_eq!(growth.half_life_seconds(), 0.16);
}

#[test]
fn reduced_motion_runs_nothing_whatever_the_theme_says() {
    choosing("paper", false);
    assert!(running(|motion| motion.hover).is_some());
    assert!(running(|motion| motion.window_open).is_some());
    choosing("paper", true);
    assert!(running(|motion| motion.hover).is_none());
    assert!(running(|motion| motion.window_open).is_none());
    choosing("original", true);
    assert!(running(|motion| motion.menu_button).is_none());
    assert!(running(|motion| motion.attention).is_none());
    assert!(running(|motion| motion.launch_outline).is_none());
    assert!(running(|motion| motion.pointer_growth).is_none());
}

#[test]
fn the_named_curves_are_computed_exactly_as_original_s_animations_computed_them() {
    for step in 0..=100_u16 {
        let t = f32::from(step) / 100.0;
        let curve = |curve| Easing::Curve(curve).apply(t);
        assert_eq!(curve(Curve::Linear), t);
        assert_eq!(curve(Curve::EaseOutQuad), 1.0 - (1.0 - t) * (1.0 - t));
        assert_eq!(curve(Curve::EaseOutCubic), 1.0 - (1.0 - t).powi(3));
        assert_eq!(curve(Curve::Smoothstep), t * t * (3.0 - 2.0 * t));
    }
    for curve in [
        Curve::Linear,
        Curve::EaseOutQuad,
        Curve::EaseOutCubic,
        Curve::Smoothstep,
    ] {
        assert_eq!(Easing::Curve(curve).apply(-1.0), 0.0);
        assert_eq!(Easing::Curve(curve).apply(2.0), 1.0);
        assert_eq!(Easing::Curve(curve).apply(f32::NAN), 1.0);
    }
}

#[test]
fn a_bezier_curve_runs_from_its_start_to_its_end_and_never_back() {
    let linear = Easing::CubicBezier([0.0, 0.0, 1.0, 1.0]);
    let ease_out = Easing::CubicBezier([0.2, 0.0, 0.0, 1.0]);
    let mut previous = 0.0;
    for step in 0..=1_000_u16 {
        let t = f32::from(step) / 1_000.0;
        assert!((linear.apply(t) - t).abs() < 1e-5, "{t}");
        let eased = ease_out.apply(t);
        assert!(eased >= previous - 1e-6, "{t}: {eased} after {previous}");
        assert!((0.0..=1.0).contains(&eased));
        previous = eased;
    }
    assert_eq!(ease_out.apply(0.0), 0.0);
    assert_eq!(ease_out.apply(1.0), 1.0);
    assert!(ease_out.apply(0.5) > 0.8);
}

#[test]
fn a_transition_counts_its_time_and_says_when_it_is_over() {
    let transition = Transition {
        duration_ms: 120,
        easing: Easing::Curve(Curve::Linear),
    };
    assert_eq!(transition.fraction(0), 0.0);
    assert_eq!(transition.fraction(60 * MS), 0.5);
    assert_eq!(transition.fraction(500 * MS), 1.0);
    assert!(!transition.done(119 * MS));
    assert!(transition.done(120 * MS));
    assert_eq!(transition.remaining_micros(100 * MS), 20 * MS);
    assert_eq!(transition.remaining_micros(200 * MS), 0);
}

#[test]
fn a_reveal_stands_at_its_far_end_first_and_as_drawn_last() {
    let reveal = Reveal::plain(140, Easing::Curve(Curve::Linear), 0.0, 0.9, [0.0, -10.0]);
    let start = reveal.at(0.0);
    assert_eq!(
        (start.opacity, start.scale, start.offset),
        (0.0, [0.9, 0.9], [0.0, -10.0])
    );
    let half = reveal.at(0.5);
    assert_eq!(
        (half.opacity, half.scale, half.offset),
        (0.5, [0.95, 0.95], [0.0, -5.0])
    );
    assert!(reveal.at(1.0).is_identity());
}

#[test]
fn a_reveal_passes_its_keyframes_in_turn_and_sizes_each_axis_on_its_own() {
    let mut reveal = Reveal::plain(300, Easing::Curve(Curve::Linear), 0.0, 0.02, [0.0, 0.0]);
    reveal.scale = Scale([0.02, 0.02]);
    reveal.anchor = [0.5, 1.0];
    reveal.steps = Steps::of(&[Step {
        at: 0.5,
        opacity: 1.0,
        scale: Scale([1.0, 0.02]),
        offset: [0.0, 0.0],
    }])
    .expect("one keyframe");
    assert_eq!(reveal.at(0.5).scale, [1.0, 0.02]);
    assert_eq!(reveal.at(0.5).opacity, 1.0);
    let height_first = reveal.at(0.75);
    assert_eq!(height_first.scale[0], 1.0);
    assert!((height_first.scale[1] - 0.51).abs() < 1e-6);
    let width_last = reveal.at(0.25);
    assert!((width_last.scale[0] - 0.51).abs() < 1e-6);
    assert_eq!(width_last.scale[1], 0.02);
    assert_eq!(reveal.at(0.0).scale, [0.02, 0.02]);
    assert_eq!(reveal.at(0.0).anchor, [0.5, 1.0]);
    assert!(reveal.at(1.0).is_identity());
    let written = serde_json::to_value(reveal).expect("written");
    assert_eq!(written["scale"], json!(0.02_f32));
    assert_eq!(written["steps"][0]["scale"], json!([1.0_f32, 0.02_f32]));
    assert_eq!(
        serde_json::from_value::<Reveal>(written).expect("read back"),
        reveal
    );
    let swell = Reveal::plain(300, Easing::Curve(Curve::Linear), 0.0, 0.6, [0.0, 0.0]).at(1.1);
    assert!((swell.scale[0] - 1.04).abs() < 1e-5, "{swell:?}");
    assert_eq!(swell.opacity, 1.0);
    // A transition written before keyframes reads as it always did.
    let plain: Reveal = serde_json::from_value(json!({
        "duration_ms": 160, "easing": "linear", "opacity": 0.0, "scale": 0.96, "offset": [0, 0]
    }))
    .expect("an older transition");
    assert_eq!(
        plain,
        Reveal::plain(160, Easing::Curve(Curve::Linear), 0.0, 0.96, [0.0, 0.0])
    );
    assert_eq!(
        serde_json::to_value(plain).expect("written"),
        json!({ "duration_ms": 160, "easing": "linear", "opacity": 0.0_f32, "scale": 0.96_f32,
                "offset": [0.0_f32, 0.0_f32] })
    );
}

fn linear_minimise(duration_ms: u32, scale: f32) -> Minimise {
    Minimise {
        duration_ms,
        easing: Easing::Curve(Curve::Linear),
        opacity: 0.0,
        scale,
        toward_button: 1.0,
        steps: Steps::NONE,
        effect_material: None,
    }
}

fn keyframe(at: f32) -> Step {
    Step {
        at,
        opacity: 1.0,
        scale: Scale::ONE,
        offset: [0.0, 0.0],
    }
}

#[test]
fn a_theme_moving_past_what_a_person_can_follow_is_refused() {
    let mut fastest = Motion::ORIGINAL;
    fastest.attention = Some(Flash {
        flashes: 7,
        half_ms: MIN_FLASH_HALF_MS,
    });
    assert_eq!(fastest.validate(), Ok(()));
    fastest.attention = Some(Flash {
        flashes: 7,
        half_ms: MIN_FLASH_HALF_MS - 1,
    });
    assert!(fastest.validate().is_err());

    type Mutation = fn(&mut Motion);
    let min_flash = MIN_FLASH_HALF_MS.to_string();
    let cases: [(&str, Mutation); 12] = [
        (&min_flash, |m| {
            m.attention = Some(Flash {
                flashes: 7,
                half_ms: 100,
            })
        }),
        ("window_open", |m| {
            m.window_open = Some(Reveal::plain(
                MAX_WINDOW_DURATION_MS + 1,
                Easing::Curve(Curve::Linear),
                0.0,
                1.0,
                [0.0, 0.0],
            ))
        }),
        ("window_close", |m| {
            m.window_close = Some(Reveal::plain(
                MAX_WINDOW_CLOSE_DURATION_MS + 1,
                Easing::Curve(Curve::Linear),
                0.0,
                1.0,
                [0.0, 0.0],
            ))
        }),
        ("only a window", |m| {
            let mut reveal = Reveal::plain(200, Easing::Curve(Curve::Linear), 0.0, 1.0, [0.0, 0.0]);
            reveal.effect_material = Some(EffectMaterial {
                id: MaterialName::new("menu-glow").expect("named"),
                uniforms: None,
                margin: [0.0; 4],
                origin_uniform: None,
                hold_uniform: None,
                front: None,
            });
            m.menu_open = Some(reveal);
        }),
        ("keyframes in order", |m| {
            let mut reveal = Reveal::plain(200, Easing::Curve(Curve::Linear), 0.0, 1.0, [0.0, 0.0]);
            reveal.steps = Steps::of(&[keyframe(0.6), keyframe(0.4)]).expect("two");
            m.window_close = Some(reveal);
        }),
        ("leave it null", |m| {
            m.hover = Some(Transition {
                duration_ms: 0,
                easing: Easing::Curve(Curve::Linear),
            })
        }),
        ("control points", |m| {
            m.press = Some(Transition {
                duration_ms: 80,
                easing: Easing::CubicBezier([1.5, 0.0, 0.0, 1.0]),
            })
        }),
        ("scale", |m| {
            m.window_minimise = Some(linear_minimise(180, 0.001))
        }),
        ("hold and travel within", |m| {
            m.window_maximise = Some(Morph {
                hold_ms: 200,
                ..morph(450)
            })
        }),
        ("stagger", |m| {
            m.window_restore = Some(Morph {
                stagger: [0.0, MAX_STAGGER + 0.1],
                ..morph(300)
            })
        }),
        ("window_unminimise", |m| {
            m.window_unminimise = Some(Minimise {
                steps: Steps::of(&[keyframe(0.6), keyframe(0.3)]).expect("two"),
                ..linear_minimise(300, 0.2)
            })
        }),
        ("half-life", |m| {
            m.pointer_growth = Some(Settle { half_life_ms: 1 })
        }),
    ];
    for (expected, change) in cases {
        let mut motion = Motion::ORIGINAL;
        change(&mut motion);
        let error = motion.validate().expect_err("refused");
        assert!(error.contains(expected), "{error}");
    }
    assert!(Theme::parse(&{
        let mut written: Value = serde_json::from_str(SHIPPED[0].file).expect("JSON");
        written["motion"]["attention"]["half_ms"] = json!(50);
        written.to_string()
    })
    .expect_err("refused")
    .contains("cannot move"));
}

fn morph(duration_ms: u32) -> Morph {
    Morph {
        duration_ms,
        easing: Easing::Curve(Curve::Linear),
        hold_ms: 0,
        opacity: 1.0,
        scale: Scale::ONE,
        offset: [0.0, 0.0],
        anchor: [0.5, 0.5],
        steps: Steps::NONE,
        stagger: [0.0, 0.0],
        effect_material: None,
    }
}

#[test]
fn a_morph_holds_easing_into_its_pose_then_travels_each_axis_after_its_wait() {
    let morph = Morph {
        hold_ms: 100,
        opacity: 0.5,
        stagger: [0.0, 0.5],
        ..morph(200)
    };
    assert_eq!(morph.duration_micros(), 300 * MS);
    let start = morph.at(0);
    assert!(start.holding);
    assert_eq!((start.shown, start.travelled), (1.0, [0.0, 0.0]));
    assert_eq!(morph.pose().at(start.shown).opacity, 1.0);
    let held = morph.at(50 * MS);
    assert!(held.holding && held.shown > 0.0 && held.shown < 1.0);
    let set_off = morph.at(100 * MS);
    assert!(!set_off.holding);
    assert_eq!((set_off.shown, set_off.travelled), (0.0, [0.0, 0.0]));
    assert_eq!(morph.pose().at(set_off.shown).opacity, 0.5);
    let half = morph.at(200 * MS);
    assert_eq!(half.travelled, [0.5, 0.0]);
    let three_quarters = morph.at(250 * MS);
    assert_eq!(three_quarters.travelled, [0.75, 0.5]);
    let end = morph.at(300 * MS);
    assert_eq!((end.shown, end.travelled), (1.0, [1.0, 1.0]));
    assert!(morph.done(300 * MS) && !morph.done(299 * MS));
    // A curve that overshoots carries the travel past its end, never back
    // past its start.
    assert!(travelled(1.2, 0.5) > 1.0);
    assert_eq!(travelled(0.2, 0.5), 0.0);
}

#[test]
fn minimising_aims_at_the_button_and_its_keyframes_swing_about_that_way() {
    let minimise = Minimise {
        toward_button: 0.5,
        steps: Steps::of(&[Step {
            at: 0.5,
            opacity: 1.0,
            scale: Scale([1.2, 0.6]),
            offset: [10.0, 0.0],
        }])
        .expect("one"),
        ..linear_minimise(300, 0.2)
    };
    let reveal = minimise.reveal([400.0, 200.0]);
    let at_button = reveal.at(0.0);
    assert_eq!(at_button.offset, [200.0, 100.0]);
    assert_eq!((at_button.opacity, at_button.scale), (0.0, [0.2, 0.2]));
    let half = reveal.at(0.5);
    assert_eq!(half.offset, [110.0, 50.0]);
    assert_eq!(half.scale, [1.2, 0.6]);
    let drawn = reveal.at(1.0);
    assert_eq!(drawn.opacity, 1.0);
    assert!(drawn
        .scale
        .iter()
        .chain(&drawn.offset)
        .zip([1.0, 1.0, 0.0, 0.0])
        .all(|(value, drawn)| (value - drawn).abs() < 1e-5));
}

#[test]
fn every_shipped_theme_moves_within_bounds_and_paper_animates_what_original_leaves_still() {
    for shipped in SHIPPED {
        let theme = Theme::parse(shipped.file).expect("parses");
        theme.motion.validate().expect("bounded");
    }
    let paper = named("paper").expect("Paper ships").motion;
    assert!(paper.hover.is_some() && paper.press.is_some());
    assert!(paper.menu_open.is_some() && paper.menu_close.is_some());
    assert!(paper.notification.is_some());
    assert!(paper.window_open.is_some() && paper.window_close.is_some());
    assert!(paper.window_minimise.is_some());
    let vitrail = named("vitrail").expect("Vitrail ships").motion;
    assert_eq!(
        vitrail.desktop_switch.expect("switch").style,
        SwitchStyle::Triptych
    );
    for shipped in SHIPPED.iter().filter(|shipped| shipped.name != "original") {
        let motion = Theme::parse(shipped.file).expect("parses").motion;
        assert!(
            motion.window_maximise.is_some()
                && motion.window_restore.is_some()
                && motion.window_unminimise.is_some(),
            "{} moves every window state",
            shipped.name
        );
    }
    assert_eq!(paper.menu_button, Motion::ORIGINAL.menu_button);
    assert_eq!(paper.attention, Motion::ORIGINAL.attention);
}

fn mutate_published(published: &Published, edit: impl FnOnce(&mut Value)) -> Published {
    let bytes = published.to_bytes().expect("written");
    let mut document: Value = serde_json::from_slice(&bytes).expect("JSON");
    edit(&mut document);
    Published::read(document.to_string().as_bytes()).expect("read")
}

/// Backward-compat guard: legacy `motion.*.effect` blocks in older published themes are stripped
/// cleanly so the rest of the transition (duration and `effect_material`) still reads.
#[test]
fn a_published_window_effect_this_build_cannot_draw_whole_is_drawn_as_far_as_it_can() {
    let published = Published {
        accent: crate::appearance::Accent::ORIGINAL,
        theme: named("paper").expect("Paper ships"),
    };
    let read = mutate_published(&published, |older| {
        older["theme"]["motion"]["window_close"]["effect"] = json!({
            "name": "burn",
            "parameters": { "ember": "#ffffff", "scorch": "#000000", "edge": 0.1, "grain": 20 }
        });
        older["theme"]["motion"]["window_close"]["duration_ms"] = json!(500);
        older["theme"]["motion"]["window_open"]["effect"] = json!({
            "name": "melt", "parameters": { "drip": 3 }
        });
        older["theme"]["motion"]["window_open"]["duration_ms"] = json!(300);
    });
    let closing = read
        .theme
        .motion
        .window_close
        .expect("Paper still closes windows");
    assert_eq!(
        closing.effect_material,
        published
            .theme
            .motion
            .window_close
            .and_then(|close| close.effect_material),
    );
    assert_eq!(
        closing.duration_ms, 500,
        "the rest of the transition is the publisher's"
    );
    assert_eq!(
        read.theme.motion.window_open.expect("opens").duration_ms,
        300,
        "legacy effect is stripped rather than rejecting the transition"
    );
}

/// A newer SeedDesk may write an `effect_material` this build cannot read, or one past this
/// build's bounds: the transition is still the publisher's, without the unreadable material.
#[test]
fn a_published_effect_material_this_build_cannot_read_leaves_the_rest_of_its_transition() {
    let published = Published {
        accent: crate::appearance::Accent::ORIGINAL,
        theme: named("paper").expect("Paper ships"),
    };
    for newer in [
        json!({"id": "paper-burn", "glow": 1}),
        json!({"id": "paper-burn", "front": {"shape": "spiral", "at": [0, 1]}}),
        json!({"id": "paper-burn", "margin": [0, 400, 0, 0]}),
    ] {
        let read = mutate_published(&published, |document| {
            let close = &mut document["theme"]["motion"]["window_close"];
            close["effect_material"] = newer.clone();
            close["duration_ms"] = json!(500);
        });
        let closing = read
            .theme
            .motion
            .window_close
            .expect("Paper still closes windows");
        assert_eq!(closing.duration_ms, 500, "{newer}");
        assert_eq!(closing.effect_material, None, "{newer}");
    }
}

/// A theme this build does not ship is published naming its window effects, which nothing takes
/// on trust: where the catalogue is known they are held to the bundle it holds, and dropped where
/// that names no such effect.
#[test]
fn a_repository_theme_s_window_effects_are_held_to_the_catalogue_s_bundle() {
    use crate::appearance::theme::{repository, BundleMaterialRole};
    use crate::appearance::Accent;
    let reference = repository::reference("demo", "paper").expect("a reference");
    let mut theme = named("paper").expect("Paper ships");
    theme.name.clone_from(&reference);
    let theme = theme.resolved(Accent::ORIGINAL);
    let published = Published {
        accent: Accent::ORIGINAL,
        theme: theme.clone(),
    };
    let read = Published::read(&published.to_bytes().expect("written")).expect("read");
    assert_eq!(read.theme.bundle, None);
    assert_eq!(read.theme.motion, theme.motion);
    assert!(theme.motion.effect_materials().count() >= 2);
    let unreadable = mutate_published(&published, |document| {
        document["theme"]["motion"]["window_close"]["effect_material"]["glow"] = json!(1);
    });
    let closing = unreadable.theme.motion.window_close.expect("it closes");
    assert_eq!(closing.effect_material, None);

    let preferences = Preferences {
        theme: ThemeName::new(&reference).expect("a name"),
        ..Preferences::default()
    };
    let chosen = |entry: Option<Theme>| {
        let before = repository::available();
        let mut offered = (*before).clone();
        offered
            .themes
            .extend(entry.map(|theme| repository::AvailableTheme {
                reference: reference.clone(),
                repository: Some("demo".into()),
                commit: Some("a".repeat(40)),
                preview_owner: None,
                request: None,
                theme: std::sync::Arc::new(theme),
            }));
        repository::adopt_available(std::sync::Arc::new(offered));
        let chosen = Theme::chosen(&preferences, Some(&read));
        repository::adopt_available(before);
        chosen
    };
    assert_eq!(chosen(None), read.theme, "an app without the catalogue");
    let shown = chosen(Some(theme.clone()));
    assert_eq!(shown.bundle, theme.bundle);
    assert_eq!(shown.motion, theme.motion);

    // The catalogue already holds a later commit than the one published.
    let closing = theme.motion.window_close.expect("Paper closes windows");
    let burn = closing.effect_material.expect("through its own shader").id;
    let mut without = theme.clone();
    let bundle = without.bundle.as_mut().expect("Paper has a bundle");
    bundle
        .materials
        .retain(|material| material.id != burn.as_str());
    let mut otherwise = theme.clone();
    let bundle = otherwise.bundle.as_mut().expect("Paper has a bundle");
    for material in &mut bundle.materials {
        if material.id == burn.as_str() {
            material.role = BundleMaterialRole::SurfaceMaterial;
        }
    }
    let mut unbundled = theme.clone();
    unbundled.bundle = None;
    for later in [without, otherwise, unbundled] {
        let shown = chosen(Some(later.clone()));
        assert_eq!(shown.bundle, later.bundle);
        let close = shown.motion.window_close.expect("it still closes");
        assert_eq!(close.effect_material, None);
        assert_eq!(close.duration_ms, closing.duration_ms);
    }
}

#[test]
fn a_published_theme_carries_its_motion_and_one_from_before_motion_keeps_the_reader_s() {
    let mut paper = named("paper").expect("Paper ships");
    paper.name = "neon".to_owned();
    paper.motion.hover = Some(Transition {
        duration_ms: 300,
        easing: Easing::CubicBezier([0.3, 0.0, 0.2, 1.0]),
    });
    let published = Published {
        accent: crate::appearance::Accent::ORIGINAL,
        theme: paper,
    };
    let bytes = published.to_bytes().expect("written");
    let read = Published::read(&bytes).expect("read");
    // Its bundle stays with the desktop; the materials its transitions name are published.
    assert_eq!(read.theme.bundle, None);
    assert_eq!(read.theme.motion, published.theme.motion);

    let read = mutate_published(&published, |over| {
        over["theme"]["motion"]["menu_button"]["rise"]["easing"] = json!([0.1, 0.2, 0.3, 0.4]);
    });
    assert_eq!(
        read.theme.motion.menu_button.expect("floats").rise.easing,
        Easing::CubicBezier([0.1, 0.2, 0.3, 0.4])
    );

    // A generation from before motion wrote none: the reader keeps what its
    // own copy of the theme — Original, for one it does not ship — says.
    let read = mutate_published(&published, |older| {
        older["theme"]
            .as_object_mut()
            .expect("an object")
            .remove("motion");
    });
    assert_eq!(read.theme.motion, Motion::ORIGINAL);

    // A transition a newer generation writes in a form this build cannot
    // read keeps the reader's own, rather than refusing the whole theme.
    let read = mutate_published(&published, |newer| {
        newer["theme"]["motion"]["window_maximise"] = json!({
            "duration_ms": 300, "easing": "linear", "opacity": 1.0, "scale": 1.0,
            "offset": [0.0, 0.0], "warp": { "name": "melt", "parameters": {} } });
        newer["theme"]["motion"]["window_minimise"]["swirl"] = json!(3);
    });
    assert_eq!(read.theme.motion.window_maximise, None);
    assert_eq!(
        read.theme.motion.window_minimise,
        Motion::ORIGINAL.window_minimise
    );
    assert_eq!(read.theme.motion.hover, published.theme.motion.hover);
}

#[test]
fn colours_blend_as_light_does_from_nothing_into_a_colour() {
    let red = Color::rgb(200, 0, 0);
    assert_eq!(blend(Color::TRANSPARENT, red, 0.0), Color::TRANSPARENT);
    assert_eq!(blend(Color::TRANSPARENT, red, 1.0), red);
    let half = blend(Color::TRANSPARENT, red, 0.5);
    // The colour keeps its own hue on the way in; only its cover grows.
    assert_eq!(half.rgb_channels(), [200, 0, 0]);
    assert_eq!(half.alpha(), 128);
    let between = blend(Color::rgb(0, 0, 0), Color::rgb(200, 100, 40), 0.25);
    assert_eq!(between, Color::rgb(50, 25, 10));
}

#[test]
fn under_original_every_face_shows_at_once_and_nothing_asks_to_draw_again() {
    choosing("original", false);
    let mut faces = Faces::new();
    let hovered = State::REST.hovered(true);
    assert_eq!(face(&mut faces, State::REST, 0), button().face(State::REST));
    assert_eq!(face(&mut faces, hovered, 5 * MS), button().face(hovered));
    assert_eq!(faces.next_frame(5 * MS), None);
    assert!(!faces.easing(5 * MS));
}

#[test]
fn a_face_eases_at_the_fastest_displays_own_refresh() {
    choosing("paper", false);
    let mut faces = Faces::new();
    let (rest, hovered) = (State::REST, State::REST.hovered(true));
    face(&mut faces, rest, 0);
    face(&mut faces, hovered, 10 * MS);
    adopt_refresh(Some(144_000));
    assert_eq!(frame_micros(), 6_945);
    assert_eq!(faces.next_frame(10 * MS), Some(6_945));
    adopt_refresh(Some(165_000));
    assert_eq!(faces.next_frame(10 * MS), Some(6_061));
    adopt_refresh(Some(0));
    assert_eq!(frame_micros(), UNREPORTED_FRAME_MICROS);
    adopt_refresh(None);
    assert_eq!(faces.next_frame(10 * MS), Some(UNREPORTED_FRAME_MICROS));
}

#[test]
fn a_face_eases_into_the_pointer_and_stops_asking_once_it_has_arrived() {
    choosing("paper", false);
    let hover = running(|motion| motion.hover).expect("Paper eases its faces");
    let mut faces = Faces::new();
    let (rest, hovered) = (State::REST, State::REST.hovered(true));
    let (rest_face, hover_face) = (button().face(rest), button().face(hovered));
    assert_eq!(face(&mut faces, rest, 0), rest_face);
    assert_eq!(faces.next_frame(0), None, "nothing eases at rest");

    let start = 10 * MS;
    assert_eq!(face(&mut faces, hovered, start), rest_face);
    assert_eq!(faces.next_frame(start), Some(frame_micros()));
    let mut previous = 0;
    for elapsed in [16, 32, 48, 64, 80, 96, 112].map(|ms| ms * MS) {
        let shown = face(&mut faces, hovered, start + elapsed).expect("a face");
        let expected = blend(
            rest_face.expect("a face"),
            hover_face.expect("a face"),
            hover.eased(elapsed),
        );
        assert_eq!(shown, expected, "{elapsed} us in");
        let red = shown.rgb_channels()[0];
        assert!(
            red > previous && Some(shown) != hover_face,
            "{elapsed}: {shown:?}"
        );
        previous = red;
    }
    assert_eq!(faces.next_frame(start + 112 * MS), Some(8 * MS));
    assert_eq!(
        face(&mut faces, hovered, start + hover.duration_micros()),
        hover_face
    );
    assert_eq!(faces.next_frame(start + hover.duration_micros()), None);
    assert!(!faces.easing(start + hover.duration_micros()));
}

#[test]
fn leaving_part_of_the_way_eases_back_from_the_face_shown_and_not_from_the_whole_hover() {
    choosing("paper", false);
    let hover = running(|motion| motion.hover).expect("Paper eases its faces");
    let mut faces = Faces::new();
    let (rest, hovered) = (State::REST, State::REST.hovered(true));
    face(&mut faces, rest, 0);
    face(&mut faces, hovered, 0);
    let shown = face(&mut faces, hovered, 40 * MS).expect("a face");
    assert_ne!(Some(shown), button().face(hovered));
    assert_eq!(face(&mut faces, rest, 40 * MS), Some(shown));
    let back = face(&mut faces, rest, 100 * MS).expect("a face");
    assert_eq!(
        back,
        blend(
            shown,
            button().face(rest).expect("a face"),
            hover.eased(60 * MS)
        )
    );
    assert_eq!(
        face(&mut faces, rest, 40 * MS + hover.duration_micros()),
        button().face(rest)
    );
    assert_eq!(faces.next_frame(40 * MS + hover.duration_micros()), None);
}

#[test]
fn pressing_follows_the_press_transition_and_other_changes_show_at_once() {
    choosing("paper", false);
    let press = running(|motion| motion.press).expect("Paper eases a press");
    let mut faces = Faces::new();
    let hovered = State::REST.hovered(true);
    let held = hovered.pressed(true);
    face(&mut faces, hovered, 0);
    let settled = 500 * MS;
    face(&mut faces, hovered, settled);
    face(&mut faces, held, settled);
    let halfway = settled + press.duration_micros() / 2;
    assert_eq!(
        face(&mut faces, held, halfway),
        Some(blend(
            button().face(hovered).expect("a face"),
            button().face(held).expect("a face"),
            press.eased(press.duration_micros() / 2)
        ))
    );
    // Choosing it is shown at once, whatever was easing.
    let chosen = held.selected(true);
    let selected = button().selected(Color::rgb(9, 9, 9));
    let drawn = faces.settle(Kind::Button, AREA, &selected, chosen, halfway + MS);
    assert_eq!(drawn.face(chosen), selected.face(chosen));
}

#[test]
fn reduced_motion_shows_every_face_at_once() {
    choosing("paper", true);
    let mut faces = Faces::new();
    let hovered = State::REST.hovered(true);
    face(&mut faces, State::REST, 0);
    assert_eq!(face(&mut faces, hovered, MS), button().face(hovered));
    assert_eq!(faces.next_frame(MS), None);
}

#[test]
fn a_control_that_went_away_is_forgotten_and_the_rest_stay_bounded() {
    choosing("paper", false);
    let mut faces = Faces::new();
    let hovered = State::REST.hovered(true);
    for row in 0..200 {
        let area = Area::new(0, row * 20, 80, 20);
        faces.settle(
            Kind::MenuItem,
            area,
            &button(),
            hovered,
            u64::try_from(row).expect("a row") * MS,
        );
    }
    assert!(faces.eased.len() <= 64);
    faces.settle(Kind::Button, AREA, &button(), State::REST, 10_000 * MS);
    assert!(faces.eased.is_empty(), "{:?}", faces.eased);
}

#[test]
fn reduced_motion_is_written_only_while_it_is_on() {
    let plain = serde_json::to_string(&Preferences::default()).expect("written");
    assert!(!plain.contains("reduced_motion"), "{plain}");
    let read: Preferences = serde_json::from_str(&plain).expect("read");
    assert!(!read.reduced_motion);
    let chosen = Preferences {
        reduced_motion: true,
        ..Preferences::default()
    };
    let written = serde_json::to_string(&chosen).expect("written");
    assert!(written.contains("\"reduced_motion\":true"), "{written}");
    assert_eq!(
        serde_json::from_str::<Preferences>(&written).expect("read"),
        chosen
    );
    choosing("original", true);
    assert!(super::super::reduced_motion());
    choosing("original", false);
    assert!(!super::super::reduced_motion());
}
