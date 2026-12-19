//! Tests typing-spark particle behavior on the manual clock: sparks wait for caret movement, scale
//! with typing streak, and are suppressed on secret fields, lock/credential prompts, or when
//! disabled by motion/effect settings.
use super::*;
use seeddesk_core::desktop_protocol::{
    DesktopTargetGeometry, ParticleEmitter, ParticleSpawn, ParticleSprite, TargetGeometry,
};
use seeddesk_ui::appearance::{Snapshot, TypingSparks};

fn sparking(combo: bool, adjust: impl FnOnce(&mut Snapshot)) -> AppearanceGuard {
    forget_typing_sparks();
    particles::forget_for_tests();
    AppearanceGuard::theme("original", |snapshot| {
        snapshot.preferences.typing_sparks = TypingSparks {
            enabled: true,
            combo,
        };
        adjust(snapshot);
    })
}

fn caret_at(x: i32, y: i32) -> Rect {
    rect(x, y, 2, 20)
}

pub(super) fn with_caret(mut state: DesktopState, caret: Rect, sensitive: bool) -> DesktopState {
    state.target_geometry = DesktopTargetGeometry {
        window: state.focused_window,
        target: None,
        revision: 0,
        focus: TargetGeometry::Unavailable,
        caret: TargetGeometry::Rectangle { rectangle: caret },
        caret_sensitive: sensitive,
        focused_caret_sensitive: sensitive,
        host_card_shown: false,
        private_areas: Vec::new(),
    };
    state
}

pub(super) fn caret_moved(mut state: DesktopState, caret: Rect) -> DesktopState {
    state.target_geometry.window = state.focused_window;
    state.target_geometry.caret = TargetGeometry::Rectangle { rectangle: caret };
    validated_event_action(state, DesktopEvent::TargetGeometryChanged).0
}

fn desktop(caret: Rect) -> DesktopState {
    let mut state = with_caret(click_focus_state(), caret, false);
    refresh_scene(&mut state);
    state
}

pub(super) fn sparks(state: &DesktopState) -> Vec<&ParticleEmitter> {
    state
        .appearance
        .gpu_scene
        .particles
        .iter()
        .filter(|emitter| emitter.sprite == ParticleSprite::Spark)
        .collect()
}

fn born_x(emitter: &ParticleEmitter) -> i32 {
    match emitter.spawn {
        ParticleSpawn::Line { from, to } => {
            assert_eq!(from[0], to[0], "born along the caret");
            from[0]
        }
        ref other => panic!("sparks are born along the caret: {other:?}"),
    }
}

fn middle_of(caret: Rect) -> i32 {
    (caret.x * 2 + caret.width) * SCENE_UNITS_PER_PIXEL / 2
}

pub(super) fn typed(state: DesktopState) -> DesktopState {
    type_key(state, 30, Some('a'), MOD_NONE)
}

#[test]
fn a_keystroke_s_sparks_fly_from_where_the_caret_moved_to() {
    let _sparks = sparking(false, |_| {});
    let first = caret_at(200, 300);
    let state = desktop(first);
    let state = typed(state);
    assert!(
        state.appearance.observe_target_geometry,
        "the desktop asks the broker for the caret"
    );
    assert!(
        sparks(&state).is_empty(),
        "the keystroke waits for its caret"
    );
    assert!(
        state.wake_after_micros.is_some(),
        "and is woken if it never moves"
    );
    let moved = caret_at(209, 300);
    let state = caret_moved(state, moved);
    let thrown = sparks(&state);
    assert_eq!(thrown.len(), 1);
    assert_eq!(born_x(thrown[0]), middle_of(moved));
    let id = thrown[0].id;
    let (state, _) = validated_wake_action(state, 100_000);
    assert_eq!(
        sparks(&state).iter().map(|s| s.id).collect::<Vec<_>>(),
        [id]
    );
    let (state, _) = validated_wake_action(state, 2_000_000);
    assert!(sparks(&state).is_empty());
}

#[test]
fn a_key_that_moves_no_caret_throws_and_counts_nothing() {
    let _sparks = sparking(false, |_| {});
    let caret = caret_at(200, 300);
    let state = typed(desktop(caret));
    assert!(sparks(&state).is_empty());
    assert_eq!(typing_streak(), 0);
    assert!(
        state
            .wake_after_micros
            .is_some_and(|micros| micros <= 120_000),
        "a waiting key asks for a wake-up to expire: {:?}",
        state.wake_after_micros
    );
    let (state, _) = validated_wake_action(state, 130_000);
    assert!(sparks(&state).is_empty());
    assert_eq!(typing_streak(), 0);
    // Moving the caret later does not revive the expired key.
    let state = caret_moved(state, caret_at(209, 300));
    assert!(sparks(&state).is_empty());
    assert_eq!(typing_streak(), 0);
}

