//! Theme session scenes run on the manual clock and are pure decoration that never stands in for,
//! delays, or weakens the underlying session transition.
use super::*;
use seeddesk_ui::appearance::motion::frame_micros;
use seeddesk_ui::appearance::theme::scenes::{Moment, MAX_SCENE_MS};

fn choosing(theme: &str, reduced_motion: bool) -> AppearanceGuard {
    forget_session_scenes();
    AppearanceGuard::theme(theme, |snapshot| {
        snapshot.preferences.reduced_motion = reduced_motion;
    })
    .with_cleanup(forget_session_scenes)
}

fn woken(state: DesktopState, elapsed_micros: u64) -> (DesktopState, DesktopAction) {
    validated_wake_action(state, elapsed_micros)
}

fn played_out(mut state: DesktopState) -> (DesktopState, u32) {
    let mut frames = 0;
    while session_scene_running(&state).is_some() {
        assert!(
            u64::from(frames) * frame_micros() <= u64::from(MAX_SCENE_MS) * 1_000 + frame_micros(),
            "a scene outlasted the longest a theme may declare"
        );
        (state, _) = woken(state, frame_micros());
        frames += 1;
    }
    (state, frames)
}

fn claimed(state: &DesktopState) -> Vec<SceneRect> {
    state
        .scene
        .iter()
        .filter(|element| element.pointer_opaque)
        .map(|element| element.rectangle)
        .collect()
}

fn locked_by_menu(state: DesktopState) -> DesktopState {
    clear_lock_secret();
    let state = open_menu(state);
    let position = menu_footer_center("Lock");
    let (state, action) = press_at(state, position.x, position.y);
    assert_eq!(action, DesktopAction::None);
    assert!(owned_generation_state(&state).locked());
    state
}

/// Locking raises the exclusive plane, grabs the keyboard from all windows, and covers the screen
/// with the opaque curtain in the same response; the scene plays over it.
#[test]
fn a_lock_scene_plays_over_the_curtain_it_raises_and_then_asks_for_nothing() {
    let _theme = choosing("sci-fi", false);
    let mut state = click_focus_state();
    state.focused_window = Some(1);
    let state = locked_by_menu(state);
    assert_eq!(state.appearance.scene_plane, ScenePlane::Exclusive);
    assert!(state.appearance.lock_screen);
    assert_eq!(state.focused_window, None);
    assert_eq!(session_scene_running(&state), Some(Moment::Lock));
    assert!(
        state
            .wake_after_micros
            .is_some_and(|wake| wake <= frame_micros()),
        "a running scene asks for its next frame"
    );
    let output = state.outputs[0];
    let curtain = seeddesk_ui::appearance::theme::Theme::original()
        .palette
        .shell
        .curtain
        .premultiplied();
    assert!(
        state.scene.iter().any(|element| {
            element.rectangle == SceneRect::from_logical(output)
                && element.rgba == curtain
                && element.pointer_opaque
        }),
        "the opaque curtain is laid whole, claiming the screen"
    );
    let during = claimed(&state);
    let (state, frames) = played_out(state);
    assert!(frames > 3, "the scene is drawn over several frames");
    assert_eq!(
        claimed(&state),
        during,
        "the scene claims nothing the lock screen does not"
    );
    let (state, _) = woken(state, frame_micros());
    assert_eq!(session_scene_running(&state), None);
    assert!(owned_generation_state(&state).locked());
}

/// The unlock scene starts only after the broker accepts the passphrase and lifts the lock: focus
/// returns immediately, the scene claims no input, and captures never see it.
#[test]
fn an_unlock_scene_starts_only_once_the_lock_has_lifted_and_claims_no_press() {
    let _theme = choosing("paper", false);
    let mut state = click_focus_state();
    state.focused_window = Some(1);
    let (state, _) = played_out(locked_by_menu(state));
    let state = type_passphrase(state, "seed");
    let (state, _, _) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    assert!(owned_generation_state(&state).locked());
    assert_eq!(
        session_scene_running(&state),
        None,
        "nothing plays while the passphrase is checked"
    );
    let state = answer_attempt(state, 0, AuthenticationOutcome::Accepted);
    assert!(!owned_generation_state(&state).locked());
    assert_eq!(state.appearance.scene_plane, ScenePlane::Chrome);
    assert_eq!(
        state.focused_window,
        Some(1),
        "the keyboard is back at once"
    );
    assert_eq!(session_scene_running(&state), Some(Moment::Unlock));
    // The same desktop composed with no scene running is what a capture
    // sees, and claims exactly what the screen with the scene does.
    let mut without = state.clone();
    forget_session_scenes();
    refresh_scene(&mut without);
    assert_eq!(
        claimed(&state),
        claimed(&without),
        "the scene lifting off the session claims no press"
    );
    assert_eq!(
        state.capture_scene, without.capture_scene,
        "a capture taken while the scene played sees the session alone"
    );
    assert_ne!(state.scene, without.scene, "the screen showed the scene");
}

