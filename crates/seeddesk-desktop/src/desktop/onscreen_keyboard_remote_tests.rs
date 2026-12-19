use super::adapter_tests::{
    count_events, ctrl_mod, ended, event, key, logo_mod, mint_first, send_virtual, source, state,
    window_state,
};
use super::*;
use seeddesk_core::desktop_protocol::{InputRoutingEvent, KeyInputTarget};

fn bind_shortcut(state: &mut DesktopState) {
    super::adapter_tests::bind_shortcut(state);
    // Ordinary Key requests settle the new registry before activation. Establish
    // that same baseline before calling the controller directly in this fixture.
    settle_application_shortcuts(state, 0, false);
}
fn deliver_virtual_routing(state: &mut DesktopState, input: VirtualKeyInput, text: Option<char>) {
    receive_input_routing(
        state,
        InputRoutingEvent::VirtualKey {
            source: input.source,
            origin: input.origin,
            target: input.target,
            key: key(input, Default::default(), text),
        },
    );
}
fn inputs(action: &DesktopAction) -> Vec<VirtualKeyInput> {
    match action {
        DesktopAction::InputRouting {
            input: InputRoutingAction::VirtualKey { input },
        } => vec![*input],
        DesktopAction::Batch { actions } => actions.iter().flat_map(inputs).collect(),
        _ => vec![],
    }
}
fn key_point(state: &DesktopState, code: u32) -> Point {
    let layout = keyboard_presentation(state)
        .panel
        .expect("the actual visible keyboard fits");
    let rect = layout
        .rows
        .iter()
        .flat_map(|(_, keys)| keys)
        .find(|place| place.key.code == code)
        .expect("the model key has a real cell")
        .cell;
    Point {
        x: f64::from(rect.x) + f64::from(rect.width) / 2.0,
        y: f64::from(rect.y) + f64::from(rect.height) / 2.0,
    }
}
fn pointer(
    state: &mut DesktopState,
    origin: VirtualKeyOrigin,
    code: u32,
    down: bool,
) -> DesktopAction {
    let at = key_point(state, code);
    pointer_at(state, origin, at, down)
}
fn pointer_at(
    state: &mut DesktopState,
    origin: VirtualKeyOrigin,
    at: Point,
    down: bool,
) -> DesktopAction {
    let payload = DesktopEvent::PointerButton {
        origin: if matches!(origin, VirtualKeyOrigin::Local) {
            seeddesk_core::desktop_protocol::PointerButtonOrigin::Native
        } else {
            seeddesk_core::desktop_protocol::PointerButtonOrigin::Synthesized
        },
        position: at,
        button: PRIMARY_POINTER_BUTTON,
        state: if down {
            DesktopPointerButtonState::Pressed
        } else {
            DesktopPointerButtonState::Released
        },
        source_time: InputTime {
            epoch: 1,
            micros: if down { 1 } else { 2 },
        },
        press_sequence: 1,
        target_window: None,
    };
    event(
        state,
        match origin {
            VirtualKeyOrigin::Local => payload,
            VirtualKeyOrigin::Remote { input } => DesktopEvent::RemoteInput {
                input,
                payload: Box::new(payload),
            },
        },
    )
}
fn remote_key(code: u32, state: ShortcutKeyState, modifiers: ShortcutModifiers) -> KeyPress {
    KeyPress {
        press_serial: 0,
        physical_modifiers: None,
        remote: true,
        evdev_code: code,
        state,
        modifiers,
        other_modifiers: false,
        keysym: 0,
        text: None,
        broker_owned: false,
    }
}
fn remote(state: &mut DesktopState, input: u64, key: KeyPress) -> (DesktopAction, bool) {
    handle_key_from_source(
        state,
        key,
        KeyInputSource::Remote { input },
        Some(KeyRepeatSchedule {
            delay_micros: 1,
            interval_micros: 1,
        }),
    )
}

