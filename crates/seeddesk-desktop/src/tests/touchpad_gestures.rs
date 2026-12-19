//! Three- and four-finger touchpad swipes (`desktop/touchpad_gestures.rs`):
//! the finger counts the desktop claims from the broker, a desktop switch
//! that follows the fingers and finishes or runs back when they lift, the
//! window switcher held open by a swipe, the actions that run when the
//! fingers lift, Settings' Touchpad gestures page and the sheet of keys, on
//! the manual clock.
use super::*;
use seeddesk_core::desktop_protocol::{InputTime, TouchpadSwipeStage, WindowVisualTransform};

fn choosing(theme: &str, reduced_motion: bool) -> AppearanceGuard {
    AppearanceGuard::shipped_theme(theme, reduced_motion, false)
}

fn answered(state: DesktopState, event: DesktopEvent) -> (DesktopState, DesktopAction) {
    validated_event_action(state, event)
}

fn woken(state: DesktopState, elapsed_micros: u64) -> DesktopState {
    validated_wake(state, elapsed_micros)
}

fn swiped(
    state: DesktopState,
    stage: TouchpadSwipeStage,
    micros: u64,
) -> (DesktopState, DesktopAction) {
    answered(
        state,
        DesktopEvent::TouchpadSwipe {
            stage,
            source_time: InputTime { epoch: 1, micros },
        },
    )
}

fn swipe(
    state: DesktopState,
    fingers: u32,
    (dx, dy): (f64, f64),
    steps: u64,
    every: u64,
    cancelled: bool,
) -> (DesktopState, DesktopState, DesktopAction) {
    let (mut state, _) = swiped(state, TouchpadSwipeStage::Begin { fingers }, 1_000_000);
    let mut micros = 1_000_000;
    for _ in 0..steps {
        micros += every;
        state = swiped(state, TouchpadSwipeStage::Update { dx, dy }, micros).0;
    }
    let held = state.clone();
    let (state, action) = swiped(state, TouchpadSwipeStage::End { cancelled }, micros + every);
    (held, state, action)
}

fn two_desktops() -> DesktopState {
    let mut state = click_focus_state();
    state.pointer = Point { x: 500.0, y: 450.0 };
    move_window_to_desktop(&mut state, 2, 1);
    refresh_scene(&mut state);
    woken(state, 1_000_000)
}

fn transform_of(state: &DesktopState, window: u64) -> Option<WindowVisualTransform> {
    state
        .appearance
        .gpu_scene
        .windows
        .iter()
        .find(|transform| transform.window == window)
        .cloned()
}

fn shown(state: &DesktopState, window: u64) -> bool {
    state
        .windows
        .iter()
        .any(|candidate| candidate.id == window && candidate.presentation.shown)
}

fn drawn_across(state: &DesktopState, window: u64) -> i32 {
    transform_of(state, window).map_or(0, |transform| transform.translation[0])
}

fn gestures_request(state: &mut DesktopState, body: &str) -> TouchpadGesturesReply {
    let action = handle_desktop_service_request(
        state,
        83,
        DesktopServiceRequestSource::Application,
        SETTINGS_APPLICATION_ID.to_owned(),
        DesktopApplicationInstance::Launch { serial: 8 },
        asking_program("/opt/seeddesk/settings", 5320),
        body.as_bytes().to_vec(),
        false,
    );
    let mut actions = vec![action];
    let answer = loop {
        match actions.pop().expect("every request is answered") {
            DesktopAction::AnswerDesktopServiceRequest { body, .. } => break body,
            DesktopAction::Batch { actions: more } => actions.extend(more),
            _ => {}
        }
    };
    serde_json::from_slice(&answer).expect("the desktop answers in the service's own terms")
}