#[test]
fn a_hidden_prompt_shows_neither_the_length_nor_the_rhythm_of_what_is_typed() {
    let caret = caret_at(200, 300);
    let next_line = caret_at(200, 320);

    // Slow typing at a hidden prompt: every character times out uncounted, so
    // Enter at the end throws one burst of streak 1 and draws no counter.
    {
        let _sparks = sparking(true, |_| {});
        let mut state = desktop(caret);
        for _ in 0..5 {
            state = typed(state);
            (state, _) = validated_wake_action(state, 200_000);
            assert!(sparks(&state).is_empty());
            assert_eq!(typing_streak(), 0);
        }
        state = type_key(state, 28, None, MOD_NONE);
        state = caret_moved(state, next_line);
        assert_eq!(sparks(&state).len(), 1);
        assert_eq!(typing_streak(), 1);
        let mut counter = Vec::new();
        push_typing_combo(&mut counter, &state, &[]);
        assert!(counter.is_empty());
    }

    // Fast typing at a hidden prompt: keys wait in bounded windows without
    // renewing the first waiting key's deadline, so earlier groups expire and
    // Enter throws one burst counting only the last window (streak 3, not 9).
    {
        let _sparks = sparking(true, |_| {});
        let mut state = desktop(caret);
        for _ in 0..8 {
            state = typed(state);
            (state, _) = validated_wake_action(state, 50_000);
            assert!(sparks(&state).is_empty());
            assert_eq!(typing_streak(), 0);
        }
        state = type_key(state, 28, None, MOD_NONE);
        state = caret_moved(state, next_line);
        assert_eq!(sparks(&state).len(), 1);
        assert_eq!(typing_streak(), 3);
    }
}

#[test]
fn fast_typing_throws_more_and_hotter_sparks() {
    let _sparks = sparking(false, |_| {});
    let mut caret = caret_at(200, 300);
    let mut state = desktop(caret);
    let mut bursts = Vec::new();
    for _ in 0..12 {
        state = typed(state);
        caret.x += 9;
        state = caret_moved(state, caret);
        let newest = state
            .appearance
            .gpu_scene
            .particles
            .iter()
            .max_by_key(|emitter| emitter.id)
            .expect("sparks fly")
            .clone();
        bursts.push((newest.burst, newest.colours[0]));
        (state, _) = validated_wake_action(state, 50_000);
    }
    let (slow, fast) = (bursts[0], bursts[11]);
    assert!(fast.0 > slow.0, "more sparks: {bursts:?}");
    assert!(fast.1[2] > slow.1[2], "hotter, whiter sparks: {bursts:?}");
}

#[test]
fn no_sparks_from_a_secret_field_a_shortcut_or_a_program_that_states_no_caret() {
    let _sparks = sparking(false, |_| {});
    let caret = caret_at(200, 300);
    // A password or PIN field.
    let state = typed(with_caret(desktop(caret), caret, true));
    let state = caret_moved(state, caret_at(209, 300));
    let (state, _) = validated_wake_action(state, 200_000);
    assert!(sparks(&state).is_empty());
    assert_eq!(typing_streak(), 0);
    // A shortcut is no typing.
    let state = type_key(desktop(caret), 30, Some('a'), MOD_CTRL);
    let state = caret_moved(state, caret_at(209, 300));
    let (state, _) = validated_wake_action(state, 200_000);
    assert!(sparks(&state).is_empty());
    assert_eq!(typing_streak(), 0);
    // No caret is known: nothing guesses one.
    let mut state = desktop(caret);
    state.target_geometry.caret = TargetGeometry::Unavailable;
    let state = typed(state);
    let state = caret_moved(state, caret_at(209, 300));
    let (state, _) = validated_wake_action(state, 200_000);
    assert!(sparks(&state).is_empty());
    assert_eq!(typing_streak(), 0);
    // A caret in a window that is not the focused one.
    let mut state = desktop(caret);
    state.target_geometry.window = Some(999);
    let mut state = typed(state);
    state.target_geometry.caret = TargetGeometry::Rectangle {
        rectangle: caret_at(209, 300),
    };
    let (state, _) = validated_event_action(state, DesktopEvent::TargetGeometryChanged);
    let (state, _) = validated_wake_action(state, 200_000);
    assert!(sparks(&state).is_empty());
    assert_eq!(typing_streak(), 0);
}