#[test]
fn remote_envelope_keeps_origin_through_pointer_press_closed_tap_and_latch() {
    let mut state = window_state();
    let a = VirtualKeyOrigin::Remote { input: 7 };
    let b = VirtualKeyOrigin::Remote { input: 8 };
    let down = pointer(&mut state, a, 30, true);
    let pressed = inputs(&down).into_iter().find(|i| i.code == 30).unwrap();
    assert_eq!(pressed.origin, a);
    pointer(&mut state, a, 30, false);
    assert!(KEYBOARD.with(|r| r.borrow().model.deliveries.contains_key(&pressed.source)));
    assert!(!send_virtual(&mut state, pressed, Default::default(), Some('a')).1);
    let local = mint_first(&mut state, SHIFT, 9, VirtualKeyOrigin::Local);
    let other = mint_first(&mut state, 29, 10, b);
    pointer(&mut state, a, 56, true);
    pointer(&mut state, a, 56, false);
    assert!(keyboard_view(&state).alt);
    event(&mut state, DesktopEvent::InputStreamEnded { input: 7 });
    KEYBOARD.with(|r| {
        let r = r.borrow();
        assert!(!r.model.deliveries.contains_key(&pressed.source));
        assert!(r.model.deliveries.contains_key(&local.source));
        assert!(r.model.deliveries.contains_key(&other.source));
        assert!(r.model.deliveries.values().all(|d| d.origin != a));
    });
    assert!(!keyboard_view(&state).alt);
    assert!(keyboard_view(&state).shift && keyboard_view(&state).control);
    pointer(&mut state, a, 56, false);
    assert!(!keyboard_view(&state).alt);
}

#[test]
fn ended_grant_retires_exact_closed_tokens_before_window_and_generation_callbacks() {
    for target in [
        KeyInputTarget::Window {
            window: 2,
            client_connection: 12,
        },
        KeyInputTarget::Generation,
    ] {
        let mut state = state(target);
        if target == KeyInputTarget::Generation {
            update_generation_state(&mut state, |g| g.menu_output = Some(0));
            settle_onscreen_keyboard(&mut state);
        }
        let revoked = mint_first(&mut state, 30, 7, VirtualKeyOrigin::Remote { input: 7 });
        let local = mint_first(&mut state, 30, 8, VirtualKeyOrigin::Local);
        let other = mint_first(&mut state, 30, 9, VirtualKeyOrigin::Remote { input: 8 });
        event(&mut state, DesktopEvent::InputStreamEnded { input: 7 });
        let before = menu_session();
        if target == KeyInputTarget::Generation {
            deliver_virtual_routing(&mut state, revoked, Some('a'));
            assert_eq!(menu_session(), before);
            for input in [local, other] {
                deliver_virtual_routing(&mut state, input, Some('a'));
            }
            assert!(menu_session().editor.text().ends_with("aa"));
        } else {
            assert!(send_virtual(&mut state, revoked, Default::default(), Some('a')).1);
            for input in [local, other] {
                assert!(!send_virtual(&mut state, input, Default::default(), Some('a')).1);
            }
        }
        reset_menu_session();
    }
}

#[test]
fn direct_remote_shortcuts_preserve_physical_virtual_and_two_grant_coholds() {
    let mut state = window_state();
    bind_shortcut(&mut state);
    state.input_routing.modifiers.ctrl = true;
    let modifiers = state.input_routing.modifiers;
    let virtual_input = mint_first(&mut state, 30, 7, VirtualKeyOrigin::Local);
    let a = virtual_input.source; // Deliberately collide the numeric IDs across namespaces.
    let b = a + 1;
    let down = remote_key(30, ShortcutKeyState::Pressed, modifiers);
    let physical = KeyPress {
        remote: false,
        ..down
    };
    handle_key_from_source(&mut state, physical, KeyInputSource::Physical, None);
    send_virtual(&mut state, virtual_input, modifiers, Some('a'));
    remote(&mut state, a, down);
    remote(&mut state, b, down);
    assert_eq!(count_events(&state), (1, 0));
    hold_key_for_repeat(
        RepeatPlace::Volume,
        KeyPress {
            evdev_code: VOLUME_UP_EVDEV_CODE,
            ..physical
        },
        Some(KeyRepeatSchedule {
            delay_micros: 500_000,
            interval_micros: 50_000,
        }),
    );
    let repeat = held_key().unwrap();
    event(&mut state, DesktopEvent::InputStreamEnded { input: a });
    assert_eq!(held_key().unwrap(), repeat);
    assert_eq!(count_events(&state), (1, 0));
    remote(
        &mut state,
        b,
        KeyPress {
            state: ShortcutKeyState::Released,
            ..down
        },
    );
    assert_eq!(count_events(&state), (1, 0));
    ended(&mut state, virtual_input);
    assert_eq!(count_events(&state), (1, 0));
    handle_key_from_source(
        &mut state,
        KeyPress {
            state: ShortcutKeyState::Released,
            ..physical
        },
        KeyInputSource::Physical,
        None,
    );
    assert_eq!(count_events(&state), (1, 1));
    assert!(generation_state(&state)
        .application_shortcuts
        .held
        .is_empty());
    set_held_key(None);
    // A final direct grant alone is balanced by revoke, without another activation.
    remote(&mut state, b, down);
    assert_eq!(count_events(&state), (2, 1));
    event(&mut state, DesktopEvent::InputStreamEnded { input: b });
    assert_eq!(count_events(&state), (2, 2));
}