#[test]
fn the_desktop_claims_only_the_finger_counts_its_swipes_are_given_to() {
    let mut state = two_desktops();
    assert_eq!(state.claimed_swipe_fingers, [3, 4]);
    seeddesk_core::desktop_protocol::validate_claimed_swipe_fingers(&state.claimed_swipe_fingers)
        .expect("a claim the broker takes");

    gestures_request(
        &mut state,
        r#"{"operation":"enable","service":"touchpad_gestures","version":1,"enabled":false}"#,
    );
    assert!(state.claimed_swipe_fingers.is_empty());
    gestures_request(
        &mut state,
        r#"{"operation":"enable","service":"touchpad_gestures","version":1,"enabled":true}"#,
    );
    for swipe in ["four-left", "four-right", "four-up", "four-down"] {
        gestures_request(
            &mut state,
            &format!(
                r#"{{"operation":"choose","service":"touchpad_gestures","version":1,"swipe":"{swipe}","action":""}}"#
            ),
        );
    }
    assert_eq!(state.claimed_swipe_fingers, [3]);
    let mut refreshed = state.clone();
    refresh_scene(&mut refreshed);
    assert_eq!(
        refreshed.claimed_swipe_fingers,
        [3],
        "and every answer keeps it"
    );
}

/// Even under an instant-switch theme ("original"), a live 3-finger swipe interactively tracks
/// finger motion without autonomous animation and finishes once past halfway.
#[test]
fn three_fingers_carry_the_next_desktop_in_and_finish_it_past_half_way() {
    let _theme = choosing("original", false);
    let (held, state, action) = swipe(two_desktops(), 3, (-25.0, 0.0), 10, 20_000, false);
    assert_eq!(action, DesktopAction::None);
    assert!(
        shown(&held, 1) && shown(&held, 2),
        "both desktops are drawn under the fingers"
    );
    let leaving = drawn_across(&held, 1);
    let arriving = drawn_across(&held, 2);
    assert!(leaving < 0, "this desktop follows the fingers left");
    assert!(arriving > 0, "the next one comes in from the right");
    assert!(
        (arriving - leaving).abs() > 400 * SCENE_UNITS_PER_PIXEL,
        "a desktop apart"
    );
    assert_eq!(active_virtual_desktop(&held), 0, "nothing switched yet");
    assert_eq!(
        held.wake_after_micros, None,
        "a held switch waits for the fingers"
    );
    assert!(
        !held.appearance.gpu_scene.accepts_window_input(1),
        "a window on its way takes no input"
    );

    assert_eq!(
        active_virtual_desktop(&state),
        1,
        "let go past half way, it switched"
    );
    assert!(
        shown(&state, 1),
        "the old desktop is drawn while it slides away"
    );
    let finishing = transform_of(&state, 2).expect("still sliding in");
    let samples = &finishing.track.expect("on its own track").samples;
    assert!(
        samples[0].translation[0] <= arriving,
        "it goes on from where the fingers left it"
    );
    assert_eq!(samples.last().expect("samples").translation[0], 0);
    assert!(state.wake_after_micros.is_some());
    let state = woken(state, 1_000_000);
    assert!(!shown(&state, 1));
    assert!(shown(&state, 2));
    assert!(state.appearance.gpu_scene.windows.is_empty());
    assert_eq!(state.wake_after_micros, None);
}

#[test]
fn a_short_slow_swipe_runs_back_a_flick_finishes_and_a_given_up_one_runs_back() {
    let _theme = choosing("original", false);
    let (_, state, _) = swipe(two_desktops(), 3, (-8.0, 0.0), 10, 40_000, false);
    assert_eq!(active_virtual_desktop(&state), 0);
    assert!(shown(&state, 2), "the next desktop slides back out");
    let state = woken(state, 1_000_000);
    assert!(shown(&state, 1));
    assert!(!shown(&state, 2));
    assert!(state.appearance.gpu_scene.windows.is_empty());

    let (_, flicked, _) = swipe(two_desktops(), 3, (-20.0, 0.0), 4, 8_000, false);
    assert_eq!(
        active_virtual_desktop(&flicked),
        1,
        "a flick finishes the switch"
    );

    let (_, given_up, _) = swipe(two_desktops(), 3, (-40.0, 0.0), 10, 20_000, true);
    assert_eq!(active_virtual_desktop(&given_up), 0);
}

