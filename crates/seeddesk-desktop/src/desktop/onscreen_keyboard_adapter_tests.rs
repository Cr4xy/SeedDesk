use super::*;
use crate::global_shortcuts as gs;
use seeddesk_core::desktop_protocol::{InputRoutingEvent, KeyInputTarget};

pub(super) fn state(target: KeyInputTarget) -> DesktopState {
    reset_onscreen_keyboard();
    reset_direct_input();
    reset_menu_session();
    clear_lock_conversation();
    set_held_key(None);
    let mut state = super::super::tests::click_focus_state();
    state.keyboard.policy = Some(desktop_policy().keyboard);
    for window in &mut state.windows {
        window.client_connection = window.id + 10;
    }
    state.input_routing.keyboard_target = Some(KeyInputLease {
        target,
        epoch: 1,
        keyboard_epoch: 1,
    });
    update_generation_state(&mut state, |g| g.onscreen_keyboard_visible = true);
    KEYBOARD.with(|runtime| runtime.borrow_mut().model = super::tests::ready());
    settle_onscreen_keyboard(&mut state);
    state
}
pub(super) fn window_state() -> DesktopState {
    self::state(KeyInputTarget::Window {
        window: 2,
        client_connection: 12,
    })
}
pub(super) fn contact(device: u64, remote: Option<u64>) -> KeyboardContact {
    KeyboardContact {
        device,
        contact: 0,
        stream: 1,
        tool: None,
        remote,
    }
}
pub(super) fn mint(
    state: &mut DesktopState,
    code: u32,
    device: u64,
    origin: VirtualKeyOrigin,
) -> Vec<InputRoutingAction> {
    settle_onscreen_keyboard(state);
    KEYBOARD.with(|runtime| {
        let mut runtime = runtime.borrow_mut();
        let region = ShellInputTarget::Region {
            id: 0x4f534b,
            epoch: runtime.model.surface_epoch,
        };
        let contact = contact(device, origin_id(origin));
        let mut actions = runtime.model.press_from(contact, region, code, origin);
        assert!(
            !actions.is_empty(),
            "the actual model must mint the delivery"
        );
        actions.extend(runtime.model.release(contact, region, false));
        actions
    })
}
pub(super) fn first(actions: &[InputRoutingAction], code: u32) -> VirtualKeyInput {
    actions
        .iter()
        .find_map(|action| match action {
            InputRoutingAction::VirtualKey { input }
                if input.code == code && input.state == ShortcutKeyState::Pressed =>
            {
                Some(*input)
            }
            _ => None,
        })
        .unwrap()
}
pub(super) fn mint_first(
    state: &mut DesktopState,
    code: u32,
    device: u64,
    origin: VirtualKeyOrigin,
) -> VirtualKeyInput {
    first(&mint(state, code, device, origin), code)
}
pub(super) fn key(
    input: VirtualKeyInput,
    modifiers: ShortcutModifiers,
    text: Option<char>,
) -> KeyPress {
    KeyPress {
        press_serial: 0,
        physical_modifiers: None,
        remote: matches!(input.origin, VirtualKeyOrigin::Remote { .. }),
        evdev_code: input.code,
        state: input.state,
        modifiers,
        other_modifiers: false,
        keysym: text.map_or(0, u32::from),
        text,
        broker_owned: false,
    }
}
pub(super) fn source(input: VirtualKeyInput) -> KeyInputSource {
    KeyInputSource::Virtual {
        source: input.source,
        origin: input.origin,
        target: input.target,
    }
}
pub(super) fn send_virtual(
    state: &mut DesktopState,
    input: VirtualKeyInput,
    modifiers: ShortcutModifiers,
    text: Option<char>,
) -> (DesktopAction, bool) {
    handle_key_from_source(state, key(input, modifiers, text), source(input), None)
}
pub(super) fn ended(state: &mut DesktopState, input: VirtualKeyInput) {
    receive_input_routing(
        state,
        InputRoutingEvent::VirtualSourceEnded {
            source: input.source,
            origin: input.origin,
            target: input.target,
        },
    );
}
pub(super) fn ctrl_mod() -> ShortcutModifiers {
    ShortcutModifiers {
        ctrl: true,
        ..Default::default()
    }
}
pub(super) fn logo_mod() -> ShortcutModifiers {
    ShortcutModifiers {
        logo: true,
        ..Default::default()
    }
}
pub(super) fn bind_shortcut(state: &mut DesktopState) {
    update_persistent_state(state, |p| {
        p.application_shortcuts.push(gs::Assignment {
            application: "fixture".into(),
            id: "action".into(),
            description: "Action".into(),
            trigger: Some("CTRL+a".into()),
            enabled: true,
            revoked: false,
        })
    });
    let process = |pid| seeddesk_core::desktop_protocol::DesktopServiceProcess {
        pid,
        start_ticks: 1,
        program: "/fixture".into(),
    };
    let origin = DesktopServiceOrigin {
        installed_program: Default::default(),
        confined_application: None,
        peer: process(1),
        delegated: Some(process(2)),
        bus_application_id: Some("fixture".into()),
        service_context: BTreeMap::new(),
    };
    for call in [
        gs::Call::Create,
        gs::Call::Bind {
            request: "/org/freedesktop/portal/desktop/request/1_2/bind".into(),
            actions: vec![gs::Action {
                id: "action".into(),
                description: "Action".into(),
                preferred_trigger: Some("CTRL+a".into()),
            }],
        },
    ] {
        let envelope = gs::Envelope {
            service: gs::PORTAL_SERVICE.into(),
            version: 1,
            session: "/org/freedesktop/portal/desktop/session/1_2/global".into(),
            call,
        };
        handle_global_shortcuts(
            state,
            9,
            "fixture".into(),
            DesktopApplicationInstance::Launch { serial: 1 },
            origin.clone(),
            serde_json::to_vec(&envelope).unwrap(),
            false,
        );
    }
    assert_eq!(
        generation_state(state).application_shortcuts.sessions.len(),
        1
    );
    assert!(generation_state(state)
        .application_shortcuts
        .prompt
        .is_none());
}
pub(super) fn shortcut_events(state: &DesktopState) -> Vec<gs::Event> {
    let value = serde_json::to_value(&generation_state(state).application_shortcuts).unwrap();
    let events = value["sessions"][0]["events"].as_array().unwrap();
    events
        .iter()
        .map(|entry| serde_json::from_value(entry[1].clone()).unwrap())
        .collect()
}
pub(super) fn count_events(state: &DesktopState) -> (usize, usize) {
    let events = shortcut_events(state);
    (
        events
            .iter()
            .filter(|e| matches!(e, gs::Event::Activated { .. }))
            .count(),
        events
            .iter()
            .filter(|e| matches!(e, gs::Event::Deactivated { .. }))
            .count(),
    )
}
pub(super) fn event(state: &mut DesktopState, event: DesktopEvent) -> DesktopAction {
    match super::super::runtime::handle_request(
        BrokerRequest::Event {
            state: state.clone(),
            event,
        },
        &desktop_policy(),
    ) {
        DesktopResponse::Updated {
            state: next,
            action,
            ..
        } => {
            *state = next;
            action
        }
        other => panic!("ordinary controller event must be accepted: {other:?}"),
    }
}
fn local_source_ended(state: &mut DesktopState, source: u64, target: KeyInputLease) {
    receive_input_routing(
        state,
        InputRoutingEvent::VirtualSourceEnded {
            source,
            origin: VirtualKeyOrigin::Local,
            target,
        },
    );
}

