fn super_alt() -> ShortcutModifiers {
    MOD_SUPER_ALT
}

fn zoom_key(state: DesktopState, evdev_code: u32) -> DesktopState {
    let (mut state, action, consumed) = press_key(state, super_alt(), evdev_code);
    assert!(consumed, "a magnification key reaches no application");
    assert_eq!(action, DesktopAction::None);
    refresh_scene(&mut state);
    state
}

#[test]
fn super_alt_8_magnifies_the_screen_and_its_steps_stop_at_either_end() {
    let mut state = desk_state();
    refresh_scene(&mut state);
    assert_eq!(
        state.appearance.zoom_percent, None,
        "a fresh desktop is not magnified"
    );

    let mut state = zoom_key(state, ZOOM_TOGGLE_EVDEV_CODE);
    assert_eq!(state.appearance.zoom_percent, Some(200));
    for _ in 0..10 {
        state = zoom_key(state, ZOOM_IN_EVDEV_CODE);
    }
    assert_eq!(
        state.appearance.zoom_percent,
        Some(800),
        "the steps stop at the most"
    );
    for _ in 0..5 {
        state = zoom_key(state, ZOOM_OUT_EVDEV_CODE);
    }
    assert_eq!(state.appearance.zoom_percent, Some(150));
    let state = zoom_key(state, ZOOM_OUT_EVDEV_CODE);
    assert_eq!(
        state.appearance.zoom_percent, None,
        "less than the least is off"
    );
    let state = zoom_key(state, ZOOM_IN_EVDEV_CODE);
    assert_eq!(
        state.appearance.zoom_percent,
        Some(150),
        "zooming in turns it on where it was"
    );
    let state = zoom_key(state, ZOOM_TOGGLE_EVDEV_CODE);
    assert_eq!(state.appearance.zoom_percent, None);
    assert_eq!(
        persistent_state(&state).zoom.percent,
        150,
        "the level is kept while it is off"
    );
}

#[test]
fn the_lock_screen_is_magnified_too_and_settings_chooses_a_step() {
    let state = locked_state();
    let state = zoom_key(state, ZOOM_TOGGLE_EVDEV_CODE);
    assert_eq!(state.appearance.zoom_percent, Some(200));
    assert!(
        owned_generation_state(&state).locked(),
        "magnifying unlocks nothing"
    );

    use seeddesk_ui::accessibility::service::{Change, Reply, Request};
    let mut state = desk_state();
    let asked = serde_json::to_vec(&Request::new(Some(Change::Zoom {
        on: true,
        percent: 333,
    })))
    .unwrap();
    let action = handle_accessibility_service(&mut state, 8, &asked, false);
    refresh_scene(&mut state);
    assert_eq!(
        state.appearance.zoom_percent,
        Some(300),
        "the nearest step offered"
    );
    let body = service_answer(&action, 8).expect("Settings is answered");
    let Ok(Reply::Current { aids }) = serde_json::from_slice::<Reply>(&body) else {
        panic!("with where things stand");
    };
    assert!(aids.zoom);
    assert_eq!(aids.zoom_percent, 300);
}

#[test]
fn accessibility_field_intents_preserve_newer_paired_choices_and_legacy_replacements() {
    use seeddesk_ui::accessibility::service::{BounceBehavior, Change, Reply, Request, ZoomFollow};
    let change = |state: &mut DesktopState, choice: Change| {
        let request = serde_json::to_vec(&Request::new(Some(choice))).unwrap();
        let action = handle_accessibility_service(state, 81, &request, false);
        let body = service_answer(&action, 81).expect("the mutation is answered");
        let Reply::Current { aids } = serde_json::from_slice::<Reply>(&body).unwrap() else {
            panic!("a supported field intent is accepted");
        };
        aids
    };
    for on in [false, true] {
        let mut state = desk_state();
        choose_zoom(&mut state, !on, 200);
        choose_zoom_follow(&mut state, ZoomFollow::TextCaret);
        // The shortcut completes after a window's cached snapshot and before
        // that window's percentage-only request reaches the generation.
        apply_zoom_shortcut(&mut state, FixedShortcut::ZoomToggle);
        let aids = change(&mut state, Change::ZoomPercent { percent: 333 });
        assert_eq!((aids.zoom, aids.zoom_percent), (on, 300));
        assert_eq!(aids.zoom_follow, ZoomFollow::TextCaret);
        let aids = change(&mut state, Change::ZoomEnabled { on: !on });
        assert_eq!((aids.zoom, aids.zoom_percent), (!on, 300));
        assert_eq!(persistent_state(&state).zoom.percent, 300);

        // Independent writers choose the enabled state; delay-only requests
        // have no authority to undo it or change bounce behavior.
        choose_bounce_keys(&mut state, on, 300);
        choose_bounce_behavior(&mut state, BounceBehavior::EachKey);
        let aids = change(&mut state, Change::BounceDelay { delay_ms: 480 });
        assert_eq!((aids.bounce_keys, aids.bounce_delay_ms), (on, 500));
        assert_eq!(aids.bounce_behavior, BounceBehavior::EachKey);
        let aids = change(&mut state, Change::BounceEnabled { on: !on });
        assert_eq!((aids.bounce_keys, aids.bounce_delay_ms), (!on, 500));
        assert_eq!(persistent_state(&state).bounce_keys.delay_ms, 500);

        choose_slow_keys(&mut state, on, 300);
        let aids = change(&mut state, Change::SlowDelay { delay_ms: 620 });
        assert_eq!((aids.slow_keys, aids.slow_delay_ms), (on, 600));
        let aids = change(&mut state, Change::SlowEnabled { on: !on });
        assert_eq!((aids.slow_keys, aids.slow_delay_ms), (!on, 600));
        assert_eq!(persistent_state(&state).slow_keys.delay_ms, 600);

        // Existing clients still explicitly replace both fields.
        let aids = change(&mut state, Change::Zoom { on, percent: 800 });
        assert_eq!((aids.zoom, aids.zoom_percent), (on, 800));
        let aids = change(&mut state, Change::BounceKeys { on, delay_ms: 1000 });
        assert_eq!((aids.bounce_keys, aids.bounce_delay_ms), (on, 1000));
        let aids = change(&mut state, Change::SlowKeys { on, delay_ms: 1000 });
        assert_eq!((aids.slow_keys, aids.slow_delay_ms), (on, 1000));
    }
}

#[test]
fn unsupported_accessibility_intents_refuse_without_mutating_aids() {
    use seeddesk_ui::accessibility::service::Reply;
    let mut state = desk_state();
    choose_zoom(&mut state, true, 400);
    let before = accessibility_aids(&state);
    for request in [
        br#"{"service":"accessibility","version":1,"change":{"kind":"future_aid","on":false}}"#.as_slice(),
        br#"{"service":"accessibility","version":1,"change":{"kind":"zoom_percent","percent":800,"on":false}}"#,
        br#"{"service":"accessibility","version":0,"change":{"kind":"zoom_percent","percent":800}}"#,
    ] {
        let action = handle_accessibility_service(&mut state, 82, request, false);
        let body = service_answer(&action, 82).expect("unsupported requests get a refusal");
        assert!(matches!(serde_json::from_slice::<Reply>(&body).unwrap(), Reply::Unavailable { .. }));
        assert_eq!(accessibility_aids(&state), before);
    }
}