#[test]
fn no_sparks_over_the_lock_or_a_credential_prompt() {
    let _sparks = sparking(false, |_| {});
    let caret = caret_at(200, 300);
    let state = typed(with_caret(locked_state(), caret, false));
    let state = caret_moved(state, caret_at(209, 300));
    let (state, _) = validated_wake_action(state, 200_000);
    assert!(sparks(&state).is_empty());
    assert_eq!(typing_streak(), 0);
    let _secret = crate::polkit::hold_test_secret();
    let mut prompted = desktop(caret);
    open_polkit_prompt(&mut prompted, 851, 101);
    assert!(generation_state(&prompted).authentication.is_some());
    let state = typed(prompted);
    let state = caret_moved(state, caret_at(209, 300));
    let (state, _) = validated_wake_action(state, 200_000);
    assert!(sparks(&state).is_empty());
    assert_eq!(typing_streak(), 0);
}

#[test]
fn no_sparks_and_no_caret_watched_when_off_or_against_motion_and_effect_choices() {
    type Adjusted = fn(&mut Snapshot);
    let adjustments: [Adjusted; 4] = [
        |snapshot| snapshot.preferences.typing_sparks = TypingSparks::STANDARD,
        |snapshot| snapshot.preferences.reduced_motion = true,
        |snapshot| snapshot.preferences.high_contrast = true,
        |snapshot| snapshot.preferences.screen_effects = false,
    ];
    for adjust in adjustments {
        let _sparks = sparking(false, adjust);
        let caret = caret_at(200, 300);
        let state = typed(desktop(caret));
        assert!(!state.appearance.observe_target_geometry);
        let state = caret_moved(state, caret_at(209, 300));
        let (state, _) = validated_wake_action(state, 200_000);
        assert!(sparks(&state).is_empty());
    }
}

#[test]
fn the_counter_counts_a_streak_beside_the_caret_and_ends_it_after_a_pause() {
    let _sparks = sparking(true, |_| {});
    let mut caret = caret_at(200, 300);
    let mut state = desktop(caret);
    for _ in 0..3 {
        state = typed(state);
        caret.x += 9;
        state = caret_moved(state, caret);
    }
    assert_eq!(typing_streak(), 3);
    let mut counter = Vec::new();
    push_typing_combo(&mut counter, &state, &[]);
    assert!(!counter.is_empty(), "the streak is shown");
    let (state, _) = validated_wake_action(state, 2_000_000);
    assert_eq!(typing_streak(), 0);
    let mut counter = Vec::new();
    push_typing_combo(&mut counter, &state, &[]);
    assert!(counter.is_empty());
    let _sparks = sparking(false, |_| {});
    let mut state = desktop(caret);
    for _ in 0..3 {
        state = typed(state);
        caret.x += 9;
        state = caret_moved(state, caret);
    }
    let mut counter = Vec::new();
    push_typing_combo(&mut counter, &state, &[]);
    assert!(counter.is_empty());
}