#[test]
fn window_key_requires_exact_one_use_source_origin_lease_code_and_state() {
    let mut state = window_state();
    let actions = mint(&mut state, 30, 7, VirtualKeyOrigin::Local);
    let input = first(&actions, 30);
    let pressed = key(input, ShortcutModifiers::default(), Some('a'));
    for (candidate, key) in [
        (
            KeyInputSource::Virtual {
                source: input.source + 1,
                origin: input.origin,
                target: input.target,
            },
            pressed,
        ),
        (
            KeyInputSource::Virtual {
                source: input.source,
                origin: VirtualKeyOrigin::Remote { input: 9 },
                target: input.target,
            },
            pressed,
        ),
        (
            KeyInputSource::Virtual {
                source: input.source,
                origin: input.origin,
                target: KeyInputLease {
                    epoch: 2,
                    ..input.target
                },
            },
            pressed,
        ),
        (
            source(input),
            KeyPress {
                evdev_code: 31,
                ..pressed
            },
        ),
        (
            source(input),
            KeyPress {
                state: ShortcutKeyState::Released,
                ..pressed
            },
        ),
        (KeyInputSource::Remote { input: 9 }, pressed),
        (
            KeyInputSource::Virtual {
                source: 0,
                origin: input.origin,
                target: input.target,
            },
            pressed,
        ),
    ] {
        assert!(handle_key_from_source(&mut state, key, candidate, None).1);
    }
    assert!(!handle_key_from_source(&mut state, pressed, source(input), None).1);
    assert!(handle_key_from_source(&mut state, pressed, source(input), None).1);
    ended(&mut state, input);
    assert!(KEYBOARD.with(|runtime| runtime.borrow().model.deliveries.is_empty()));
    let next = mint_first(&mut state, 30, 7, VirtualKeyOrigin::Local);
    state.input_routing.keyboard_target.as_mut().unwrap().epoch += 1;
    assert!(send_virtual(&mut state, next, ShortcutModifiers::default(), Some('a')).1);
}