#[test]
fn slow_delay_intent_preserves_a_held_key_until_it_counts_and_disabling_retires_it() {
    use seeddesk_ui::accessibility::service::{Change, Request};
    use ShortcutKeyState::Pressed;
    let began = fixed_keyboard_clock();
    let mut state = desk_state();
    choose_slow_keys(&mut state, false, 600);
    choose_slow_keys(&mut state, true, 600);
    let (mut state, consumed) = key_at(state, 30, Pressed, 0);
    assert!(consumed);
    let request =
        serde_json::to_vec(&Request::new(Some(Change::SlowDelay { delay_ms: 1000 }))).unwrap();
    handle_accessibility_service(&mut state, 83, &request, false);
    fix_keyboard_clock(began + Duration::from_millis(1000));
    let (mut state, action) = ring_wake(state, 1_000_000);
    assert!(
        delivers(&action, 30),
        "changing only the delay keeps the held key"
    );
    let (next, consumed) = key_at(state, 48, Pressed, 1000);
    state = next;
    assert!(consumed);
    let request =
        serde_json::to_vec(&Request::new(Some(Change::SlowEnabled { on: false }))).unwrap();
    handle_accessibility_service(&mut state, 84, &request, false);
    fix_keyboard_clock(began + Duration::from_millis(2000));
    let (_, action) = ring_wake(state, 1_000_000);
    assert!(
        !delivers(&action, 48),
        "an explicit disable retires the pending key"
    );
}

