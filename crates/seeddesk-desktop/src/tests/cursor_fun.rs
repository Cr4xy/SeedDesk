//! The pointer's playful effects as the desktop declares them to the broker.
use super::*;
use seeddesk_ui::appearance::{PointerSleep, Preferences, Snapshot};

fn adopting(choose: impl FnOnce(&mut Preferences)) -> AppearanceGuard {
    let guard = AppearanceGuard::capture();
    let mut snapshot = Snapshot::default();
    choose(&mut snapshot.preferences);
    seeddesk_ui::appearance::adopt(snapshot);
    guard
}

fn asleep_after(minutes: u32) -> impl FnOnce(&mut Preferences) {
    move |preferences| {
        preferences.pointer_sleep = PointerSleep {
            enabled: true,
            after_minutes: minutes,
        };
    }
}

fn composed(cursor: PointerCursor) -> DesktopState {
    let mut state = click_focus_state();
    state.pointer = Point { x: 500.0, y: 120.0 };
    state.pointer_cursor = cursor;
    refresh_scene(&mut state);
    state
}

#[test]
fn the_pointer_falls_asleep_only_once_chosen_and_only_a_pointer_with_a_tip_tilts_until_it_hangs() {
    {
        let _standard = adopting(|_| {});
        assert_eq!(
            composed(PointerCursor::Default).appearance.cursor_sleep,
            None
        );
    }
    let _chosen = adopting(asleep_after(5));
    let sleep = composed(PointerCursor::Default)
        .appearance
        .cursor_sleep
        .expect("an arrow left alone falls asleep");
    assert_eq!(sleep.after_ms, 5 * 60_000);
    assert!(sleep.tilt_mrad > 0, "the arrow tilts over clockwise");
    // It stops where the arrow's weight hangs straight below its tip: a
    // quarter of a right angle or so, never on into its mirror image.
    let arrow = composed(PointerCursor::Default).appearance.cursor.clone();
    let (mut weight, mut x, mut y) = (0.0, 0.0, 0.0);
    for span in &arrow {
        let mass = f64::from(span.width) * f64::from(span.height) * f64::from(span.rgba[3]);
        weight += mass;
        x += mass * (f64::from(span.dx) + f64::from(span.width) / 2.0);
        y += mass * (f64::from(span.dy) + f64::from(span.height) / 2.0);
    }
    let (x, y) = (x / weight, y / weight);
    let turn = f64::from(sleep.tilt_mrad) / 1000.0;
    let hung = [
        x * turn.cos() - y * turn.sin(),
        x * turn.sin() + y * turn.cos(),
    ];
    assert!(
        hung[0].abs() < 0.02 * hung[1],
        "turned {turn} rad, the weight at {hung:?} does not hang below the tip"
    );
    assert!(
        (300..600).contains(&sleep.tilt_mrad),
        "the arrow hangs halfway, not mirrored: {}",
        sleep.tilt_mrad
    );
    assert!(sleep.zzz && sleep.sag_gravity > 0);
    sleep.validate().unwrap();
    let text = composed(PointerCursor::Text)
        .appearance
        .cursor_sleep
        .expect("an I-beam falls asleep too");
    assert_eq!(text.tilt_mrad, 0, "an I-beam only breathes its Zzz");
    assert!(text.zzz);
    assert_eq!(
        composed(PointerCursor::ClientSurface)
            .appearance
            .cursor_sleep,
        None,
        "a pointer a program draws joins in with none of it"
    );
}

#[test]
fn reduce_motion_high_contrast_and_screen_effects_off_keep_the_pointer_awake() {
    for (what, choose) in [
        (
            "reduce motion",
            (|preferences: &mut Preferences| preferences.reduced_motion = true)
                as fn(&mut Preferences),
        ),
        ("high contrast", |preferences: &mut Preferences| {
            preferences.high_contrast = true
        }),
        ("screen effects off", |preferences: &mut Preferences| {
            preferences.screen_effects = false
        }),
    ] {
        let _guard = adopting(|preferences| {
            asleep_after(3)(preferences);
            choose(preferences);
        });
        assert_eq!(
            composed(PointerCursor::Default).appearance.cursor_sleep,
            None,
            "{what}"
        );
    }
}