#[test]
fn window_text_navigation_never_enters_stale_local_fields_or_physical_aids() {
    let mut state = window_state();
    update_generation_state(&mut state, |g| {
        g.menu_output = Some(0);
        g.shell_focus = Some(ShellFocus::default());
    });
    update_menu_query(|editor| {
        editor.insert_str("keep this");
    });
    let before = menu_session();
    let focus = generation_state(&state).shell_focus.clone();
    choose_slow_keys(&mut state, true, 300);
    choose_bounce_keys(&mut state, true, 500);
    let pointer = state.pointer;
    let intent = state.activity;
    let hold = state.keyboard_hold;
    let physical = key(
        VirtualKeyInput {
            source: 1,
            target: state.input_routing.keyboard_target.unwrap(),
            origin: VirtualKeyOrigin::Local,
            code: 30,
            state: ShortcutKeyState::Pressed,
        },
        ShortcutModifiers::default(),
        Some('a'),
    );
    hold_key_for_repeat(
        RepeatPlace::Menu,
        physical,
        Some(KeyRepeatSchedule {
            delay_micros: 500_000,
            interval_micros: 50_000,
        }),
    );
    let physical_repeat = held_key().unwrap().key;
    for code in [30, 14, 105, 108, 15, 1] {
        let input = mint_first(&mut state, code, 7, VirtualKeyOrigin::Local);
        let answer = handle_key_from_source(
            &mut state,
            key(
                input,
                ShortcutModifiers::default(),
                (code == 30).then_some('a'),
            ),
            source(input),
            Some(KeyRepeatSchedule {
                delay_micros: 1,
                interval_micros: 1,
            }),
        );
        assert!(
            !answer.1,
            "client key {code} stays eligible for native delivery"
        );
        assert_eq!(held_key().unwrap().key, physical_repeat);
        ended(&mut state, input);
    }
    assert_eq!(menu_session(), before);
    assert_eq!(generation_state(&state).shell_focus, focus);
    assert_eq!(state.pointer, pointer);
    assert_eq!(state.activity, intent);
    assert_eq!(state.keyboard_hold, hold);
    assert_eq!(
        KEYBOARD.with(|runtime| runtime.borrow().model.next_wake()),
        None
    );
    set_held_key(None);
    cancel_pending_slow_key();
    reset_menu_session();
}