#[test]
fn remote_keys_use_existing_policy_without_physical_aids_repeat_or_stale_modifiers() {
    let mut state = window_state();
    choose_slow_keys(&mut state, true, 300);
    choose_bounce_keys(&mut state, true, 500);
    let activity = state.activity;
    let hold = state.keyboard_hold;
    let pointer = state.pointer;
    let down = remote_key(30, ShortcutKeyState::Pressed, Default::default());
    assert!(!remote(&mut state, 7, down).1);
    assert!(held_key().is_none());
    assert_eq!(
        (state.activity, state.keyboard_hold, state.pointer),
        (activity, hold, pointer)
    );
    let shortcut = remote_key(57, ShortcutKeyState::Pressed, logo_mod());
    assert!(remote(&mut state, 7, shortcut).1); // Existing Super+Space policy.
    bind_shortcut(&mut state);
    state.input_routing.modifiers.shift = true;
    state.input_routing.level_three = true;
    state.input_routing.level_five = true;
    let current = state.input_routing;
    // Current routing facts do not replace the broker's cached observation.
    let observed = state.keyboard.clone();
    assert!(!observed.other_modifiers);
    assert!(
        remote(
            &mut state,
            7,
            remote_key(30, ShortcutKeyState::Pressed, ctrl_mod())
        )
        .1
    );
    assert_eq!(count_events(&state), (1, 1)); // Historical snapshot restored to current ISO facts.
    assert_eq!(state.input_routing, current);
    assert_eq!(held_modifiers(), current.modifiers);
    assert_eq!(state.keyboard, observed);
    assert!(held_key().is_none());
    cancel_pending_slow_key();
}

