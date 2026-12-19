fn super_alt_s() -> ShortcutModifiers {
    MOD_SUPER_ALT
}

fn screen_reader_watch_body(operation: &str) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "service": "screen_reader",
        "version": 1,
        "operation": operation,
    }))
    .unwrap()
}

fn launches_the_screen_reader(action: &DesktopAction) -> bool {
    let mut found = false;
    let mut visit = vec![action];
    while let Some(action) = visit.pop() {
        match action {
            DesktopAction::LaunchApplication { application_id, .. } => {
                found |= application_id == SCREEN_READER_APPLICATION_ID;
            }
            DesktopAction::Batch { actions } => visit.extend(actions.iter()),
            _ => {}
        }
    }
    found
}

#[test]
fn super_alt_s_turns_the_screen_reader_on_and_its_supervisor_is_started() {
    let state = desk_state();
    assert!(
        !screen_reader_on(&state),
        "a fresh desktop has no screen reader"
    );
    let (state, action, consumed) = press_key(state, super_alt_s(), SCREEN_READER_EVDEV_CODE);
    assert!(consumed, "the switch reaches no application");
    assert!(screen_reader_on(&state));
    assert!(launches_the_screen_reader(&action), "{action:?}");
    let registered = generation_manifest(desktop_policy())
        .applications
        .into_iter()
        .any(|application| application.id == SCREEN_READER_APPLICATION_ID);
    assert!(registered, "the supervisor is a registered launch");
}

#[test]
fn the_switch_is_answered_on_the_lock_screen_too() {
    let state = locked_state();
    let (state, action, consumed) = press_key(state, super_alt_s(), SCREEN_READER_EVDEV_CODE);
    assert!(consumed);
    assert!(screen_reader_on(&state));
    assert!(launches_the_screen_reader(&action), "{action:?}");
    assert!(
        owned_generation_state(&state).locked(),
        "the switch unlocks nothing"
    );
}

#[test]
fn a_connected_supervisor_is_told_to_run_and_turning_the_reader_off_tells_it_to_stop() {
    let mut state = desk_state();
    let _ = toggle_screen_reader(&mut state);
    let action =
        handle_screen_reader_service(&mut state, 7, &screen_reader_watch_body("watch"), false);
    assert_eq!(
        action,
        DesktopAction::EstablishDesktopServiceSubscription {
            request: 7,
            body: br#"{"run":true}"#.to_vec(),
        }
    );
    assert_eq!(generation_state(&state).screen_reader_watch, Some(7));
    assert_eq!(
        settle_screen_reader(&mut state),
        DesktopAction::None,
        "a connected supervisor is not started twice"
    );

    let action = toggle_screen_reader(&mut state);
    assert!(!screen_reader_on(&state));
    assert_eq!(
        action,
        DesktopAction::AnswerDesktopServiceRequest {
            request: 7,
            body: br#"{"run":false}"#.to_vec(),
        }
    );
    assert_eq!(generation_state(&state).screen_reader_watch, None);
}

#[test]
fn a_watch_while_the_reader_is_off_is_answered_with_stop() {
    let mut state = desk_state();
    let action =
        handle_screen_reader_service(&mut state, 3, &screen_reader_watch_body("watch"), false);
    assert_eq!(
        action,
        DesktopAction::AnswerDesktopServiceRequest {
            request: 3,
            body: br#"{"run":false}"#.to_vec(),
        }
    );
    assert_eq!(generation_state(&state).screen_reader_watch, None);
    let refused = handle_screen_reader_service(&mut state, 4, b"{\"service\":\"other\"}", false);
    assert!(matches!(
        refused,
        DesktopAction::AnswerDesktopServiceRequest { request: 4, .. }
    ));
}