/// Session-end scenes wait until every window has closed and every program agreed so the scene
/// never hides a program prompting about unsaved work.
#[test]
fn the_session_ends_once_its_scene_has_run_and_only_after_everything_closed() {
    let _theme = choosing("sci-fi", false);
    let confirmation = shutdown_confirmation(click_focus_state());
    let (mut state, action) = confirm_shutdown_with_pointer(confirmation);
    assert!(matches!(action, DesktopAction::SetEndSessionPhase { .. }));
    for _ in 0..4 {
        (state, _) = shutdown_wake(state, MIN_DESKTOP_WAKE_MICROS);
        assert_eq!(
            session_scene_running(&state),
            None,
            "nothing covers the windows while they may still answer"
        );
    }
    state.windows.clear();
    state.focused_window = None;
    let (mut state, action) = shutdown_event(state, DesktopEvent::ApplicationSessionControlChanged);
    assert_eq!(action, DesktopAction::None, "the end waits for its scene");
    assert_eq!(session_scene_running(&state), Some(Moment::SessionEnd));
    let mut waited = 0;
    let action = loop {
        let (next, action) = shutdown_wake(state, frame_micros());
        state = next;
        waited += frame_micros();
        if action != DesktopAction::None {
            break action;
        }
        assert!(
            waited <= u64::from(MAX_SCENE_MS) * 1_000 + frame_micros(),
            "the session was held past its scene"
        );
        assert_eq!(session_scene_running(&state), Some(Moment::SessionEnd));
    };
    assert_eq!(
        action,
        DesktopAction::SessionDirective {
            directive: SessionDirective::PowerOff,
        }
    );
    assert_eq!(owned_generation_state(&state).shutdown, None);
    let (_, repeated) = shutdown_wake(state, MIN_DESKTOP_WAKE_MICROS);
    assert_eq!(repeated, DesktopAction::None, "the end is told once");
}

#[test]
fn ending_the_session_anyway_plays_no_scene() {
    let _theme = choosing("sci-fi", false);
    let confirmation = shutdown_confirmation(click_focus_state());
    let (mut state, _) = confirm_shutdown_with_pointer(confirmation);
    assert_eq!(
        force_running_shutdown(&mut state),
        DesktopAction::SessionDirective {
            directive: SessionDirective::PowerOff,
        }
    );
    assert_eq!(session_scene_running(&state), None);
}

#[test]
fn reduced_motion_plays_no_scene_at_any_moment() {
    for (theme, reduced) in [
        ("sci-fi", true),
        ("paper", true),
        ("vitrail", true),
        ("original", false),
    ] {
        let _theme = choosing(theme, reduced);
        let mut state = click_focus_state();
        state.focused_window = Some(1);
        let state = locked_by_menu(state);
        assert_eq!(session_scene_running(&state), None, "{theme} locking");
        let state = type_passphrase(state, "seed");
        let (state, _, _) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
        let state = answer_attempt(state, 0, AuthenticationOutcome::Accepted);
        assert_eq!(session_scene_running(&state), None, "{theme} unlocking");
        let confirmation = shutdown_confirmation(state);
        let (state, _) = confirm_shutdown_with_pointer(confirmation);
        let mut state = with_every_operation_sent(state);
        state.windows.clear();
        state.focused_window = None;
        let (_, action) = shutdown_event(state, DesktopEvent::ApplicationSessionControlChanged);
        assert_eq!(
            action,
            DesktopAction::SessionDirective {
                directive: SessionDirective::PowerOff,
            },
            "{theme} ends at once"
        );
    }
}