#[test]
fn window_shortcuts_reuse_fixed_and_application_policy_and_keep_independent_holds() {
    let mut state = window_state();
    let close = mint_first(&mut state, 57, 7, VirtualKeyOrigin::Local);
    let (action, consumed) = send_virtual(&mut state, close, logo_mod(), None);
    assert!(consumed);
    assert_eq!(action, DesktopAction::None); // existing Super+Space consumes even without a configured engine.
    ended(&mut state, close);
    bind_shortcut(&mut state);
    update_generation_state(&mut state, |g| g.menu_output = Some(0));
    state.input_routing.modifiers.ctrl = true;
    let modifiers = state.input_routing.modifiers;
    for device in [7, 8] {
        let actions = mint(&mut state, 30, device, VirtualKeyOrigin::Local);
        let input = first(&actions, 30);
        assert!(send_virtual(&mut state, input, modifiers, Some('a')).1);
        if device == 7 {
            // A real physical cohold joins without creating another activation.
            let physical = key(input, modifiers, Some('a'));
            handle_key(&mut state, physical, None);
            ended(&mut state, input);
            assert!(generation_state(&state)
                .application_shortcuts
                .held
                .contains(&30));
        } else {
            let up = actions
                .iter()
                .find_map(|a| match a {
                    InputRoutingAction::VirtualKey { input }
                        if input.code == 30 && input.state == ShortcutKeyState::Released =>
                    {
                        Some(*input)
                    }
                    _ => None,
                })
                .unwrap();
            assert!(!send_virtual(&mut state, up, modifiers, None).1);
            ended(&mut state, input);
        }
    }
    assert_eq!(count_events(&state), (1, 0));
    let up = key(
        VirtualKeyInput {
            source: 1,
            origin: VirtualKeyOrigin::Local,
            target: state.input_routing.keyboard_target.unwrap(),
            code: 30,
            state: ShortcutKeyState::Released,
        },
        state.input_routing.modifiers,
        None,
    );
    handle_key(&mut state, up, None);
    assert!(!generation_state(&state)
        .application_shortcuts
        .held
        .contains(&30));
    assert_eq!(count_events(&state).1, 1);
    reset_menu_session();
}

#[test]
fn historical_window_key_uses_its_modifiers_and_restores_current_iso_and_labels() {
    let mut state = window_state();
    bind_shortcut(&mut state);
    let input = mint_first(&mut state, 30, 7, VirtualKeyOrigin::Local);
    state.input_routing.level_three = true;
    state.input_routing.level_five = true;
    state.input_routing.modifiers.shift = true;
    let current = state.input_routing;
    // Cached broker observations and current routing selectors may differ.
    // Scoped key policy must preserve the former and restore the latter.
    let observed = state.keyboard.clone();
    assert!(!observed.other_modifiers);
    assert!(send_virtual(&mut state, input, ctrl_mod(), Some('a')).1);
    assert_eq!(state.input_routing, current);
    assert_eq!(held_modifiers(), current.modifiers);
    assert_eq!(state.keyboard, observed);
    assert!(keyboard_view(&state).shift);
    assert!(keyboard_view(&state).level_five_unavailable);
    assert_eq!(count_events(&state), (1, 1));
    ended(&mut state, input);
}