#[test]
fn three_fingers_right_bring_back_the_previous_desktop_and_none_before_the_first() {
    let _theme = choosing("original", false);
    let mut state = two_desktops();
    enter_virtual_desktop(&mut state, 1);
    refresh_scene(&mut state);
    let state = woken(state, 1_000_000);
    let (held, state, _) = swipe(state, 3, (25.0, 0.0), 10, 20_000, false);
    assert!(
        drawn_across(&held, 2) > 0,
        "this desktop follows the fingers right"
    );
    assert!(
        drawn_across(&held, 1) < 0,
        "the previous one comes in from the left"
    );
    assert_eq!(active_virtual_desktop(&state), 0);

    let state = woken(state, 1_000_000);
    let (held, state, _) = swipe(state, 3, (25.0, 0.0), 10, 20_000, false);
    assert_eq!(transform_of(&held, 1), None, "nothing to slide toward");
    assert_eq!(active_virtual_desktop(&state), 0);
}

#[test]
fn the_theme_s_switch_follows_the_fingers_and_reduce_motion_switches_on_lift() {
    {
        let _theme = choosing("conversation-pit", false);
        let (held, state, _) = swipe(two_desktops(), 3, (-25.0, 0.0), 10, 20_000, false);
        assert!(
            transform_of(&held, 1)
                .and_then(|transform| transform.deform)
                .is_some(),
            "the cube turns under the fingers"
        );
        assert_eq!(active_virtual_desktop(&state), 1);
    }
    {
        let _theme = choosing("paper", true);
        let (held, state, _) = swipe(two_desktops(), 3, (-25.0, 0.0), 10, 20_000, false);
        assert!(
            held.appearance.gpu_scene.windows.is_empty(),
            "nothing moves"
        );
        assert!(!shown(&held, 2));
        assert_eq!(active_virtual_desktop(&state), 1, "it switched when let go");
        assert!(state.appearance.gpu_scene.windows.is_empty());
    }
}

#[test]
fn three_fingers_up_hold_the_window_switcher_and_walk_it() {
    let state = click_focus_state();
    let focused = state.focused_window;
    let (state, _) = swiped(state, TouchpadSwipeStage::Begin { fingers: 3 }, 1_000_000);
    let (state, _) = swiped(
        state,
        TouchpadSwipeStage::Update { dx: 0.0, dy: -30.0 },
        1_010_000,
    );
    let switcher = switcher_state(&state).expect("the switcher opened");
    assert_eq!(switcher.index, 1, "standing on the window behind");
    let (state, _) = swiped(
        state,
        TouchpadSwipeStage::Update { dx: 40.0, dy: 0.0 },
        1_020_000,
    );
    assert_eq!(switcher_state(&state).expect("held open").index, 1);
    let (state, _) = swiped(
        state,
        TouchpadSwipeStage::Update { dx: 40.0, dy: 0.0 },
        1_030_000,
    );
    let walked = switcher_state(&state).expect("held open").index;
    assert_ne!(walked, 1, "sideways walked it one window on");
    let target = switcher_state(&state).expect("held open").order[walked];
    let (state, _) = swiped(
        state,
        TouchpadSwipeStage::End { cancelled: false },
        1_040_000,
    );
    assert!(switcher_state(&state).is_none());
    assert_eq!(state.focused_window, Some(target));

    let state = click_focus_state();
    let (state, _) = swiped(state, TouchpadSwipeStage::Begin { fingers: 3 }, 1_000_000);
    let (state, _) = swiped(
        state,
        TouchpadSwipeStage::Update { dx: 0.0, dy: -30.0 },
        1_010_000,
    );
    let (state, _) = swiped(
        state,
        TouchpadSwipeStage::End { cancelled: true },
        1_020_000,
    );
    assert!(switcher_state(&state).is_none());
    assert_eq!(state.focused_window, focused);
}