/// A lock the broker demanded — the machine about to sleep, the session
/// protected — plays no scene: nobody would see it.
#[test]
fn a_lock_the_broker_demands_plays_no_scene() {
    let _theme = choosing("conversation-pit", false);
    let mut state = click_focus_state();
    state.power.lock_required = true;
    let (state, _) = expect_updated(answered_event(state, DesktopEvent::PowerChanged));
    assert!(owned_generation_state(&state).locked());
    assert_eq!(session_scene_running(&state), None);
}

/// Waking from sleep plays the theme's scene once the screens light, and
/// not before; a resume whose screens stay dark is given up.
#[test]
fn a_resume_plays_its_scene_once_the_screens_light() {
    use seeddesk_core::desktop_protocol::DisplayPower;
    let _theme = choosing("conversation-pit", false);
    let mut state = click_focus_state();
    refresh_scene(&mut state);
    state.power.resume_serial += 1;
    state.power.display_power = DisplayPower::Off;
    let (mut state, _) = expect_updated(answered_event(state, DesktopEvent::PowerChanged));
    assert_eq!(
        session_scene_running(&state),
        None,
        "dark screens show nothing"
    );
    state.power.display_power = DisplayPower::On;
    let (state, _) = expect_updated(answered_event(state, DesktopEvent::PowerChanged));
    assert_eq!(session_scene_running(&state), Some(Moment::Resume));
    let (state, _) = played_out(state);

    // A resume whose screens stay dark past the wait plays nothing later.
    let mut state = state;
    state.power.resume_serial += 1;
    state.power.display_power = DisplayPower::Off;
    let (state, _) = expect_updated(answered_event(state, DesktopEvent::PowerChanged));
    let (mut state, _) = woken(state, 2_000_000);
    state.power.display_power = DisplayPower::On;
    let (state, _) = expect_updated(answered_event(state, DesktopEvent::PowerChanged));
    assert_eq!(session_scene_running(&state), None);
}

fn at_the_start_of(moment: Moment) -> DesktopState {
    let mut state = click_focus_state();
    state.focused_window = Some(1);
    match moment {
        Moment::Lock => locked_by_menu(state),
        Moment::Unlock => {
            let (state, _) = played_out(locked_by_menu(state));
            let state = type_passphrase(state, "seed");
            let (state, _, _) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
            answer_attempt(state, 0, AuthenticationOutcome::Accepted)
        }
        Moment::Resume => {
            refresh_scene(&mut state);
            state.power.resume_serial += 1;
            let (state, _) = expect_updated(answered_event(state, DesktopEvent::PowerChanged));
            state
        }
        Moment::SessionEnd => {
            let confirmation = shutdown_confirmation(state);
            let (state, _) = confirm_shutdown_with_pointer(confirmation);
            let mut state = with_every_operation_sent(state);
            state.windows.clear();
            state.focused_window = None;
            let (state, action) =
                shutdown_event(state, DesktopEvent::ApplicationSessionControlChanged);
            assert_eq!(action, DesktopAction::None);
            state
        }
    }
}

/// Checks every shipped theme scene animates across four steps, saving gallery frames as
/// scene-<theme>-<moment>-<step> when pictures are requested.
#[test]
fn every_shipped_scene_moves_frame_by_frame() {
    for theme in ["sci-fi", "paper", "conversation-pit", "vitrail"] {
        for moment in Moment::ALL {
            let _theme = choosing(theme, false);
            let mut state = at_the_start_of(moment);
            assert_eq!(
                session_scene_running(&state),
                Some(moment),
                "{theme} plays a {} scene",
                moment.name()
            );
            let duration = seeddesk_ui::appearance::theme::named(theme)
                .and_then(|theme| theme.scenes.at(moment))
                .expect("the theme names the scene")
                .duration_micros();
            let mut frames: Vec<Vec<SolidSceneElement>> = Vec::new();
            for step in 1..=4 {
                (state, _) = woken(state, duration / 5);
                assert_eq!(session_scene_running(&state), Some(moment));
                assert!(
                    frames.last() != Some(&state.scene),
                    "{theme}'s {} scene stood still at step {step}",
                    moment.name()
                );
                frames.push(state.scene.clone());
                super::style_gallery::keep_scene(
                    &state,
                    &format!("scene-{theme}-{}-{step}", moment.name()),
                );
            }
        }
    }
}