#[test]
fn a_reader_the_person_quit_turns_the_switch_off_and_a_crashed_one_is_started_again_later() {
    let mut state = desk_state();
    let _ = toggle_screen_reader(&mut state);
    let _ = handle_screen_reader_service(&mut state, 9, &screen_reader_watch_body("watch"), false);

    // A crash: the watch closes and nothing says the person quit.
    let _ = screen_reader_request_closed(&mut state, 9);
    assert_eq!(generation_state(&state).screen_reader_watch, None);
    assert!(screen_reader_on(&state));
    let mut started = 0;
    for _ in 0..=10 {
        if launches_the_screen_reader(&settle_screen_reader(&mut state)) {
            started += 1;
        }
    }
    assert_eq!(
        started, 1,
        "a reader that ended is started once again after a pause"
    );

    let action =
        handle_screen_reader_service(&mut state, 11, &screen_reader_watch_body("ended"), false);
    assert!(matches!(
        action,
        DesktopAction::AnswerDesktopServiceRequest { request: 11, .. }
    ));
    assert!(!screen_reader_on(&state));
    for _ in 0..=20 {
        assert!(!launches_the_screen_reader(&settle_screen_reader(
            &mut state
        )));
    }
}

#[test]
fn a_key_is_reported_with_the_seats_own_symbol_code_and_modifiers() {
    let mut state = desk_state();
    let mut policy = desktop_policy().keyboard;
    policy.rules = "evdev".to_owned();
    policy.model = "pc105".to_owned();
    policy.layout = "us".to_owned();
    policy.variant = String::new();
    policy.options = String::new();
    state.keyboard.policy = Some(policy);
    state.keyboard.timestamp_millis = 1234;
    let shifted_a = reported_key(&state, &key_press(30).mods(MOD_SHIFT).with_text('A')).unwrap();
    assert_eq!(shifted_a.keysym, 0x41, "Shift+A is the symbol A");
    assert_eq!(
        shifted_a.keycode, 38,
        "the X11 code is the evdev code plus eight"
    );
    assert_eq!(shifted_a.modifiers, 1, "Shift");
    assert_eq!(shifted_a.text, "A");
    assert!(shifted_a.is_text);
    assert!(shifted_a.pressed);
    assert_eq!(shifted_a.timestamp_millis, 1234);

    let insert = reported_key(&state, &key_press(110).released()).unwrap();
    assert_eq!(insert.keysym, 0xff63, "Insert, the reader's own modifier");
    assert_eq!(insert.text, "Insert");
    assert!(!insert.is_text);
    assert!(!insert.pressed);
}

#[test]
fn the_screen_reader_hears_nothing_while_off_or_behind_a_curtain() {
    let key = key_press(30).with_text('a');
    let state = desk_state();
    assert!(!screen_reader_takes_key(&state, &key));
    let mut locked = locked_state();
    let _ = toggle_screen_reader(&mut locked);
    assert!(!screen_reader_takes_key(&locked, &key));
}

#[test]
fn keys_are_reported_only_while_the_supervisor_watch_is_held() {
    let key = key_press(30).with_text('a');
    let mut policy = desktop_policy().keyboard;
    policy.rules = "evdev".to_owned();
    policy.model = "pc105".to_owned();
    policy.layout = "us".to_owned();
    policy.variant = String::new();
    policy.options = String::new();
    let _ = crate::screen_reader::take_reported_keys();

    let mut state = desk_state();
    state.keyboard.policy = Some(policy.clone());
    let _ = toggle_screen_reader(&mut state);
    let _ = screen_reader_takes_key(&state, &key);
    assert_eq!(
        crate::screen_reader::take_reported_keys(),
        0,
        "a reader that is on but not running hears nothing"
    );

    let _ = handle_screen_reader_service(&mut state, 7, &screen_reader_watch_body("watch"), false);
    let _ = screen_reader_takes_key(&state, &key);
    assert_eq!(crate::screen_reader::take_reported_keys(), 1);
    let released = KeyPress {
        state: ShortcutKeyState::Released,
        text: None,
        ..key
    };
    let _ = screen_reader_takes_key(&state, &released);
    assert_eq!(crate::screen_reader::take_reported_keys(), 1);

    let mut locked = locked_state();
    locked.keyboard.policy = Some(policy);
    let _ = toggle_screen_reader(&mut locked);
    let _ = handle_screen_reader_service(&mut locked, 8, &screen_reader_watch_body("watch"), false);
    assert_eq!(generation_state(&locked).screen_reader_watch, Some(8));
    let _ = screen_reader_takes_key(&locked, &key);
    assert_eq!(
        crate::screen_reader::take_reported_keys(),
        0,
        "the lock screen's keys are the person's alone"
    );

    let _ = screen_reader_request_closed(&mut state, 7);
    let _ = screen_reader_takes_key(&state, &key);
    assert_eq!(
        crate::screen_reader::take_reported_keys(),
        0,
        "a reader that ended hears nothing until it runs again"
    );
}