#[test]
fn three_fingers_down_open_start_once_they_went_far_enough() {
    let (_, state, _) = swipe(two_desktops(), 3, (0.0, 4.0), 5, 40_000, false);
    assert!(open_menu_output(&state).is_none(), "too short a swipe");
    let (held, state, _) = swipe(two_desktops(), 3, (0.0, 20.0), 5, 40_000, false);
    assert!(
        open_menu_output(&held).is_none(),
        "nothing until the fingers lift"
    );
    assert!(open_menu_output(&state).is_some());
}

#[test]
fn four_fingers_up_maximize_and_down_minimize() {
    let state = click_focus_state();
    let window = state.focused_window.expect("a focused window");
    let (_, state, _) = swipe(state, 4, (0.0, -20.0), 5, 40_000, false);
    assert!(window_is_maximized(&state, window));
    let (_, state, _) = swipe(state, 4, (0.0, 20.0), 5, 40_000, false);
    assert!(generation_state(&state).desktops.windows[&window].minimized);
}

/// Four fingers left take the window holding the keyboard to the next
/// desktop and go there with it: it keeps the keyboard and stands still
/// while the desktop it left slides away.
#[test]
fn four_fingers_take_the_window_along_to_the_next_desktop() {
    let _theme = choosing("paper", false);
    let mut state = click_focus_state();
    state.pointer = Point { x: 500.0, y: 450.0 };
    refresh_scene(&mut state);
    let state = woken(state, 1_000_000);
    let window = state.focused_window.expect("a focused window");
    let (_, state, _) = swipe(state, 4, (-20.0, 0.0), 5, 40_000, false);
    assert_eq!(active_virtual_desktop(&state), 1);
    assert_eq!(
        generation_state(&state).desktops.windows[&window].desktop,
        1
    );
    assert_eq!(state.focused_window, Some(window));
    assert!(shown(&state, window));
    assert_eq!(transform_of(&state, window), None, "it stands still");
}

#[test]
fn a_swipe_over_the_lock_screen_does_nothing() {
    let mut state = two_desktops();
    let _ = lock_desktop(&mut state);
    refresh_scene(&mut state);
    let (held, state, _) = swipe(state, 3, (-25.0, 0.0), 10, 20_000, false);
    assert!(held.appearance.gpu_scene.windows.is_empty());
    assert_eq!(active_virtual_desktop(&state), 0);
    let (_, state, _) = swipe(state, 3, (0.0, 30.0), 5, 40_000, false);
    assert!(open_menu_output(&state).is_none());
}