/// A shake that grew the arrow most of the way makes the pointer dizzy once
/// the arrow starts shrinking back; a gentler one does not, the spell keeps
/// its number while it runs, and it ends.
#[test]
fn a_hard_shake_makes_the_pointer_dizzy_as_the_arrow_shrinks_back() {
    forget_dizziness();
    let start = seeddesk_core::clock::behaviour();
    fix_pointer_clock(start);
    let _chosen = adopting(|preferences| preferences.pointer_dizzy.enabled = true);
    let mut state = composed(PointerCursor::Default);
    let dizzy = |state: &mut DesktopState| {
        refresh_scene(state);
        state.appearance.cursor_dizzy
    };
    // A gentle shake grows the arrow less than three quarters of the way.
    set_cursor_growth(&mut state, CURSOR_SIZE_STEPS / 2);
    set_cursor_growth(&mut state, CURSOR_SIZE_STEPS / 2 - 1);
    set_cursor_growth(&mut state, 0);
    assert_eq!(dizzy(&mut state), None, "a gentle shake");
    set_cursor_growth(&mut state, CURSOR_SIZE_STEPS);
    assert_eq!(dizzy(&mut state), None, "still being shaken");
    set_cursor_growth(&mut state, CURSOR_SIZE_STEPS - 1);
    let spell = dizzy(&mut state).expect("dizzy as the arrow shrinks back");
    spell.validate().unwrap();
    set_cursor_growth(&mut state, CURSOR_SIZE_STEPS / 3);
    assert_eq!(dizzy(&mut state).map(|now| now.id), Some(spell.id));
    fix_pointer_clock(start + std::time::Duration::from_secs(3));
    assert_eq!(dizzy(&mut state), None, "the spell is over");
    forget_pointer_motion();
    forget_dizziness();
}

#[test]
fn a_pointer_left_steady_by_choice_never_gets_dizzy() {
    forget_dizziness();
    let _standard = adopting(|_| {});
    let mut state = composed(PointerCursor::Default);
    set_cursor_growth(&mut state, CURSOR_SIZE_STEPS);
    set_cursor_growth(&mut state, CURSOR_SIZE_STEPS - 1);
    refresh_scene(&mut state);
    assert_eq!(state.appearance.cursor_dizzy, None);
    forget_dizziness();
}

/// A comet's tail is declared only once chosen, as long and as sparky as
/// chosen, in the fire the caret's sparks burn in, and never for a pointer a
/// program draws or under reduce motion.
#[test]
fn a_comet_tail_is_declared_as_chosen_in_the_sparks_own_fire() {
    use seeddesk_ui::appearance::{CometLength, CometSparks, PointerComet};
    {
        let _standard = adopting(|_| {});
        assert_eq!(
            composed(PointerCursor::Default).appearance.cursor_comet,
            None
        );
    }
    let chosen = |preferences: &mut Preferences| {
        preferences.pointer_comet = PointerComet {
            enabled: true,
            length: CometLength::Long,
            sparks: CometSparks::Many,
        };
    };
    {
        let _chosen = adopting(chosen);
        let comet = composed(PointerCursor::Text)
            .appearance
            .cursor_comet
            .expect("a fast I-beam trails a tail too");
        comet.validate().unwrap();
        assert_eq!(comet.tail_ms, CometLength::Long.tail_ms());
        assert_eq!(comet.sparks, CometSparks::Many.per_hundred_pixels());
        assert_eq!(comet.hot_fire, SPARK_FIRE_HOT);
        assert_eq!(comet.cool_fire, SPARK_FIRE_COOL);
        assert_eq!(
            composed(PointerCursor::ClientSurface)
                .appearance
                .cursor_comet,
            None
        );
    }
    let _still = adopting(|preferences| {
        chosen(preferences);
        preferences.reduced_motion = true;
    });
    assert_eq!(
        composed(PointerCursor::Default).appearance.cursor_comet,
        None
    );
}