/// Built-in bar notices (warning badge and microphone mark, recording or
/// unsure) never suppress typing sparks or streak counting: sparks draw behind
/// the shell art, and the streak counter shifts below the caret (or omits
/// drawing if both sides are covered) so it never overlaps a protected plate.
#[test]
fn sparks_and_streaks_continue_with_bar_notices_while_the_counter_avoids_protected_plates() {
    let _clock = StableTargetClock::new();
    let _warnings = hold_warnings(1);
    for reading in [
        sound::CaptureActivity {
            known: true,
            microphone_running: 1,
            ..Default::default()
        },
        sound::CaptureActivity::default(),
    ] {
        let _sparks = sparking(true, |_| {});
        let state = desk_state();
        status_with_sound(
            &state,
            &sound::StandInMachine {
                activity: Some(reading),
                ..ordinary_machine()
            },
        );
        fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
        invalidate_scene_refresh_cache();
        let mic = button_rect(&state, SystemButton::Microphone);

        let height = heading_font().line_height;
        let caret = |step| caret_at(mic.x - 40 + 10 * step, mic.y - height - 40);
        let mut s = with_caret(state, caret(0), false);
        refresh_scene(&mut s);
        assert!(
            shown_text::drawn_dialogs(&compose_scene(&s, None, SceneDetail::SOLIDS).drawn)
                .any(|plate| plate == mic),
            "microphone button slot should be a drawn notice plate"
        );

        for step in 1..=3 {
            s = caret_moved(typed(s), caret(step));
        }
        assert_eq!(typing_streak(), 3);
        let thrown = sparks(&s);
        assert!(!thrown.is_empty(), "sparks keep flying with bar notices");
        assert!(thrown.iter().all(|emitter| emitter.built_in));
        assert!(
            s.appearance.gpu_scene.scene_decorations.is_empty(),
            "built-in streak counter stays outside external-theme decoration masking"
        );

        // With the bar notice at the bottom edge, the counter draws above the
        // caret without touching the microphone slot, and the real composed
        // scene contains its built-in overlay text despite the bar notices.
        let mut above = Vec::new();
        push_typing_combo(&mut above, &s, &[mic]);
        assert!(
            !above.is_empty(),
            "counter draws clear of the bottom notice"
        );
        for solid in &above {
            assert!(
                !solid.rectangle.intersects(mic),
                "counter solid {:?} must not overlap microphone slot {:?}",
                solid.rectangle,
                mic
            );
        }
        let glyph = above.last().expect("counter text solid");
        assert!(
            s.scene
                .iter()
                .any(|drawn| drawn.rectangle == glyph.rectangle),
            "real scene composition should draw the streak counter despite bar notices"
        );

        // When a protected plate (e.g. top bar, portal indicator, or camera
        // notice) sits where `above` would land, the counter shifts below the
        // caret so zero counter solids touch the plate.
        let last = caret(3);
        let notice_above = rect(0, (last.y - height - 4).max(0), s.outputs[0].width, height);
        let mut shifted = Vec::new();
        push_typing_combo(&mut shifted, &s, &[mic, notice_above]);
        assert!(!shifted.is_empty(), "counter shifts clear of the notice");
        let notice_scene = SceneRect::from_logical(notice_above);
        for solid in &shifted {
            assert!(
                !solid.rectangle.intersects(notice_above) && !solid.rectangle.intersects(mic),
                "counter solid {:?} must not overlap protected plates",
                solid.rectangle
            );
            assert!(
                solid.rectangle.y >= notice_scene.bottom() as i32,
                "counter should shift below the caret when above hits a protected plate"
            );
        }

        // If a protected plate covers both above and below the caret, the
        // counter omits drawing without losing the streak or sparks.
        let covering = rect(0, 0, s.outputs[0].width, s.outputs[0].height);
        let mut hidden = Vec::new();
        push_typing_combo(&mut hidden, &s, &[covering]);
        assert!(hidden.is_empty());
        assert_eq!(typing_streak(), 3);
        assert!(!sparks(&s).is_empty());
    }
}

/// Typing sparks and the streak counter keep running under an Asset Repository
/// theme even when another window shows a host card or unfocused sensitive
/// input and a bar warning is active, pausing immediately once the focused
/// caret itself becomes sensitive.
#[test]
fn sparks_and_streaks_continue_over_unfocused_sensitive_windows_and_repository_theme_cards() {
    let _clock = StableTargetClock::new();
    let _warnings = hold_warnings(1);
    forget_typing_sparks();
    particles::forget_for_tests();
    let _repo = AppearanceGuard::repository_theme("paper", |snapshot| {
        snapshot.preferences.typing_sparks = TypingSparks {
            enabled: true,
            combo: true,
        };
    });
    let mut caret = caret_at(200, 300);
    let mut state = desktop(caret);
    state.target_geometry.caret_sensitive = true;
    state.target_geometry.focused_caret_sensitive = false;
    state.target_geometry.host_card_shown = true;
    state.target_geometry.private_areas = vec![rect(0, 0, 400, 300)];
    refresh_scene(&mut state);

    for _ in 0..3 {
        state = typed(state);
        caret.x += 9;
        state = caret_moved(state, caret);
    }
    assert_eq!(typing_streak(), 3);
    let thrown = sparks(&state);
    assert!(!thrown.is_empty());
    assert!(thrown.iter().all(|emitter| emitter.built_in));
    let mut counter = Vec::new();
    push_typing_combo(&mut counter, &state, &[]);
    assert!(!counter.is_empty());

    state.target_geometry.focused_caret_sensitive = true;
    let (state, _) = validated_event_action(state, DesktopEvent::TargetGeometryChanged);
    assert!(sparks(&state).is_empty());
    assert_eq!(typing_streak(), 0);
}