#[test]
fn idle_device_removal_retires_closed_tokens_and_local_pointer_latches_only() {
    let mut state = window_state();
    let closed = mint_first(&mut state, 30, 7, VirtualKeyOrigin::Local);
    let other = mint_first(&mut state, 30, 8, VirtualKeyOrigin::Local);
    mint(&mut state, ALTGR, 7, VirtualKeyOrigin::Local);
    let local = mint_first(
        &mut state,
        SHIFT,
        AGGREGATE_POINTER_DEVICE,
        VirtualKeyOrigin::Local,
    );
    let remote = mint_first(
        &mut state,
        29,
        AGGREGATE_POINTER_DEVICE,
        VirtualKeyOrigin::Remote { input: 9 },
    );
    assert!(
        keyboard_view(&state).shift && keyboard_view(&state).altgr && keyboard_view(&state).control
    );
    receive_input_routing(&mut state, InputRoutingEvent::DeviceRemoved { device: 7 });
    KEYBOARD.with(|runtime| {
        let runtime = runtime.borrow();
        assert!(!runtime.model.deliveries.contains_key(&closed.source));
        assert!(!runtime.model.deliveries.contains_key(&local.source));
        assert!(runtime.model.deliveries.contains_key(&remote.source));
        assert!(runtime.model.deliveries.contains_key(&other.source));
        assert!(runtime.model.deliveries.values().all(|d| d.device != 7));
    });
    assert!(
        !keyboard_view(&state).shift
            && !keyboard_view(&state).altgr
            && keyboard_view(&state).control
    );
    assert!(send_virtual(&mut state, closed, Default::default(), Some('a')).1);
    assert!(!send_virtual(&mut state, other, Default::default(), Some('a')).1);
}

#[test]
fn closed_caps_then_letter_updates_local_lock_from_only_model_minted_callbacks() {
    let mut state = self::state(KeyInputTarget::Generation);
    update_generation_state(&mut state, |g| g.lock = Some(Lock::default()));
    let caps = mint(&mut state, CAPS, 7, VirtualKeyOrigin::Local);
    state.keyboard.caps_lock = true; // current accepted broker facts, before delayed callbacks.
    let letter = mint(&mut state, 30, 7, VirtualKeyOrigin::Local);
    let target = state.input_routing.keyboard_target.unwrap();
    for action in caps.into_iter().chain(letter) {
        match action {
            InputRoutingAction::VirtualKey { input } => {
                let mut translated = key(
                    input,
                    Default::default(),
                    (input.code == 30 && input.state == ShortcutKeyState::Pressed).then_some('A'),
                );
                if input.code == CAPS {
                    translated.keysym = 0xffe5;
                }
                receive_input_routing(
                    &mut state,
                    InputRoutingEvent::VirtualKey {
                        source: input.source,
                        origin: input.origin,
                        target: input.target,
                        key: translated,
                    },
                );
            }
            InputRoutingAction::ReleaseVirtualKeys { source } => {
                local_source_ended(&mut state, source, target);
            }
            _ => panic!("only actual model lifecycle actions"),
        }
    }
    assert_eq!(take_lock_secret().unwrap().as_str(), "A");
    assert!(keyboard_view(&state).caps);
    assert_eq!(
        KEYBOARD.with(|runtime| runtime.borrow().model.next_wake()),
        None
    );
    assert!(KEYBOARD.with(|runtime| runtime.borrow().model.deliveries.is_empty()));
    clear_lock_conversation();
}