/// The exact bytes Settings' Touchpad gestures page sends, and the answers
/// it reads back. The page is another package with request types of its own,
/// so the wire is all the two share.
#[test]
fn the_requests_settings_sends_about_touchpad_gestures_are_understood() {
    let mut state = two_desktops();
    let TouchpadGesturesReply::TouchpadGestures {
        enabled,
        swipes,
        choices,
        ..
    } = gestures_request(
        &mut state,
        r#"{"operation":"query","service":"touchpad_gestures","version":1}"#,
    )
    else {
        panic!("a query is answered with the standing choice");
    };
    assert!(enabled);
    assert_eq!(
        swipes
            .iter()
            .map(|row| row.swipe.as_str())
            .collect::<Vec<_>>(),
        [
            "three-left",
            "three-right",
            "three-up",
            "three-down",
            "four-left",
            "four-right",
            "four-up",
            "four-down"
        ]
    );
    assert_eq!(swipes[0].name, "Swipe left with three fingers");
    assert_eq!(swipes[0].action, "next-desktop");
    assert_eq!(swipes[0].action_name, "Switch to the next desktop");
    assert_eq!(swipes[2].action, WINDOW_SWITCHER_ACTION);
    assert_eq!(swipes[2].action_name, "Walk the window switcher");
    assert!(swipes.iter().all(|row| row.default));
    assert_eq!(choices[0].action, "", "nothing comes first");
    assert!(choices.iter().any(|choice| choice.action == "terminal"));

    let TouchpadGesturesReply::TouchpadGestures { swipes, .. } = gestures_request(
        &mut state,
        r#"{"operation":"choose","service":"touchpad_gestures","version":1,"swipe":"three-down","action":"terminal"}"#,
    ) else {
        panic!("a choice is answered with the standing choice");
    };
    assert_eq!(swipes[3].action, "terminal");
    assert!(!swipes[3].default);
    assert_eq!(
        touchpad_gesture_preferences(&state).action(Swipe {
            fingers: 3,
            direction: ArrowDirection::Down
        }),
        "terminal"
    );

    let TouchpadGesturesReply::TouchpadGestures { swipes, .. } = gestures_request(
        &mut state,
        r#"{"operation":"choose","service":"touchpad_gestures","version":1,"swipe":"three-down"}"#,
    ) else {
        panic!("restoring is answered with the standing choice");
    };
    assert_eq!(swipes[3].action, "start-menu");
    assert!(touchpad_gesture_preferences(&state).is_default());

    for body in [
        r#"{"operation":"query","service":"touchpad_gestures","version":2}"#,
        r#"{"operation":"choose","service":"touchpad_gestures","version":1,"swipe":"five-left","action":""}"#,
        r#"{"operation":"choose","service":"touchpad_gestures","version":1,"swipe":"three-left","action":"no-such-action"}"#,
        r#"{"operation":"enable","service":"touchpad_gestures","version":1,"enabled":true,"more":1}"#,
    ] {
        assert!(
            matches!(
                gestures_request(&mut state, body),
                TouchpadGesturesReply::Unavailable { .. }
            ),
            "{body}"
        );
    }
    assert!(touchpad_gesture_preferences(&state).is_default());
}

/// A profile written before swipes worked the desktop has them on with
/// their ordinary actions, and a profile that keeps them so writes nothing
/// about them.
#[test]
fn swipe_choices_read_from_older_profiles_and_write_only_what_changed() {
    let read = |value: serde_json::Value| -> PersistentState {
        let mut value = value;
        value["hidden_bars"] = serde_json::json!([]);
        serde_json::from_value(value).unwrap()
    };
    assert!(read(serde_json::json!({})).touchpad_gestures.is_default());
    let written = serde_json::to_value(read(serde_json::json!({}))).unwrap();
    assert!(written.get("touchpad_gestures").is_none());
    let chosen = read(serde_json::json!({
        "touchpad_gestures": {"enabled": false, "actions": {"four-up": ""}}
    }));
    assert!(!chosen.touchpad_gestures.enabled);
    assert_eq!(
        chosen.touchpad_gestures.action(Swipe {
            fingers: 4,
            direction: ArrowDirection::Up
        }),
        ""
    );
}

#[test]
fn the_sheet_of_keys_lists_every_swipe_beside_what_it_does() {
    let mut state = two_desktops();
    settle_menu_catalog(&state);
    let rows = start_menu_shortcuts(&[]);
    let row = |keys: &str| {
        rows.iter()
            .find(|row| row.keys.as_deref() == Some(keys))
            .unwrap_or_else(|| panic!("a row for {keys}"))
    };
    assert_eq!(
        &*row("Swipe left with three fingers").name,
        "Switch to the next desktop"
    );
    assert_eq!(&*row("Swipe left with three fingers").detail, "Touchpad");
    assert_eq!(
        &*row("Swipe up with three fingers").name,
        "Walk the window switcher"
    );
    assert_eq!(
        &*row("Swipe up with four fingers").name,
        "Maximize or restore window"
    );

    gestures_request(
        &mut state,
        r#"{"operation":"enable","service":"touchpad_gestures","version":1,"enabled":false}"#,
    );
    settle_menu_catalog(&state);
    assert!(start_menu_shortcuts(&[])
        .iter()
        .all(|row| &*row.detail != "Touchpad"));
    // Start's rows on this thread go back to a desktop's ordinary swipes.
    settle_menu_catalog(&two_desktops());
}