#[test]
fn remote_local_only_routes_and_malformed_provenance_fail_before_shortcut_policy() {
    for kind in ["lock", "consent", "shortcut", "widget"] {
        let mut state = window_state();
        bind_shortcut(&mut state);
        let input = mint_first(&mut state, 30, 7, VirtualKeyOrigin::Remote { input: 7 });
        let stale_key_point = key_point(&state, 30);
        match kind {
            "lock" => update_generation_state(&mut state, |g| g.lock = Some(Lock::default())),
            "widget" => {
                begin_widget_picker(&mut state, 99);
            }
            _ => {
                let modal =
                    generation_state(&super::super::tests::interaction_underlay(kind)).clone();
                let state_output = state.outputs[0];
                update_generation_state(&mut state, |g| {
                    g.portal_picker = modal.portal_picker.clone();
                    g.application_shortcuts.prompt = modal.application_shortcuts.prompt.clone();
                    if let Some(prompt) = &mut g.application_shortcuts.prompt {
                        prompt.output = 0;
                        prompt.output_bounds = state_output;
                    }
                });
            }
        }
        assert!(InteractionRoute::of(&state).local_only(), "{kind}");
        let before = state.generation_state.encode();
        for down in [
            remote_key(30, ShortcutKeyState::Pressed, ctrl_mod()),
            remote_key(57, ShortcutKeyState::Pressed, logo_mod()),
        ] {
            assert_eq!(remote(&mut state, 7, down), (DesktopAction::None, true));
        }
        assert_eq!(state.generation_state, before);
        assert!(send_virtual(&mut state, input, Default::default(), Some('a')).1);
        assert_eq!(
            pointer_at(
                &mut state,
                VirtualKeyOrigin::Remote { input: 7 },
                stale_key_point,
                true
            ),
            DesktopAction::None
        );
        assert_eq!(count_events(&state), (0, 0));
        assert!(take_lock_secret().unwrap().is_empty());
        clear_lock_conversation();
    }
    let mut state = window_state();
    let down = remote_key(30, ShortcutKeyState::Pressed, Default::default());
    for (key, source) in [
        (down, KeyInputSource::Physical),
        (
            KeyPress {
                remote: false,
                ..down
            },
            KeyInputSource::Remote { input: 7 },
        ),
        (down, KeyInputSource::Remote { input: 0 }),
        (
            KeyPress {
                broker_owned: true,
                ..down
            },
            KeyInputSource::Remote { input: 7 },
        ),
    ] {
        assert_eq!(
            handle_key_from_source(&mut state, key, source, None),
            (DesktopAction::None, true)
        );
    }
    let input = mint_first(&mut state, 30, 7, VirtualKeyOrigin::Remote { input: 7 });
    assert!(
        handle_key_from_source(
            &mut state,
            KeyPress {
                remote: false,
                ..key(input, Default::default(), Some('a'))
            },
            source(input),
            None
        )
        .1
    );
    assert!(!send_virtual(&mut state, input, Default::default(), Some('a')).1);
}

#[test]
fn remote_end_preserves_local_pointer_capture_and_independent_keyboard_gestures() {
    let mut state = window_state();
    let local = VirtualKeyOrigin::Local;
    assert!(pointer_source_button(
        &mut state,
        local,
        PRIMARY_POINTER_BUTTON,
        DesktopPointerButtonState::Pressed
    ));
    let input = mint_first(&mut state, 30, 7, VirtualKeyOrigin::Remote { input: 7 });
    let super_down = remote_key(125, ShortcutKeyState::Pressed, logo_mod());
    handle_key_from_source(
        &mut state,
        KeyPress {
            remote: false,
            ..super_down
        },
        KeyInputSource::Physical,
        None,
    );
    remote(&mut state, 7, super_down);
    event(&mut state, DesktopEvent::InputStreamEnded { input: 7 });
    assert!(generation_state(&state).super_tap);
    assert!(!pointer_source_admitted(VirtualKeyOrigin::Remote {
        input: 8
    }));
    assert!(pointer_source_admitted(local));
    assert!(send_virtual(&mut state, input, Default::default(), Some('a')).1);
    assert!(pointer_source_button(
        &mut state,
        local,
        PRIMARY_POINTER_BUTTON,
        DesktopPointerButtonState::Released
    ));
    // Each direct grant owns its tap; one ending cannot clear the other's.
    remote(&mut state, 8, super_down);
    event(&mut state, DesktopEvent::InputStreamEnded { input: 8 });
    assert!(generation_state(&state).super_tap);
    let up = KeyPress {
        remote: false,
        state: ShortcutKeyState::Released,
        modifiers: Default::default(),
        ..super_down
    };
    handle_key_from_source(&mut state, up, KeyInputSource::Physical, None);
    assert!(!generation_state(&state).super_tap);
    reset_menu_session();
    let mut state = window_state();
    state.input_routing.modifiers.alt = true;
    let tab = remote_key(15, ShortcutKeyState::Pressed, state.input_routing.modifiers);
    remote(&mut state, 8, tab);
    assert!(switcher_state(&state).is_some());
    event(&mut state, DesktopEvent::InputStreamEnded { input: 7 });
    assert!(switcher_state(&state).is_some());
    event(&mut state, DesktopEvent::InputStreamEnded { input: 8 });
    assert!(switcher_state(&state).is_none());
}