#[test]
fn the_screen_reader_hears_nothing_typed_at_a_permission_question() {
    let key = key_press(30).with_text('a');
    for (kind, owner, reported) in [
        ("menu", InteractionOwner::Shell, 1),
        ("consent", InteractionOwner::PortalConsent, 0),
        ("shortcut", InteractionOwner::ShortcutPrompt, 0),
    ] {
        let mut state = interaction_underlay(kind);
        let mut policy = desktop_policy().keyboard;
        policy.rules = "evdev".to_owned();
        policy.model = "pc105".to_owned();
        policy.layout = "us".to_owned();
        policy.variant = String::new();
        policy.options = String::new();
        state.keyboard.policy = Some(policy);
        let _ = toggle_screen_reader(&mut state);
        let _ =
            handle_screen_reader_service(&mut state, 7, &screen_reader_watch_body("watch"), false);
        assert_eq!(
            InteractionRoute::of(&state).keyboard(),
            owner,
            "{kind} has the keyboard"
        );
        let _ = crate::screen_reader::take_reported_keys();
        assert!(!screen_reader_takes_key(&state, &key));
        assert_eq!(
            crate::screen_reader::take_reported_keys(),
            reported,
            "{kind}"
        );
    }
}

fn service_answer(action: &DesktopAction, wanted: u64) -> Option<Vec<u8>> {
    let mut visit = vec![action];
    while let Some(action) = visit.pop() {
        match action {
            DesktopAction::AnswerDesktopServiceRequest { request, body } if *request == wanted => {
                return Some(body.clone());
            }
            DesktopAction::Batch { actions } => visit.extend(actions.iter()),
            _ => {}
        }
    }
    None
}

#[test]
fn settings_turns_the_screen_reader_on_and_is_told_where_it_stands() {
    use seeddesk_ui::accessibility::service::{Change, Reply, Request};
    let mut state = desk_state();
    let asked = serde_json::to_vec(&Request::new(None)).unwrap();
    let action = handle_accessibility_service(&mut state, 4, &asked, false);
    let Ok(Reply::Current { aids }) =
        serde_json::from_slice::<Reply>(&service_answer(&action, 4).expect("answered"))
    else {
        panic!("a question is answered with where things stand");
    };
    assert!(!aids.screen_reader);
    assert!(
        !launches_the_screen_reader(&action),
        "asking changes nothing"
    );

    let on = serde_json::to_vec(&Request::new(Some(Change::ScreenReader { on: true }))).unwrap();
    let action = handle_accessibility_service(&mut state, 5, &on, false);
    assert!(screen_reader_on(&state));
    assert!(launches_the_screen_reader(&action), "{action:?}");
    let Ok(Reply::Current { aids }) =
        serde_json::from_slice::<Reply>(&service_answer(&action, 5).expect("answered"))
    else {
        panic!("a change is answered with where things now stand");
    };
    assert!(aids.screen_reader);

    let refused = handle_accessibility_service(&mut state, 6, &on, true);
    assert!(matches!(
        serde_json::from_slice::<Reply>(&service_answer(&refused, 6).expect("answered")),
        Ok(Reply::Unavailable { .. })
    ));
}