#[test]
fn zoom_follow_choice_survives_old_preferences_shortcuts_and_settings_amount_changes() {
    use seeddesk_ui::accessibility::service::{Change, Request, ZoomFollow, ZoomTracking};
    let old: ZoomChoice = serde_json::from_str(r#"{"on":true,"percent":300}"#).unwrap();
    assert_eq!(old.follow, ZoomFollow::Pointer);
    let mut state = desk_state();
    choose_zoom_follow(&mut state, ZoomFollow::KeyboardFocus);
    choose_zoom(&mut state, true, 200);
    apply_zoom_shortcut(&mut state, FixedShortcut::ZoomIn);
    assert_eq!(
        persistent_state(&state).zoom.follow,
        ZoomFollow::KeyboardFocus
    );
    let request = Request::new(Some(Change::Zoom {
        on: true,
        percent: 400,
    }));
    handle_accessibility_service(&mut state, 9, &serde_json::to_vec(&request).unwrap(), false);
    assert_eq!(
        accessibility_aids(&state).zoom_follow,
        ZoomFollow::KeyboardFocus
    );
    choose_zoom(&mut state, false, 400);
    assert_eq!(zoom_target(&state).tracking, ZoomTracking::Disabled);
    assert_eq!(
        persistent_state(&state).zoom.follow,
        ZoomFollow::KeyboardFocus
    );
    choose_zoom(&mut state, true, 400);
    assert_eq!(zoom_target(&state).tracking, ZoomTracking::Unavailable);
}

#[test]
fn zoom_follows_the_actual_shell_focus_and_retires_offscreen_geometry() {
    use seeddesk_ui::accessibility::service::{ZoomFollow, ZoomTracking};
    let mut state = desk_state();
    choose_zoom(&mut state, true, 200);
    choose_zoom_follow(&mut state, ZoomFollow::KeyboardFocus);
    let area = rect(50, 30, 30, 22);
    update_generation_state(&mut state, |generation| {
        generation.shell_focus = Some(ShellFocus {
            outline: Some(SceneRect::from_logical(area)),
            ..ShellFocus::default()
        })
    });
    assert_eq!(zoom_target(&state).anchor, Some(area));
    assert_eq!(zoom_target(&state).tracking, ZoomTracking::Following);
    state.outputs.clear();
    assert_eq!(zoom_target(&state).anchor, None);
    assert_eq!(zoom_target(&state).tracking, ZoomTracking::Offscreen);
    choose_zoom_follow(&mut state, ZoomFollow::Pointer);
    assert_eq!(zoom_target(&state).anchor, None);
    assert_eq!(zoom_target(&state).tracking, ZoomTracking::Pointer);
}

#[test]
fn zoom_follows_the_current_shell_caret_and_forgets_a_closed_field() {
    use seeddesk_ui::accessibility::service::{ZoomFollow, ZoomTracking};
    let (mut state, input) = local_search_fixture();
    assert!(
        state.focused_window.is_some(),
        "the shell field supersedes the retained native focus"
    );
    choose_zoom(&mut state, true, 200);
    choose_zoom_follow(&mut state, ZoomFollow::TextCaret);
    let cursor = input.context.cursor_rectangle;
    let output = state.outputs[input.output];
    assert_eq!(
        zoom_target(&state).anchor,
        Some(rect(
            output.x + cursor.x,
            output.y + cursor.y,
            cursor.width.max(1),
            cursor.height
        ))
    );
    update_generation_state(&mut state, |generation| generation.menu_output = None);
    settle_shell_text_input(&state);
    assert_eq!(zoom_target(&state).anchor, None);
    assert_eq!(zoom_target(&state).tracking, ZoomTracking::Unavailable);
}

/// One key at `millis` on the keyboard's own clock, through the path the
/// request loop answers it on.
fn key_at(
    state: DesktopState,
    evdev_code: u32,
    key_state: ShortcutKeyState,
    millis: u64,
) -> (DesktopState, bool) {
    key_with(state, MOD_NONE, evdev_code, key_state, millis)
}

fn key_with(
    mut state: DesktopState,
    modifiers: ShortcutModifiers,
    evdev_code: u32,
    key_state: ShortcutKeyState,
    millis: u64,
) -> (DesktopState, bool) {
    state.keyboard.timestamp_millis = millis;
    // A real broker request carries both the stroke snapshot and the current
    // routing modifiers. Later wake-ups observe the latter after key policy.
    state.input_routing.modifiers = modifiers;
    let key = key_press(evdev_code).mods(modifiers).key_state(key_state);
    let (state, _, consumed) = expect_key(answer_with_reader(
        BrokerRequest::Key {
            state,
            key,
            source: KeyInputSource::Physical,
        },
        &desktop_policy(),
    ));
    (state, consumed)
}

#[test]
fn bounce_keys_hold_back_a_press_that_comes_too_soon_and_its_release() {
    use ShortcutKeyState::{Pressed, Released};
    const A: u32 = 30;
    const B: u32 = 48;
    const SHIFT: u32 = 42;
    let state = desk_state();
    let (state, consumed) = key_at(state, A, Pressed, 1_000);
    assert!(!consumed, "bounce keys are off by default");
    let (mut state, _) = key_at(state, A, Released, 1_050);
    choose_bounce_keys(&mut state, true, 480);
    assert_eq!(
        persistent_state(&state).bounce_keys.delay_ms,
        500,
        "the nearest moment offered"
    );

    let (state, consumed) = key_at(state, A, Pressed, 2_000);
    assert!(!consumed, "a press long after the last release is a press");
    let (state, consumed) = key_at(state, A, Released, 2_100);
    assert!(!consumed);
    let (state, consumed) = key_at(state, A, Pressed, 2_400);
    assert!(
        consumed,
        "the same key again within half a second is a bounce"
    );
    let (state, consumed) = key_at(state, A, Released, 2_450);
    assert!(consumed, "and so is its release");
    let (state, consumed) = key_at(state, A, Pressed, 2_700);
    assert!(!consumed, "a bounce's release is not one to measure from");
    let (state, _) = key_at(state, A, Released, 2_750);
    let (state, consumed) = key_at(state, B, Pressed, 2_760);
    assert!(!consumed, "another key is never a bounce of the first");
    let (state, _) = key_at(state, B, Released, 2_800);
    let (state, consumed) = key_at(state, SHIFT, Pressed, 2_810);
    assert!(!consumed);
    let (state, _) = key_at(state, SHIFT, Released, 2_820);
    let (_, consumed) = key_at(state, SHIFT, Pressed, 2_830);
    assert!(!consumed, "a modifier is never held back");
}

/// Whether an answer hands the broker back the press of `evdev_code`.
fn delivers(action: &DesktopAction, evdev_code: u32) -> bool {
    let mut visit = vec![action];
    while let Some(action) = visit.pop() {
        match action {
            DesktopAction::DeliverHeldKey {
                evdev_code: code, ..
            } if *code == evdev_code => {
                return true;
            }
            DesktopAction::Batch { actions } => visit.extend(actions.iter()),
            _ => {}
        }
    }
    false
}

#[test]
fn slow_keys_count_a_key_held_long_enough_and_hand_its_press_to_the_program() {
    use ShortcutKeyState::{Pressed, Released};
    const A: u32 = 30;
    let began = fixed_keyboard_clock();
    let at = |millis: u64| fix_keyboard_clock(began + Duration::from_millis(millis));
    let mut state = desk_state();
    choose_slow_keys(&mut state, true, 620);
    refresh_scene(&mut state);
    assert!(state.input_access.slow_keys, "the broker is told");
    assert_eq!(persistent_state(&state).slow_keys.delay_ms, 600);

    let (state, consumed) = key_at(state, A, Pressed, 0);
    assert!(consumed, "a press is kept until it counts");
    at(200);
    let (state, consumed) = key_at(state, A, Released, 200);
    assert!(consumed, "and so is the release of one that never counted");
    at(2_000);
    let (state, action) = ring_wake(state, 1_800_000);
    assert!(!delivers(&action, A));

    let (state, consumed) = key_at(state, A, Pressed, 2_000);
    assert!(consumed);
    at(2_300);
    let (state, action) = ring_wake(state, 300_000);
    assert!(!delivers(&action, A), "not yet");
    at(2_600);
    let (state, action) = ring_wake(state, 300_000);
    assert!(delivers(&action, A), "held long enough: {action:?}");
    let (state, consumed) = key_at(state, A, Released, 2_700);
    assert!(!consumed, "its release goes where its press went");

    let super_alt = MOD_SUPER_ALT;
    let (state, consumed) = key_with(state, super_alt, ZOOM_TOGGLE_EVDEV_CODE, Pressed, 3_000);
    assert!(consumed);
    assert_eq!(state.input_routing.modifiers, super_alt);
    assert_eq!(
        held_modifiers(),
        super_alt,
        "the held shortcut context survives its policy call"
    );
    at(3_700);
    let (mut state, action) = ring_wake(state, 700_000);
    assert!(!delivers(&action, ZOOM_TOGGLE_EVDEV_CODE));
    refresh_scene(&mut state);
    assert_eq!(
        state.appearance.zoom_percent,
        Some(200),
        "Super+Alt+8 counted"
    );
}

#[test]
fn sticky_keys_are_declared_to_the_broker_and_a_lone_super_opens_no_menu() {
    use ShortcutKeyState::{Pressed, Released};
    let mut state = desk_state();
    choose_sticky_keys(&mut state, true);
    refresh_scene(&mut state);
    assert!(state.input_access.sticky_keys);
    let super_held = MOD_SUPER;
    let (state, _) = key_with(state, super_held, LEFT_SUPER_EVDEV_CODE, Pressed, 0);
    let (state, _) = key_with(state, MOD_NONE, LEFT_SUPER_EVDEV_CODE, Released, 50);
    assert!(
        open_menu_output(&state).is_none(),
        "with sticky keys a lone Super is the next key's Super"
    );
}

#[test]
fn slow_keys_reject_a_brief_neighbor_without_forgetting_the_sustained_hold() {
    use ShortcutKeyState::{Pressed, Released};
    let began = fixed_keyboard_clock();
    let mut state = desk_state();
    choose_slow_keys(&mut state, true, 600);
    let (state, _) = key_at(state, 30, Pressed, 0);
    fix_keyboard_clock(began + Duration::from_millis(200));
    let (state, _) = key_at(state, 31, Pressed, 200);
    fix_keyboard_clock(began + Duration::from_millis(300));
    let (state, consumed) = key_at(state, 31, Released, 300);
    assert!(consumed);
    fix_keyboard_clock(began + Duration::from_millis(600));
    let (state, action) = ring_wake(state, 300_000);
    assert!(
        delivers(&action, 30),
        "the intended hold accepts at its original deadline"
    );
    assert!(!delivers(&action, 31));
    let (state, consumed) = key_at(state, 30, Released, 1200);
    assert!(!consumed, "only the accepted hold owes a release");
    let (_, action) = ring_wake(state, 600_000);
    assert!(!delivers(&action, 30) && !delivers(&action, 31));
}

#[test]
fn slow_keys_keep_concurrent_holds_in_press_order_without_restarting_duplicates() {
    use ShortcutKeyState::{Pressed, Released};
    let began = fixed_keyboard_clock();
    let mut state = desk_state();
    choose_slow_keys(&mut state, true, 600);
    let (state, _) = key_at(state, 31, Pressed, 0);
    let (state, _) = key_at(state, 30, Pressed, 0);
    fix_keyboard_clock(began + Duration::from_millis(200));
    let (state, _) = key_at(state, 31, Pressed, 200);
    fix_keyboard_clock(began + Duration::from_millis(600));
    let (state, action) = ring_wake(state, 400_000);
    assert!(delivers(&action, 31));
    assert!(
        !delivers(&action, 30),
        "equal deadlines retain physical press order"
    );
    let (state, action) = ring_wake(state, MIN_DESKTOP_WAKE_MICROS);
    assert!(delivers(&action, 30));
    let (state, consumed) = key_at(state, 30, Released, 601);
    assert!(!consumed);
    let (_, consumed) = key_at(state, 31, Released, 601);
    assert!(!consumed);
}

#[test]
fn slow_keys_retire_pending_holds_when_their_recipient_or_keymap_changes() {
    for change in 0..5 {
        let began = fixed_keyboard_clock();
        let mut state = click_focus_state();
        choose_slow_keys(&mut state, false, 600);
        choose_slow_keys(&mut state, true, 600);
        let (mut state, _) = key_at(state, 30, ShortcutKeyState::Pressed, 0);
        match change {
            0 => {
                let recipient = state.focused_window;
                state.focused_window = state
                    .windows
                    .iter()
                    .find(|window| {
                        Some(window.id) != recipient && window.mapped && window.presentation.shown
                    })
                    .map(|window| window.id);
                assert!(state.focused_window.is_some());
                assert_ne!(state.focused_window, recipient);
            }
            1 => state.keyboard.epoch += 1,
            2 => state.keyboard.group += 1,
            3 => {
                state = tap_super(state);
            }
            _ => state.keyboard_delivery_state.epoch += 1,
        }
        fix_keyboard_clock(began + Duration::from_millis(700));
        let (state, action) = ring_wake(state, 700_000);
        assert!(
            !delivers(&action, 30),
            "context change {change} retires the hold"
        );
        assert!(held_key().is_none());
        let (_, consumed) = key_at(state, 30, ShortcutKeyState::Released, 700);
        assert!(consumed);
        reset_menu_session();
    }
}

#[test]
fn slow_keys_start_navigation_repeat_at_acceptance_on_the_declared_schedule() {
    use ShortcutKeyState::{Pressed, Released};
    for repeat_enabled in [true, false] {
        let began = fixed_keyboard_clock();
        set_held_key(None);
        let mut state = tap_super(click_focus_state());
        choose_slow_keys(&mut state, false, 600);
        choose_slow_keys(&mut state, true, 600);
        if !repeat_enabled {
            update_persistent_state(&mut state, |persistent| {
                persistent.key_repeat = Some(KeyRepeatPolicy::Disabled);
            });
        }
        let initial = menu_session().selected;
        let (state, _, consumed) = key_event(state, key_press(DOWN_EVDEV_CODE).key_state(Pressed));
        assert!(consumed);
        assert_eq!(
            menu_session().selected,
            initial,
            "nothing navigates before acceptance"
        );
        fix_keyboard_clock(began + Duration::from_millis(600));
        let (state, action) = ring_wake(state, 600_000);
        assert!(!delivers(&action, DOWN_EVDEV_CODE));
        assert_eq!(menu_session().selected, initial + 1);
        assert_eq!(held_key().is_some(), repeat_enabled);
        fix_keyboard_clock(began + Duration::from_millis(1199));
        let (state, _) = ring_wake(state, 599_000);
        assert_eq!(
            menu_session().selected,
            initial + 1,
            "the Slow wait creates no repeat debt"
        );
        fix_keyboard_clock(began + Duration::from_millis(1200));
        let (state, _) = ring_wake(state, 1_000);
        assert_eq!(
            menu_session().selected,
            initial + if repeat_enabled { 2 } else { 1 }
        );
        let (state, _) = key_at(state, DOWN_EVDEV_CODE, Released, 1200);
        assert!(held_key().is_none(), "release ends repeat immediately");
        let selected = menu_session().selected;
        fix_keyboard_clock(began + Duration::from_secs(10));
        let (_, _) = ring_wake(state, 8_800_000);
        assert_eq!(menu_session().selected, selected);
        reset_menu_session();
    }
}

#[test]
fn slow_sticky_shell_acceptance_acknowledges_the_original_stroke_after_filtering() {
    for sticky_keys in [false, true] {
        let began = fixed_keyboard_clock();
        let mut state = type_query(tap_super(click_focus_state()), "ab");
        choose_sticky_keys(&mut state, sticky_keys);
        choose_slow_keys(&mut state, true, 600);
        let send = |state, serial, code, direction| {
            let key = key_press(code).key_state(direction).with_serial(serial);
            let (state, action, consumed) = expect_key(answer_with_reader(
                BrokerRequest::Key {
                    state,
                    key,
                    source: seeddesk_core::desktop_protocol::KeyInputSource::Physical,
                },
                &desktop_policy(),
            ));
            (state, action, consumed)
        };
        let (state, action, consumed) =
            send(state, 41, BACKSPACE_EVDEV_CODE, ShortcutKeyState::Pressed);
        assert!(consumed);
        assert_eq!(
            action,
            DesktopAction::None,
            "a pending press acknowledges nothing"
        );
        fix_keyboard_clock(began + Duration::from_millis(100));
        let (state, _, _) = send(state, 42, 30, ShortcutKeyState::Pressed);
        let (state, action, _) = send(state, 42, 30, ShortcutKeyState::Released);
        assert_eq!(
            action,
            DesktopAction::None,
            "a rejected neighbor acknowledges nothing"
        );
        fix_keyboard_clock(began + Duration::from_millis(600));
        let (state, action) = ring_wake(state, 500_000);
        assert_eq!(
            menu_session().query(),
            "a",
            "the accepted key was consumed by the shell"
        );
        assert!(!delivers(&action, BACKSPACE_EVDEV_CODE));
        fn accepted(action: &DesktopAction) -> bool {
            match action {
                DesktopAction::AcceptKey {
                    evdev_code: BACKSPACE_EVDEV_CODE,
                    press_serial: 41,
                } => true,
                DesktopAction::Batch { actions } => actions.iter().any(accepted),
                _ => false,
            }
        }
        assert!(accepted(&action), "{action:?}");
        let (_, _, _) = send(state, 41, BACKSPACE_EVDEV_CODE, ShortcutKeyState::Released);
        reset_menu_session();
    }
}

struct KeypadPointer {
    moves: Vec<(f64, f64)>,
    buttons: Vec<(u32, bool)>,
}

fn keypad_pointer(action: &DesktopAction) -> KeypadPointer {
    let mut moves = Vec::new();
    let mut buttons = Vec::new();
    let mut visit = vec![action];
    while let Some(action) = visit.pop() {
        match action {
            DesktopAction::MovePointerByKeys { dx, dy } => moves.push((*dx, *dy)),
            DesktopAction::PointerButtonByKeys {
                button, pressed, ..
            } => {
                buttons.push((*button, *pressed));
            }
            // Visited in order, so the buttons come out as they were asked.
            DesktopAction::Batch { actions } => visit.extend(actions.iter().rev()),
            _ => {}
        }
    }
    KeypadPointer { moves, buttons }
}

fn keypad(
    state: DesktopState,
    evdev_code: u32,
    pressed: bool,
) -> (DesktopState, DesktopAction, bool) {
    let key = key_press(evdev_code).key_state(if pressed {
        ShortcutKeyState::Pressed
    } else {
        ShortcutKeyState::Released
    });
    let (state, action, consumed) = expect_key(answer_with_reader(
        BrokerRequest::Key {
            state,
            key,
            source: KeyInputSource::Physical,
        },
        &desktop_policy(),
    ));
    (state, action, consumed)
}

#[test]
fn mouse_keys_move_the_pointer_faster_the_longer_a_key_is_held_and_press_its_buttons() {
    const KP6: u32 = 77;
    const KP5: u32 = 76;
    const KP_MINUS: u32 = 74;
    const KP_ENTER: u32 = 96;
    let began = fixed_keyboard_clock();
    let at = |millis: u64| fix_keyboard_clock(began + Duration::from_millis(millis));
    let mut state = desk_state();
    let (_, _, consumed) = keypad(state.clone(), KP6, true);
    assert!(!consumed, "the keypad is a keypad until mouse keys are on");
    choose_mouse_keys(&mut state, true);
    refresh_scene(&mut state);
    assert!(state.input_access.mouse_keys, "the broker is told");

    let (state, action, consumed) = keypad(state, KP6, true);
    assert!(consumed, "the keypad reaches no program");
    assert_eq!(
        keypad_pointer(&action).moves,
        [(1.0, 0.0)],
        "a tap moves the pointer by one"
    );
    at(100);
    let (state, early) = ring_wake(state, 100_000);
    at(1_600);
    let (state, _) = ring_wake(state, 1_500_000);
    at(1_700);
    let (state, late) = ring_wake(state, 100_000);
    let early = keypad_pointer(&early).moves;
    let late = keypad_pointer(&late).moves;
    assert_eq!(early.len(), 1);
    assert_eq!(late.len(), 1);
    assert!(
        early[0].0 > 0.0 && early[0].1 == 0.0,
        "rightwards: {early:?}"
    );
    assert!(
        late[0].0 > 4.0 * early[0].0,
        "held, it gathers speed: {early:?} then {late:?}"
    );
    let (state, _, _) = keypad(state, KP6, false);
    at(1_800);
    let (state, after) = ring_wake(state, 100_000);
    assert!(keypad_pointer(&after).moves.is_empty(), "let go, it stops");

    let (state, action, _) = keypad(state, KP5, true);
    assert_eq!(
        keypad_pointer(&action).buttons,
        [(272, true), (272, false)],
        "5 clicks the left button"
    );
    let (state, _, _) = keypad(state, KP5, false);
    let (state, _, _) = keypad(state, KP_MINUS, true);
    let (state, _, _) = keypad(state, KP_MINUS, false);
    let (state, action, _) = keypad(state, KP5, true);
    assert_eq!(
        keypad_pointer(&action).buttons,
        [(273, true), (273, false)],
        "- chose the right"
    );
    let (state, _, _) = keypad(state, KP5, false);
    let (_, _, consumed) = keypad(state, KP_ENTER, true);
    assert!(!consumed, "Enter still reaches the program");
}

/// The key presses an answer's pointer buttons carry, presses and releases in
/// order.
fn keypad_key_presses(action: &DesktopAction) -> Vec<Option<u64>> {
    match action {
        DesktopAction::PointerButtonByKeys { key_press, .. } => vec![*key_press],
        DesktopAction::Batch { actions } => actions.iter().flat_map(keypad_key_presses).collect(),
        _ => Vec::new(),
    }
}

#[test]
fn a_keypad_click_carries_its_keys_press_number_when_slow_keys_delay_it_too() {
    const KP5: u32 = 76;
    let began = fixed_keyboard_clock();
    let mut state = desk_state();
    choose_mouse_keys(&mut state, true);
    refresh_scene(&mut state);
    request_began(None, Some(7));
    let (state, action, _) = keypad(state, KP5, true);
    assert_eq!(keypad_key_presses(&action), [Some(7), None]);
    request_began(None, None);
    let (mut state, _, _) = keypad(state, KP5, false);

    // Counted by a request carrying a later press of something else, the key
    // is still as old as its own press.
    choose_slow_keys(&mut state, true, 300);
    request_began(None, Some(8));
    let (state, action, consumed) = keypad(state, KP5, true);
    assert!(consumed);
    assert!(keypad_key_presses(&action).is_empty());
    fix_keyboard_clock(began + Duration::from_secs(1));
    request_began(None, Some(9));
    let (state, action) = ring_wake(state, 1_000_000);
    assert_eq!(keypad_key_presses(&action), [Some(8), None]);
    request_began(None, None);
    let _ = keypad(state, KP5, false);
}

#[test]
fn locking_retires_a_printable_key_still_waiting_under_slow_keys() {
    let began = fixed_keyboard_clock();
    let mut state = open_menu(click_focus_state());
    choose_slow_keys(&mut state, true, 600);
    let key = key_press(30).with_text('a');
    let (state, action, consumed) = expect_key(answer_with_reader(
        BrokerRequest::Key {
            state,
            key,
            source: KeyInputSource::Physical,
        },
        &desktop_policy(),
    ));
    assert!(consumed);
    assert_eq!(action, DesktopAction::None);
    fix_keyboard_clock(began + Duration::from_millis(100));
    let position = menu_footer_center("Lock");
    let (state, action) = press_at(state, position.x, position.y);
    assert_eq!(action, DesktopAction::None);
    assert!(owned_generation_state(&state).locked());
    fix_keyboard_clock(began + Duration::from_millis(700));
    let (state, action) = ring_wake(state, 600_000);
    assert_eq!(lock_secret_length(), 0);
    assert_eq!(
        action,
        DesktopAction::None,
        "the old key starts no authentication"
    );
    assert!(lock_of(&state).checking.is_none());
    let (_, consumed) = key_at(state, 30, ShortcutKeyState::Released, 700);
    assert!(consumed, "the cancelled press's release reaches nothing");
}

#[test]
fn a_modified_mouse_key_release_stops_its_direction_and_wakes() {
    let began = fixed_keyboard_clock();
    let mut state = desk_state();
    choose_mouse_keys(&mut state, true);
    let (state, _, consumed) = keypad(state, 77, true);
    assert!(consumed);
    let ctrl = MOD_CTRL;
    let (state, _) = key_with(state, ctrl, 29, ShortcutKeyState::Pressed, 0);
    let (state, consumed) = key_with(state, ctrl, 77, ShortcutKeyState::Released, 0);
    assert!(
        consumed,
        "a direction claimed by mouse keys always ends on release"
    );
    let (mut state, _) = key_at(state, 29, ShortcutKeyState::Released, 0);
    state.wake_after_micros = None;
    settle_mouse_keys(&mut state);
    assert_eq!(state.wake_after_micros, None);
    let (state, _, _) = keypad(state, 80, true);
    fix_keyboard_clock(began + Duration::from_millis(100));
    let (state, action) = ring_wake(state, 100_000);
    let moves = keypad_pointer(&action).moves;
    assert_eq!(moves.len(), 1);
    assert!(
        moves[0].0 == 0.0 && moves[0].1 > 0.0,
        "KP2 moves straight down: {moves:?}"
    );
    let (mut state, _, _) = keypad(state, 80, false);
    state.wake_after_micros = None;
    settle_mouse_keys(&mut state);
    assert_eq!(
        state.wake_after_micros, None,
        "released directions request no keypad wake"
    );
    fix_keyboard_clock(began + Duration::from_millis(200));
    let (state, action) = ring_wake(state, 100_000);
    assert!(keypad_pointer(&action).moves.is_empty());
    let (_, consumed) = key_with(state, ctrl, 77, ShortcutKeyState::Pressed, 200);
    assert!(
        !consumed,
        "a new modified press still reaches the application"
    );
}

#[test]
fn bounce_keys_choose_last_release_or_each_keys_own_release() {
    use seeddesk_ui::accessibility::service::{BounceBehavior, Change, Reply, Request};
    use ShortcutKeyState::{Pressed, Released};
    for (behavior, suppressed) in [
        (BounceBehavior::LastReleased, false),
        (BounceBehavior::EachKey, true),
    ] {
        let state = desk_state();
        let (mut state, _) = key_at(state, 30, ShortcutKeyState::Released, 0);
        choose_bounce_keys(&mut state, true, 500);
        let body =
            serde_json::to_vec(&Request::new(Some(Change::BounceBehavior { behavior }))).unwrap();
        let answer = handle_accessibility_service(&mut state, 19, &body, false);
        let Reply::Current { aids } =
            serde_json::from_slice::<Reply>(&service_answer(&answer, 19).unwrap()).unwrap()
        else {
            panic!("current choices");
        };
        assert_eq!(aids.bounce_behavior, behavior);
        let saved = serde_json::to_value(persistent_state(&state)).unwrap();
        let restored: PersistentState = serde_json::from_value(saved).unwrap();
        assert_eq!(restored.bounce_keys.behavior, behavior);
        let (state, _) = key_at(state, 30, Pressed, 900);
        let (state, _) = key_at(state, 30, Released, 1000);
        let (state, consumed) = key_at(state, 48, Pressed, 1050);
        assert!(!consumed);
        let (state, _) = key_at(state, 48, Released, 1100);
        let (state, consumed) = key_at(state, 30, Pressed, 1200);
        assert_eq!(consumed, suppressed);
        let (state, consumed) = key_at(state, 30, Released, 1250);
        assert_eq!(consumed, suppressed);
        let (_, consumed) = key_at(state, 30, Pressed, 1500);
        assert_eq!(
            consumed, !suppressed,
            "a swallowed release does not restart the delay"
        );
    }
    let legacy: BounceKeys = serde_json::from_str(r#"{"on":true,"delay_ms":500}"#).unwrap();
    assert_eq!(legacy.behavior, BounceBehavior::LastReleased);
}

#[test]
fn bounce_keys_preserve_suppressed_releases_across_exempt_keys() {
    use seeddesk_ui::accessibility::service::BounceBehavior;
    use ShortcutKeyState::{Pressed, Released};
    for behavior in [BounceBehavior::LastReleased, BounceBehavior::EachKey] {
        for exempt in [29, 42, 54, 56, 58, 69, 97, 100, 125, 126, 200] {
            let state = desk_state();
            let (mut state, _) = key_at(state, 30, ShortcutKeyState::Released, 0);
            choose_bounce_keys(&mut state, true, 500);
            choose_bounce_behavior(&mut state, behavior);
            let mut send = |code, direction, millis, broker_owned| {
                state.keyboard.timestamp_millis = millis;
                bounced(
                    &state,
                    &KeyPress {
                        press_serial: 0,
                        physical_modifiers: None,
                        remote: false,
                        keysym: 0,
                        other_modifiers: false,
                        evdev_code: code,
                        state: direction,
                        broker_owned,
                        modifiers: MOD_NONE,
                        text: None,
                    },
                )
            };
            assert!(!send(30, Pressed, 900, false));
            assert!(!send(30, Released, 1000, false));
            assert!(send(30, Pressed, 1100, false));
            assert!(!send(exempt, Pressed, 1150, exempt == 200));
            assert!(!send(exempt, Released, 1200, exempt == 200));
            assert!(
                send(30, Released, 1300, false),
                "the suppressed press keeps its paired release"
            );
            assert_eq!(
                send(30, Pressed, 1400, false),
                behavior == BounceBehavior::EachKey
            );
        }
        // A modifier press between "a" and "A" ends LastReleased's
        // consecutive-key history without forgetting each key's own release.
        let (mut state, _) = key_at(desk_state(), 30, Released, 0);
        choose_bounce_keys(&mut state, true, 500);
        choose_bounce_behavior(&mut state, behavior);
        let (state, consumed) = key_at(state, 30, Pressed, 900);
        assert!(!consumed);
        let (state, consumed) = key_at(state, 30, Released, 1000);
        assert!(!consumed);
        let (state, consumed) = key_at(state, 42, Pressed, 1050);
        assert!(!consumed);
        let (state, consumed) = key_at(state, 30, Pressed, 1100);
        assert_eq!(consumed, behavior == BounceBehavior::EachKey);
        let (_, consumed) = key_at(state, 30, Released, 1150);
        assert_eq!(consumed, behavior == BounceBehavior::EachKey);
    }
}

#[test]
fn each_key_bounce_delay_uses_the_boundary_and_retains_history_for_a_longer_choice() {
    use seeddesk_ui::accessibility::service::{BounceBehavior, BOUNCE_DELAYS_MS};
    use ShortcutKeyState::{Pressed, Released};
    for delay in BOUNCE_DELAYS_MS {
        let state = desk_state();
        let (mut state, _) = key_at(state, 30, ShortcutKeyState::Released, 0);
        choose_bounce_keys(&mut state, true, delay);
        choose_bounce_behavior(&mut state, BounceBehavior::EachKey);
        let (state, _) = key_at(state, 30, Pressed, 1000);
        let (state, _) = key_at(state, 30, Released, 1100);
        let (state, consumed) = key_at(state, 30, Pressed, 1100 + u64::from(delay) - 1);
        assert!(consumed);
        let (state, consumed) = key_at(state, 30, Released, 1100 + u64::from(delay));
        assert!(consumed);
        let (_, consumed) = key_at(state, 30, Pressed, 1100 + u64::from(delay));
        assert!(!consumed, "the exact boundary is accepted");
    }
    let state = desk_state();
    let (mut state, _) = key_at(state, 30, ShortcutKeyState::Released, 0);
    choose_bounce_keys(&mut state, true, 300);
    choose_bounce_behavior(&mut state, BounceBehavior::EachKey);
    let (state, _) = key_at(state, 30, Released, 1000);
    let (mut state, _) = key_at(state, 48, Released, 1500);
    choose_bounce_keys(&mut state, true, 1000);
    let (mut state, consumed) = key_at(state, 30, Pressed, 1600);
    assert!(consumed);
    let (next, _) = key_at(state, 30, Released, 1700);
    state = next;
    choose_bounce_keys(&mut state, false, 1000);
    let (mut state, consumed) = key_at(state, 30, Pressed, 1750);
    assert!(!consumed);
    choose_bounce_keys(&mut state, true, 1000);
    let (_, consumed) = key_at(state, 30, Pressed, 1800);
    assert!(!consumed, "turning the aid off resets transient history");
}

#[test]
fn mouse_keys_dot_releases_the_drag_after_the_chosen_button_changes() {
    let mut state = desk_state();
    choose_mouse_keys(&mut state, false);
    choose_mouse_keys(&mut state, true);
    let (state, action, _) = keypad(state, 82, true);
    assert_eq!(keypad_pointer(&action).buttons, [(272, true)]);
    let (state, _, _) = keypad(state, 82, false);
    let (state, _, _) = keypad(state, 74, true);
    let (state, _, _) = keypad(state, 74, false);
    let (_, action, consumed) = keypad(state, 83, true);
    assert!(consumed);
    assert_eq!(
        keypad_pointer(&action).buttons,
        [(272, false), (274, false), (273, false)]
    );
}

#[test]
fn turning_mouse_keys_off_releases_every_keypad_button() {
    use seeddesk_ui::accessibility::service::{Change, Request};
    let mut state = desk_state();
    choose_mouse_keys(&mut state, false);
    choose_mouse_keys(&mut state, true);
    let (state, _, _) = keypad(state, 82, true);
    let (mut state, _, _) = keypad(state, 82, false);
    let body = serde_json::to_vec(&Request::new(Some(Change::MouseKeys { on: false }))).unwrap();
    let action = handle_accessibility_service(&mut state, 21, &body, false);
    assert!(service_answer(&action, 21).is_some());
    assert!(!persistent_state(&state).mouse_keys);
    assert_eq!(
        keypad_pointer(&action).buttons,
        [(272, false), (274, false), (273, false)]
    );
}

#[test]
fn zoom_native_geometry_follows_only_the_current_owner_and_protection_retires_observation() {
    use seeddesk_core::desktop_protocol::{DesktopTargetGeometry, TargetGeometry};
    use seeddesk_ui::accessibility::service::{ZoomFollow, ZoomTracking};
    let mut state = click_focus_state();
    let area = rect(50, 30, 20, 22);
    state.target_geometry = DesktopTargetGeometry {
        window: state.focused_window,
        target: Some("actual-field".into()),
        revision: 1,
        focus: TargetGeometry::Rectangle { rectangle: area },
        caret: TargetGeometry::Rectangle { rectangle: area },
        caret_sensitive: false,
        focused_caret_sensitive: false,
        host_card_shown: false,
        private_areas: Vec::new(),
    };
    choose_zoom(&mut state, true, 200);
    choose_zoom_follow(&mut state, ZoomFollow::TextCaret);
    settle_zoom_target(&mut state);
    assert_eq!(state.appearance.zoom_anchor, Some(area));
    assert!(state.appearance.observe_target_geometry);
    state.focused_window = Some(2);
    assert_eq!(zoom_target(&state).tracking, ZoomTracking::Unavailable);
    update_generation_state(&mut state, |generation| {
        generation.lock = Some(Lock::default())
    });
    settle_zoom_target(&mut state);
    assert!(!state.appearance.observe_target_geometry);
    assert_eq!(state.appearance.zoom_anchor, None);
}

#[test]
fn zoom_on_a_native_row_wider_than_the_view_follows_the_rows_start() {
    use seeddesk_core::desktop_protocol::{DesktopTargetGeometry, TargetGeometry};
    use seeddesk_ui::accessibility::service::{ZoomFollow, ZoomTracking};
    let mut state = click_focus_state();
    let output = state.outputs[0];
    // A focused form row across the whole display, as Settings reports one
    // in a maximized window: its radio and words stand at its left.
    let row = rect(output.x, output.y + 40, output.width, 30);
    state.target_geometry = DesktopTargetGeometry {
        window: state.focused_window,
        target: Some("page-0-zoom-follow-focus".into()),
        revision: 1,
        focus: TargetGeometry::Rectangle { rectangle: row },
        caret: TargetGeometry::Unavailable,
        caret_sensitive: false,
        focused_caret_sensitive: false,
        host_card_shown: false,
        private_areas: Vec::new(),
    };
    choose_zoom(&mut state, true, 200);
    choose_zoom_follow(&mut state, ZoomFollow::KeyboardFocus);
    settle_zoom_target(&mut state);
    assert_eq!(zoom_target(&state).tracking, ZoomTracking::Following);
    assert_eq!(
        state.appearance.zoom_anchor,
        Some(rect(output.x, output.y + 40, output.width / 2, 30)),
        "the view centred on the anchor begins where the row begins"
    );
}

#[test]
fn a_magnified_display_carries_a_sign_for_everything_in_use() {
    use seeddesk_core::desktop_protocol::{
        DesktopApplicationInstance, DesktopTargetGeometry, DesktopToolOwner, ScreenCopier,
        TargetGeometry,
    };
    use seeddesk_ui::accessibility::service::{ZoomFollow, ZOOM_STEPS};
    use seeddesk_ui::appearance::theme::{Color, Theme};

    let _appearance = AppearanceGuard::capture();
    reset_camera_awareness_view();
    reset_camera_awareness();
    forget_microphone_hold();

    let recording_machine = || {
        let mut sound = ordinary_machine();
        sound.activity = Some(sound::CaptureActivity {
            known: true,
            microphone_running: 1,
            ..sound::CaptureActivity::default()
        });
        sound
    };
    let unsure_machine = || {
        let mut sound = ordinary_machine();
        sound.activity = Some(sound::CaptureActivity::default());
        sound
    };
    let copier = |id: u64| ScreenCopier {
        id,
        owner: DesktopToolOwner {
            application_id: format!("copier-{id}"),
            instance: DesktopApplicationInstance::Launch { serial: id },
            launch_context: 0,
        },
    };
    let settle = |state: DesktopState| validated_wake_action(state, 1_000).0;
    let scene_box_of = |art: &seeddesk_core::desktop_protocol::UnmagnifiedArt, output: Rect| {
        let unit = SCENE_UNITS_PER_PIXEL;
        let matching: Vec<_> = art
            .elements
            .iter()
            .filter(|element| element.rectangle.fits(output))
            .collect();
        assert!(
            !matching.is_empty(),
            "expected unmagnified elements inside {output:?}"
        );
        let min_x = matching.iter().map(|e| e.rectangle.x).min().unwrap();
        let min_y = matching.iter().map(|e| e.rectangle.y).min().unwrap();
        let max_r = matching.iter().map(|e| e.rectangle.right()).max().unwrap();
        let max_b = matching.iter().map(|e| e.rectangle.bottom()).max().unwrap();
        assert_eq!(min_x % unit, 0);
        assert_eq!(min_y % unit, 0);
        assert_eq!(max_r % i64::from(unit), 0);
        assert_eq!(max_b % i64::from(unit), 0);
        Rect {
            x: min_x / unit,
            y: min_y / unit,
            width: i32::try_from((max_r - i64::from(min_x)) / i64::from(unit)).unwrap(),
            height: i32::try_from((max_b - i64::from(min_y)) / i64::from(unit)).unwrap(),
        }
    };
    let all_inside = |art: &seeddesk_core::desktop_protocol::UnmagnifiedArt, bounds: Rect| {
        assert!(art.elements.iter().all(|e| !e.pointer_opaque));
        assert!(art.rasters.iter().all(|r| !r.pointer_opaque));
        assert!(
            art.elements.iter().all(|e| e.rectangle.fits(bounds)),
            "expected all solids inside {bounds:?}"
        );
        assert!(
            art.rasters.iter().all(|r| r.rectangle.fits(bounds)),
            "expected all rasters inside {bounds:?}"
        );
    };

    let mut state = desk_state();
    state.outputs = vec![rect(0, 0, 1920, 1080)];
    rehome_displays(&mut state);
    state.windows = vec![window_at(1, "notepad")];
    state.focused_window = Some(1);
    state.pointer = Point { x: 960.0, y: 540.0 };

    status_with_sound(&state, &recording_machine());
    let camera_fixture = crate::camera::stand_in(one_running_camera());
    reset_camera_awareness();
    state.desktop_tools.copiers.push(copier(1));
    choose_zoom(&mut state, false, 400);
    state = settle(state);
    assert!(state.appearance.unmagnified.is_empty());

    // 400%, microphone only: five solids and two rasters inside (1808, 968, 108, 108),
    // none pointer-opaque.
    drop(camera_fixture);
    reset_camera_awareness();
    state.desktop_tools.copiers.clear();
    choose_zoom(&mut state, true, 400);
    state = settle(state);
    assert_eq!(state.appearance.unmagnified.elements.len(), 5);
    assert_eq!(state.appearance.unmagnified.rasters.len(), 2);
    all_inside(&state.appearance.unmagnified, rect(1808, 968, 108, 108));
    assert_eq!(
        scene_box_of(&state.appearance.unmagnified, state.outputs[0]),
        rect(1808, 968, 108, 108)
    );

    // All three, with one camera stream and one share: six rasters inside (1592, 968, 324, 108);
    // sides of 42, 56, 84, 108, 108 and 108 px across the six zoom steps.
    let one_camera = one_running_camera();
    let camera_fixture = crate::camera::stand_in(one_camera.clone());
    reset_camera_awareness();
    state.desktop_tools.copiers.push(copier(1));
    state = settle(state);
    assert_eq!(state.appearance.unmagnified.elements.len(), 5);
    assert_eq!(state.appearance.unmagnified.rasters.len(), 6);
    all_inside(&state.appearance.unmagnified, rect(1592, 968, 324, 108));
    let at_400_with_one_camera = state.appearance.unmagnified.clone();

    let expected_sides = [42, 56, 84, 108, 108, 108];
    for (step, expected_side) in ZOOM_STEPS.into_iter().zip(expected_sides) {
        choose_zoom(&mut state, true, step);
        state = settle(state);
        let bounds = scene_box_of(&state.appearance.unmagnified, state.outputs[0]);
        assert_eq!(bounds.height, expected_side, "step {step}%");
        assert_eq!(bounds.width, expected_side * 3, "step {step}%");
    }
    choose_zoom(&mut state, true, 400);
    state = settle(state);
    assert_eq!(state.appearance.unmagnified, at_400_with_one_camera);

    // A second camera stream produces the exact same picture; a second share adds one dot.
    let mut two_cameras = one_camera;
    let mut second = two_cameras.running[0].clone();
    second.identity.global_id = 2;
    second.identity.object_serial = Some(2);
    two_cameras.running.push(second);
    drop(camera_fixture);
    let camera_fixture = crate::camera::stand_in(two_cameras);
    reset_camera_awareness();
    state = settle(state);
    assert_eq!(state.appearance.unmagnified, at_400_with_one_camera);

    state.desktop_tools.copiers.push(copier(2));
    state = settle(state);
    assert_eq!(state.appearance.unmagnified.rasters.len(), 7);

    // Unsure sound reading: the microphone dot raster carries the warning colour.
    drop(camera_fixture);
    reset_camera_awareness();
    state.desktop_tools.copiers.clear();
    status_with_sound(&state, &unsure_machine());
    state = settle(state);
    assert_eq!(state.appearance.unmagnified.rasters.len(), 2);
    let warning = Theme::original()
        .palette
        .shell
        .status
        .warning
        .premultiplied();
    assert!(
        state
            .appearance
            .unmagnified
            .rasters
            .iter()
            .any(|raster| { raster.image.pixels.as_chunks::<4>().0.contains(&warning) }),
        "an unsure sound reading must draw the microphone dot in the warning colour"
    );

    // Corner rule with Follow pointer and microphone alone at 400%.
    status_with_sound(&state, &recording_machine());
    state.appearance.unmagnified = Default::default();
    for (x, y, expected_x) in [
        (960.0, 540.0, 1808),
        (1650.0, 1000.0, 1808),
        (1900.0, 1060.0, 4),
        (960.0, 540.0, 4),
        (1900.0, 1060.0, 4),
        (100.0, 1060.0, 1808),
    ] {
        state.pointer = Point { x, y };
        state = settle(state);
        assert_eq!(
            scene_box_of(&state.appearance.unmagnified, state.outputs[0]).x,
            expected_x,
            "pointer at ({x}, {y})"
        );
    }

    // Corner rule with Follow text cursor while the pointer sits at (100, 100) out of view.
    choose_zoom_follow(&mut state, ZoomFollow::TextCaret);
    state.pointer = Point { x: 100.0, y: 100.0 };
    state.appearance.unmagnified = Default::default();
    let set_caret = |state: &mut DesktopState, x: i32, y: i32| {
        state.target_geometry = DesktopTargetGeometry {
            window: state.focused_window,
            target: Some("field".into()),
            revision: state.target_geometry.revision + 1,
            focus: TargetGeometry::Rectangle {
                rectangle: rect(x, y, 2, 20),
            },
            caret: TargetGeometry::Rectangle {
                rectangle: rect(x, y, 2, 20),
            },
            caret_sensitive: false,
            focused_caret_sensitive: false,
            host_card_shown: false,
            private_areas: Vec::new(),
        };
    };
    for (cx, cy, px, py, expected_x) in [
        (1400, 900, 100.0, 100.0, 1808),
        (1910, 1070, 100.0, 100.0, 4),
        (1400, 900, 100.0, 100.0, 4),
        (1400, 900, 1170.0, 1030.0, 1808),
        (1400, 900, 1630.0, 1030.0, 4),
    ] {
        set_caret(&mut state, cx, cy);
        state.pointer = Point { x: px, y: py };
        state = settle(state);
        assert_eq!(
            scene_box_of(&state.appearance.unmagnified, state.outputs[0]).x,
            expected_x,
            "caret ({cx}, {cy}), pointer ({px}, {py})"
        );
    }

    // After moving left, move the pointer out of view while the caret stays in
    // the middle of the screen so neither decides a corner; only the carried
    // `unmagnified` field keeps the box at the left across a restore.
    state.pointer = Point { x: 100.0, y: 100.0 };
    let mut without_carried = state.clone();
    without_carried.appearance.unmagnified = Default::default();
    let restored_without = PipeExchange::restored(without_carried);
    assert_eq!(
        scene_box_of(
            &restored_without.broker_view.appearance.unmagnified,
            state.outputs[0]
        )
        .x,
        1808,
        "without carried unmagnified art, neutral caret and pointer must default to the right"
    );
    let restored = PipeExchange::restored(state.clone());
    assert_eq!(
        scene_box_of(
            &restored.broker_view.appearance.unmagnified,
            state.outputs[0]
        )
        .x,
        4,
        "a restored desktop process must preserve the moved corner from the carried field"
    );

    // Two displays at 100% and 200% scale: one box on each; a mirroring display gets none.
    choose_zoom_follow(&mut state, ZoomFollow::Pointer);
    state.pointer = Point { x: 960.0, y: 540.0 };
    state.appearance.unmagnified = Default::default();
    state.outputs = vec![rect(0, 0, 1920, 1080), rect(1920, 0, 1920, 1080)];
    rehome_displays(&mut state);
    state.displays[1].scale_percent = 200;
    state.displays[1].mode = mode(3840, 2160, 60_000);
    state.displays[1].modes = vec![state.displays[1].mode];
    state = settle(state);
    assert_eq!(state.appearance.unmagnified.elements.len(), 10);
    assert_eq!(state.appearance.unmagnified.rasters.len(), 4);
    assert_eq!(
        scene_box_of(&state.appearance.unmagnified, state.outputs[0]),
        rect(1808, 968, 108, 108)
    );
    assert_eq!(
        scene_box_of(&state.appearance.unmagnified, state.outputs[1]),
        rect(1920 + 1808, 968, 108, 108)
    );
    let mut mirror = state.displays[0].clone();
    mirror.name = "Virtual-mirror".to_owned();
    mirror.primary = false;
    mirror.mirror_of = Some(state.displays[0].name.clone());
    state.displays.push(mirror);
    state.outputs.push(rect(3840, 0, 1920, 1080));
    state = settle(state);
    assert_eq!(
        state.appearance.unmagnified.elements.len(),
        10,
        "a mirroring display must receive no box of its own"
    );
    assert_eq!(state.appearance.unmagnified.rasters.len(), 4);

    // High contrast contrasts the solid ground and leaves rasters unchanged; adopting another
    // theme leaves everything identical to Original.
    state.outputs = vec![rect(0, 0, 1920, 1080)];
    rehome_displays(&mut state);
    state.appearance.unmagnified = Default::default();
    state = settle(state);
    let original_art = state.appearance.unmagnified.clone();
    let mut snap = seeddesk_ui::appearance::current();
    snap.preferences.high_contrast = true;
    seeddesk_ui::appearance::adopt(snap);
    state = settle(state);
    let contrasted_ground = state
        .appearance
        .unmagnified
        .elements
        .last()
        .expect("ground solid")
        .rgba;
    assert_ne!(
        contrasted_ground,
        original_art.elements.last().unwrap().rgba,
        "high contrast must contrast the box ground"
    );
    assert_eq!(
        state.appearance.unmagnified.rasters, original_art.rasters,
        "high contrast must leave sign and dot images unchanged"
    );

    let mut custom = Theme::original();
    custom.name = "custom-signs-check".into();
    custom.palette.shell.status.recording = Color::rgba(10, 220, 90, 255);
    custom.palette.shell.text = Color::rgba(255, 220, 10, 255);
    custom.palette.shell.panel = Color::rgba(200, 20, 180, 255);
    {
        let _themed = AppearanceGuard::published(custom, |snap| {
            snap.preferences.high_contrast = false;
        });
        state = settle(state);
        assert_eq!(
            state.appearance.unmagnified, original_art,
            "another theme must not alter the trusted privacy signs box"
        );
    }
    let mut snap = seeddesk_ui::appearance::current();
    snap.preferences.high_contrast = false;
    seeddesk_ui::appearance::adopt(snap);

    // 40 screen copiers: one share sign capped at three dots, accepted by validation.
    status_with_sound(&state, &ordinary_machine());
    state.desktop_tools.copiers = (1..=40).map(copier).collect();
    state = settle(state);
    assert_eq!(state.appearance.unmagnified.elements.len(), 5);
    assert_eq!(state.appearance.unmagnified.rasters.len(), 4);
    assert_eq!(
        scene_box_of(&state.appearance.unmagnified, state.outputs[0]),
        rect(1808, 968, 108, 108)
    );

    state.desktop_tools.copiers.clear();
    state = settle(state);
    assert!(state.appearance.unmagnified.is_empty());

    // Locked screen, magnified, with microphone + camera + one screen copier:
    // microphone and camera signs stand, share sign is omitted.
    status_with_sound(&state, &recording_machine());
    let camera_fixture = crate::camera::stand_in(one_running_camera());
    reset_camera_awareness();
    state.desktop_tools.copiers.push(copier(1));
    update_generation_state(&mut state, |generation| {
        generation.lock = Some(Lock::default());
    });
    state = settle(state);
    assert_eq!(state.appearance.unmagnified.elements.len(), 5);
    assert_eq!(
        state.appearance.unmagnified.rasters.len(),
        4,
        "locked screen shows microphone and camera signs without the share sign"
    );
    assert_eq!(
        scene_box_of(&state.appearance.unmagnified, state.outputs[0]),
        rect(1700, 968, 216, 108)
    );

    drop(camera_fixture);
    reset_camera_awareness();
    reset_camera_awareness_view();
    forget_microphone_hold();
}