#[test]
fn current_modal_routes_refuse_minted_window_keys_and_both_shortcut_policies() {
    for (kind, owner) in [
        ("print", InteractionOwner::Print),
        ("shortcut", InteractionOwner::ShortcutPrompt),
        ("widget", InteractionOwner::WidgetPicker),
        ("lock", InteractionOwner::Lock),
    ] {
        let modal = if matches!(kind, "print" | "shortcut") {
            let mut state = super::super::tests::interaction_underlay(kind);
            if kind == "print" {
                update_generation_state(&mut state, |g| {
                    g.portal_print.as_mut().unwrap().keyboard_active = true
                });
            }
            generation_state(&state).clone()
        } else {
            let mut state = super::super::tests::click_focus_state();
            if kind == "widget" {
                begin_widget_picker(&mut state, 99);
            } else {
                update_generation_state(&mut state, |g| g.lock = Some(Lock::default()));
            }
            generation_state(&state).clone()
        };
        for (code, modifiers) in [(30, ctrl_mod()), (57, logo_mod())] {
            let mut state = window_state();
            bind_shortcut(&mut state);
            let input = mint_first(&mut state, code, 7, VirtualKeyOrigin::Local);
            let output_bounds = state.outputs[0];
            update_generation_state(&mut state, |g| {
                g.portal_print = modal.portal_print.clone();
                g.widget_picker = modal.widget_picker.clone();
                g.lock = modal.lock;
                g.application_shortcuts.prompt = modal.application_shortcuts.prompt.clone();
                if let Some(prompt) = &mut g.application_shortcuts.prompt {
                    prompt.output = 0;
                    prompt.output_bounds = output_bounds;
                }
            });
            assert_eq!(InteractionRoute::of(&state).keyboard(), owner, "{kind}");
            let before = state.generation_state.encode();
            let translated = key(input, modifiers, (code == 30).then_some('a'));
            assert!(
                application_shortcut_key_for_destination(&mut state, translated, false, true)
                    .is_none()
            );
            let (action, consumed) =
                handle_key_from_source(&mut state, translated, source(input), None);
            assert!(consumed);
            assert!(shortcut_events(&state).is_empty());
            assert_eq!(state.generation_state, before);
            assert!(!matches!(
                action,
                DesktopAction::LaunchApplication { .. } | DesktopAction::RequestWindow { .. }
            ));
            clear_lock_conversation();
        }
    }
}

#[test]
fn virtual_super_housekeeping_never_opens_start_and_source_end_cancels_switcher() {
    let mut state = window_state();
    let actions = mint(&mut state, 125, 7, VirtualKeyOrigin::Local);
    for action in actions {
        match action {
            InputRoutingAction::VirtualKey { input } => {
                let modifiers = ShortcutModifiers {
                    logo: input.state == ShortcutKeyState::Pressed,
                    ..ShortcutModifiers::default()
                };
                assert!(!send_virtual(&mut state, input, modifiers, None).1);
            }
            InputRoutingAction::ReleaseVirtualKeys { source } => {
                let target = state.input_routing.keyboard_target.unwrap();
                local_source_ended(&mut state, source, target);
            }
            _ => panic!("only key lifecycle actions"),
        }
    }
    assert!(generation_state(&state).menu_output.is_none());
    assert!(!generation_state(&state).super_tap);
    // A tap deliberately leaves a model-owned Super latch. Start the distinct
    // Alt+Tab cleanup scenario with a fresh controller rather than skipping its
    // pending selector callback or pretending the latch had been released.
    let mut state = window_state();
    let tab = mint_first(&mut state, 15, 8, VirtualKeyOrigin::Local);
    state.input_routing.modifiers.alt = true;
    assert!(
        send_virtual(
            &mut state,
            tab,
            ShortcutModifiers {
                alt: true,
                ..Default::default()
            },
            None
        )
        .1
    );
    assert!(switcher_state(&state).is_some());
    ended(&mut state, tab);
    assert!(switcher_state(&state).is_none());
    assert!(generation_state(&state).menu_output.is_none());
}

#[test]
fn closed_window_deliveries_share_the_bounded_budget_until_ordered_source_end() {
    let mut state = window_state();
    let mut sources = Vec::new();
    for _ in 0..MAX_OWNED_SOURCES {
        sources.push(mint_first(&mut state, 30, 7, VirtualKeyOrigin::Local));
    }
    KEYBOARD.with(|runtime| {
        let mut runtime = runtime.borrow_mut();
        let region = ShellInputTarget::Region {
            id: 0x4f534b,
            epoch: runtime.model.surface_epoch,
        };
        assert!(runtime.model.press(contact(7, None), region, 30).is_empty());
        assert_eq!(runtime.model.next_wake(), None);
    });
    for input in sources {
        ended(&mut state, input);
    }
    assert!(KEYBOARD.with(|runtime| runtime.borrow().model.deliveries.is_empty()));
    assert!(!mint(&mut state, 30, 7, VirtualKeyOrigin::Local).is_empty());
}
