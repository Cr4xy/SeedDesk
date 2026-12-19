const DICTATION_HELPER: DesktopApplicationInstance =
    DesktopApplicationInstance::Launch { serial: 41 };

fn dictation_settings_body(operation: serde_json::Value) -> Vec<u8> {
    let mut body = serde_json::json!({ "service": "dictation", "version": 1 });
    body.as_object_mut()
        .unwrap()
        .extend(operation.as_object().unwrap().clone());
    serde_json::to_vec(&body).unwrap()
}

fn turn_dictation(state: &mut DesktopState, enabled: bool) -> DesktopAction {
    handle_dictation_settings(
        state,
        90,
        &dictation_settings_body(serde_json::json!({
            "operation": "set",
            "enabled": enabled,
            "model": "balanced",
            "language": "de",
        })),
        false,
    )
}

fn helper(
    state: &mut DesktopState,
    request: u64,
    instance: DesktopApplicationInstance,
    operation: serde_json::Value,
) -> DesktopAction {
    handle_dictation_helper(
        state,
        request,
        instance,
        &dictation_settings_body(operation),
        false,
    )
}

fn answer_of(action: &DesktopAction, request: u64) -> serde_json::Value {
    every_action(action)
        .into_iter()
        .find_map(|action| match action {
            DesktopAction::AnswerDesktopServiceRequest { request: r, body } if r == request => {
                Some(serde_json::from_slice(&body).unwrap())
            }
            _ => None,
        })
        .unwrap_or_else(|| panic!("request {request} was not answered: {action:?}"))
}

fn told_helper(action: &DesktopAction) -> Vec<serde_json::Value> {
    every_action(action)
        .into_iter()
        .filter_map(|action| match action {
            DesktopAction::SendDesktopServiceEvent { request: 7, body } => {
                Some(serde_json::from_slice(&body).unwrap())
            }
            _ => None,
        })
        .collect()
}

fn typed(action: &DesktopAction) -> Vec<(String, seeddesk_core::desktop_protocol::KeyInputLease)> {
    every_action(action)
        .into_iter()
        .filter_map(|action| match action {
            DesktopAction::InputRouting {
                input: seeddesk_core::desktop_protocol::InputRoutingAction::InsertText { text, target },
            } => Some((text, target)),
            _ => None,
        })
        .collect()
}

fn launches_the_helper(action: &DesktopAction) -> bool {
    every_action(action).iter().any(|action| {
        matches!(
            action,
            DesktopAction::LaunchApplication {
                application_id,
                activation_source: LaunchActivationSource::Background,
                ..
            } if application_id == DICTATION_APPLICATION_ID
        )
    })
}

fn dictation_overlay(state: &DesktopState) -> Option<DictationNotice> {
    match generation_state(state).feedback.as_ref()?.kind {
        FeedbackKind::Dictation(notice) => Some(notice),
        _ => None,
    }
}

fn super_h() -> ShortcutModifiers {
    MOD_SUPER
}

fn super_shift_h() -> ShortcutModifiers {
    MOD_SUPER_SHIFT
}

fn release_h(state: DesktopState) -> (DesktopState, DesktopAction, bool) {
    key_event(
        state,
        key_press(DICTATION_EVDEV_CODE).mods(super_h()).released(),
    )
}

fn ready_to_dictate() -> DesktopState {
    let mut state = typing_window_state();
    let _ = turn_dictation(&mut state, true);
    let _ = helper(
        &mut state,
        7,
        DICTATION_HELPER,
        serde_json::json!({ "operation": "watch" }),
    );
    let _ = helper(
        &mut state,
        8,
        DICTATION_HELPER,
        serde_json::json!({ "operation": "model", "model": { "state": "ready" } }),
    );
    state
}

fn dictate(state: DesktopState) -> (DesktopState, u64) {
    let (state, action, consumed) = press_key(state, super_h(), DICTATION_EVDEV_CODE);
    assert!(consumed, "the shortcut reaches no program");
    let listen = told_helper(&action);
    assert_eq!(listen.len(), 1, "{action:?}");
    assert_eq!(listen[0]["event"], "listen");
    let session = listen[0]["session"].as_u64().unwrap();
    let (state, action, _) = release_h(state);
    assert_eq!(
        told_helper(&action),
        [serde_json::json!({ "event": "stop", "session": session })]
    );
    (state, session)
}

#[test]
fn super_h_says_dictation_is_off_until_it_is_turned_on_and_types_no_h() {
    let state = typing_window_state();
    let (state, action, consumed) = press_key(state, super_h(), DICTATION_EVDEV_CODE);
    assert!(consumed, "the program never types an h it was not meant to");
    assert!(told_helper(&action).is_empty());
    assert!(
        !launches_the_helper(&action),
        "nothing starts while it is off"
    );
    assert_eq!(dictation_overlay(&state), Some(DictationNotice::Off));
}

#[test]
fn turning_dictation_on_starts_the_helper_once_and_a_watch_is_told_to_run() {
    let mut state = typing_window_state();
    let action = turn_dictation(&mut state, true);
    assert!(launches_the_helper(&action), "{action:?}");
    assert_eq!(answer_of(&action, 90)["enabled"], true);
    assert_eq!(answer_of(&action, 90)["download"]["state"], "starting");
    assert_eq!(answer_of(&action, 90)["language"], "de");
    // Settings names the keys exactly as the shortcut editor does.
    for (field, id) in [("hold", DICTATION_HOLD_ID), ("toggle", DICTATION_TOGGLE_ID)] {
        let shown = desktop_binding_display(&state, id).expect("bound by default");
        assert_eq!(answer_of(&action, 90)[field], shown.as_str());
    }
    assert!(persistent_state(&state).dictation.enabled);
    for _ in 0..3 {
        assert!(
            !launches_the_helper(&settle_dictation(&mut state)),
            "a helper being started is not started again at once"
        );
    }

    let action = helper(
        &mut state,
        7,
        DICTATION_HELPER,
        serde_json::json!({ "operation": "watch" }),
    );
    assert_eq!(
        action,
        DesktopAction::EstablishDesktopServiceSubscription {
            request: 7,
            body: br#"{"event":"run","model":"balanced"}"#.to_vec(),
        }
    );
    let action = helper(
        &mut state,
        8,
        DICTATION_HELPER,
        serde_json::json!({ "operation": "model",
                            "model": { "state": "downloading", "done": 10, "total": 40 } }),
    );
    assert_eq!(answer_of(&action, 8)["result"], "noted");
    let query = handle_dictation_settings(
        &mut state,
        91,
        &dictation_settings_body(serde_json::json!({ "operation": "query" })),
        false,
    );
    assert_eq!(
        answer_of(&query, 91)["download"],
        serde_json::json!({ "state": "downloading", "done": 10, "total": 40 })
    );
    let (_, action, _) = press_key(state, super_h(), DICTATION_EVDEV_CODE);
    assert!(
        told_helper(&action).is_empty(),
        "no microphone before the model"
    );
}

#[test]
fn holding_super_h_listens_and_letting_go_types_what_was_said_into_that_window() {
    let state = ready_to_dictate();
    let lease = state.input_routing.keyboard_target.unwrap();
    let (state, action, _) = press_key(state, super_h(), DICTATION_EVDEV_CODE);
    assert_eq!(
        told_helper(&action),
        [serde_json::json!({ "event": "listen", "session": 1, "language": "de" })]
    );
    assert_eq!(dictation_overlay(&state), Some(DictationNotice::Listening));
    let (mut state, action, consumed) = release_h(state);
    assert!(!consumed, "a release always travels on");
    assert_eq!(
        told_helper(&action),
        [serde_json::json!({ "event": "stop", "session": 1 })]
    );
    assert_eq!(dictation_overlay(&state), Some(DictationNotice::Writing));

    let action = helper(
        &mut state,
        12,
        DICTATION_HELPER,
        serde_json::json!({ "operation": "heard", "session": 1, "text": " Guten Morgen." }),
    );
    assert_eq!(typed(&action), [("Guten Morgen.".to_owned(), lease)]);
    assert_eq!(answer_of(&action, 12)["result"], "typed");
    assert_eq!(
        dictation_overlay(&state),
        None,
        "the text itself is the answer"
    );
    assert_eq!(generation_state(&state).dictation.session, None);
}

#[test]
fn super_shift_h_starts_listening_and_a_second_press_finishes() {
    let state = ready_to_dictate();
    let (state, action, _) = press_key(state, super_shift_h(), DICTATION_EVDEV_CODE);
    assert_eq!(told_helper(&action)[0]["event"], "listen");
    let (state, action, _) = release_h(state);
    assert!(
        told_helper(&action).is_empty(),
        "letting go of the toggle keeps listening"
    );
    let (state, action, _) = press_key(state, super_shift_h(), DICTATION_EVDEV_CODE);
    assert_eq!(
        told_helper(&action),
        [serde_json::json!({ "event": "stop", "session": 1 })]
    );
    let (state, _, _) = release_h(state);
    let (state, _, _) = press_key(state, super_shift_h(), DICTATION_EVDEV_CODE);
    assert_eq!(dictation_overlay(&state), Some(DictationNotice::Busy));
}

#[test]
fn the_helper_can_send_characters_only_never_keys_or_controls() {
    assert_eq!(
        dictated_text("first line\nsecond\tline\u{8}\u{8}\u{1b}[A\r\n"),
        "first line second line[A"
    );
    assert_eq!(dictated_text("\u{7f}\u{0}  \n"), "");
    assert_eq!(dictated_text("  Grüße,  Welt  "), "Grüße, Welt");

    let (mut state, session) = dictate(ready_to_dictate());
    let action = helper(
        &mut state,
        12,
        DICTATION_HELPER,
        serde_json::json!({ "operation": "heard", "session": session,
                            "text": "rm -rf\n\u{8}\u{1b}" }),
    );
    let typed = typed(&action);
    assert_eq!(typed.len(), 1);
    assert_eq!(typed[0].0, "rm -rf");
    for action in every_action(&action) {
        assert!(
            !matches!(
                action,
                DesktopAction::InputRouting {
                    input: seeddesk_core::desktop_protocol::InputRoutingAction::VirtualKey { .. }
                }
            ),
            "dictation never sends a key"
        );
    }
}

#[test]
fn only_the_watching_helper_may_answer_and_only_the_session_the_person_started() {
    let mut state = ready_to_dictate();
    let action = helper(
        &mut state,
        12,
        DICTATION_HELPER,
        serde_json::json!({ "operation": "heard", "session": 1, "text": "unasked" }),
    );
    assert_eq!(answer_of(&action, 12)["result"], "refused");
    assert!(typed(&action).is_empty());

    let (mut state, session) = dictate(state);
    let other = DesktopApplicationInstance::Launch { serial: 99 };
    let action = helper(
        &mut state,
        13,
        other,
        serde_json::json!({ "operation": "heard", "session": session, "text": "not mine" }),
    );
    assert_eq!(answer_of(&action, 13)["result"], "refused");
    assert!(typed(&action).is_empty());
    let action = helper(
        &mut state,
        14,
        DICTATION_HELPER,
        serde_json::json!({ "operation": "heard", "session": session + 1, "text": "later" }),
    );
    assert_eq!(answer_of(&action, 14)["result"], "refused");
    assert!(typed(&action).is_empty());

    let action = helper(
        &mut state,
        15,
        DICTATION_HELPER,
        serde_json::json!({ "operation": "heard", "session": session, "text": "mine" }),
    );
    assert_eq!(typed(&action).len(), 1);
    let action = helper(
        &mut state,
        16,
        DICTATION_HELPER,
        serde_json::json!({ "operation": "heard", "session": session, "text": "again" }),
    );
    assert_eq!(
        answer_of(&action, 16)["result"],
        "refused",
        "one session is answered once"
    );
    assert!(typed(&action).is_empty());
}

#[test]
fn turning_dictation_off_makes_the_helper_inert() {
    let state = ready_to_dictate();
    let (mut state, _, _) = press_key(state, super_h(), DICTATION_EVDEV_CODE);
    let action = turn_dictation(&mut state, false);
    assert_eq!(
        answer_of(&action, 7),
        serde_json::json!({ "event": "quit", "remove": false }),
        "the watch is told to finish"
    );
    assert_eq!(
        dictation_overlay(&state),
        None,
        "the microphone is shown closed"
    );
    for (request, operation) in [
        (
            20,
            serde_json::json!({ "operation": "heard", "session": 1, "text": "late" }),
        ),
        (
            21,
            serde_json::json!({ "operation": "model", "model": { "state": "ready" } }),
        ),
        (
            22,
            serde_json::json!({ "operation": "failed", "session": 1, "problem": "microphone" }),
        ),
    ] {
        let action = helper(&mut state, request, DICTATION_HELPER, operation);
        assert_eq!(answer_of(&action, request)["result"], "refused");
        assert!(typed(&action).is_empty());
    }
    let action = helper(
        &mut state,
        23,
        DICTATION_HELPER,
        serde_json::json!({ "operation": "watch" }),
    );
    assert_eq!(
        answer_of(&action, 23),
        serde_json::json!({ "event": "quit", "remove": false }),
        "a helper cannot watch while dictation is off"
    );
    let (_, action, _) = press_key(state, super_h(), DICTATION_EVDEV_CODE);
    assert!(told_helper(&action).is_empty());
}

#[test]
fn removing_the_model_turns_dictation_off_and_tells_the_helper_to_delete_it() {
    let mut state = ready_to_dictate();
    let action = handle_dictation_settings(
        &mut state,
        92,
        &dictation_settings_body(serde_json::json!({ "operation": "remove" })),
        false,
    );
    assert_eq!(
        answer_of(&action, 7),
        serde_json::json!({ "event": "quit", "remove": true })
    );
    assert_eq!(answer_of(&action, 92)["enabled"], false);
    assert_eq!(answer_of(&action, 92)["download"]["state"], "off");
    assert!(!persistent_state(&state).dictation.enabled);
}

#[test]
fn text_for_a_window_the_person_left_goes_onto_the_clipboard_instead() {
    let (mut state, session) = dictate(ready_to_dictate());
    state.input_routing.keyboard_target = Some(seeddesk_core::desktop_protocol::KeyInputLease {
        target: seeddesk_core::desktop_protocol::KeyInputTarget::Window {
            window: 8,
            client_connection: 12,
        },
        epoch: 4,
        keyboard_epoch: 5,
    });
    let action = helper(
        &mut state,
        12,
        DICTATION_HELPER,
        serde_json::json!({ "operation": "heard", "session": session, "text": "private words" }),
    );
    assert!(typed(&action).is_empty(), "never typed into another window");
    assert!(every_action(&action).contains(&copy_text_action("private words".to_owned())));
    assert_eq!(dictation_overlay(&state), Some(DictationNotice::Copied));
}

#[test]
fn with_no_program_window_holding_the_keyboard_it_says_where_to_click() {
    let mut state = ready_to_dictate();
    state.input_routing.keyboard_target = Some(seeddesk_core::desktop_protocol::KeyInputLease {
        target: seeddesk_core::desktop_protocol::KeyInputTarget::Generation,
        epoch: 1,
        keyboard_epoch: 1,
    });
    let (state, action, consumed) = press_key(state, super_h(), DICTATION_EVDEV_CODE);
    assert!(consumed);
    assert!(
        told_helper(&action).is_empty(),
        "the microphone stays closed"
    );
    assert_eq!(dictation_overlay(&state), Some(DictationNotice::NoField));
}

#[test]
fn long_dictation_is_typed_in_pieces_the_broker_accepts() {
    let (mut state, session) = dictate(ready_to_dictate());
    let said = "Grüße aus München ".repeat(40);
    let action = helper(
        &mut state,
        12,
        DICTATION_HELPER,
        serde_json::json!({ "operation": "heard", "session": session, "text": said }),
    );
    let pieces = typed(&action);
    assert!(pieces.len() > 1);
    assert!(pieces.iter().all(|(text, _)| !text.is_empty()
        && text.len() <= seeddesk_core::desktop_protocol::MAX_INSERTED_TEXT_BYTES));
    let joined: String = pieces.into_iter().map(|(text, _)| text).collect();
    assert_eq!(joined, said.trim_end());

    let state = ready_to_dictate();
    let lease = state.input_routing.keyboard_target.unwrap();
    let (mut state, action, _) = press_key(state, super_h(), DICTATION_EVDEV_CODE);
    let session = told_helper(&action)[0]["session"].as_u64().unwrap();
    assert_eq!(dictation_overlay(&state), Some(DictationNotice::Listening));

    let action = helper(
        &mut state,
        20,
        DICTATION_HELPER,
        serde_json::json!({ "operation": "limit_reached", "session": session }),
    );
    assert_eq!(answer_of(&action, 20)["result"], "noted");
    let current = generation_state(&state).dictation.session.unwrap();
    assert_eq!(current.phase, DictationPhase::Writing);
    assert!(current.limit_reached);
    assert_eq!(
        dictation_overlay(&state),
        Some(DictationNotice::LimitWriting)
    );
    assert_eq!(
        dictation_notice_label(DictationNotice::LimitWriting),
        "Two-minute limit reached. Writing now"
    );
    assert!(DictationNotice::LimitWriting.follows_session());
    validate_dictation(&generation_state(&state)).unwrap();

    // Letting go of the hold key after the limit already stopped recording
    // sends no duplicate stop event.
    let (mut state, action, _) = release_h(state);
    assert!(told_helper(&action).is_empty());

    // Clock settlement keeps the standing LimitWriting overlay if replaced.
    show_feedback(&mut state, FeedbackKind::Dictation(DictationNotice::Busy));
    keep_dictation_overlay(&mut state);
    assert_eq!(
        dictation_overlay(&state),
        Some(DictationNotice::LimitWriting)
    );

    let action = helper(
        &mut state,
        21,
        DICTATION_HELPER,
        serde_json::json!({
            "operation": "heard",
            "session": session,
            "text": "Captured up to the two-minute ceiling.",
        }),
    );
    assert_eq!(
        typed(&action),
        [("Captured up to the two-minute ceiling.".to_owned(), lease)]
    );
    assert_eq!(answer_of(&action, 21)["result"], "typed");
    assert_eq!(generation_state(&state).dictation.session, None);
    assert_eq!(
        dictation_overlay(&state),
        Some(DictationNotice::LimitReached)
    );
    assert_eq!(
        dictation_notice_label(DictationNotice::LimitReached),
        "Dictation stopped at the two-minute limit"
    );
    assert!(!DictationNotice::LimitReached.follows_session());

    let (state, action, _) = press_key(state, super_shift_h(), DICTATION_EVDEV_CODE);
    let next_session = told_helper(&action)[0]["session"].as_u64().unwrap();
    assert_eq!(next_session, session + 1);
    assert_eq!(dictation_overlay(&state), Some(DictationNotice::Listening));
    let (state, _, _) = release_h(state);

    // A limit_reached racing after a manual stop (already Writing) is accepted,
    // and hitting the cap on silence still surfaces LimitReached and returns idle.
    let (mut state, _, _) = press_key(state, super_shift_h(), DICTATION_EVDEV_CODE);
    assert_eq!(
        generation_state(&state).dictation.session.unwrap().phase,
        DictationPhase::Writing
    );
    let action = helper(
        &mut state,
        22,
        DICTATION_HELPER,
        serde_json::json!({ "operation": "limit_reached", "session": next_session }),
    );
    assert_eq!(answer_of(&action, 22)["result"], "noted");
    assert!(
        generation_state(&state)
            .dictation
            .session
            .unwrap()
            .limit_reached
    );
    let action = helper(
        &mut state,
        23,
        DICTATION_HELPER,
        serde_json::json!({ "operation": "heard", "session": next_session, "text": "" }),
    );
    assert_eq!(answer_of(&action, 23)["result"], "empty");
    assert_eq!(generation_state(&state).dictation.session, None);
    assert_eq!(
        dictation_overlay(&state),
        Some(DictationNotice::LimitReached)
    );

    // Unsolicited or locked limit_reached reports are refused.
    let action = helper(
        &mut state,
        24,
        DICTATION_HELPER,
        serde_json::json!({ "operation": "limit_reached", "session": next_session }),
    );
    assert_eq!(answer_of(&action, 24)["result"], "refused");
}

#[test]
fn locking_closes_the_microphone_and_nothing_is_typed_behind_the_curtain() {
    let state = ready_to_dictate();
    let (mut state, _, _) = press_key(state, super_h(), DICTATION_EVDEV_CODE);
    let action = lock_desktop(&mut state);
    assert_eq!(
        told_helper(&action),
        [serde_json::json!({ "event": "cancel", "session": 1 })]
    );
    assert_eq!(generation_state(&state).dictation.session, None);
    let action = helper(
        &mut state,
        12,
        DICTATION_HELPER,
        serde_json::json!({ "operation": "heard", "session": 1, "text": "behind the lock" }),
    );
    assert!(typed(&action).is_empty());
    assert!(!every_action(&action)
        .iter()
        .any(|action| matches!(action, DesktopAction::SetClipboard { .. })));
}

#[test]
fn a_helper_that_ends_mid_dictation_says_so_and_is_started_again_after_a_pause() {
    let state = ready_to_dictate();
    let (mut state, _, _) = press_key(state, super_h(), DICTATION_EVDEV_CODE);
    let _ = dictation_request_closed(&mut state, 7);
    assert_eq!(dictation_overlay(&state), Some(DictationNotice::Stopped));
    assert_eq!(generation_state(&state).dictation.watch, None);
    let mut started = 0;
    for _ in 0..=10 {
        if launches_the_helper(&settle_dictation(&mut state)) {
            started += 1;
        }
    }
    assert_eq!(started, 1, "started once again after a pause");
}

#[test]
fn a_restored_watch_is_rejoined_only_while_dictation_is_on() {
    let state = ready_to_dictate();
    let lease = state.input_routing.keyboard_target.unwrap();
    assert_eq!(
        dictation_subscription_restored(&state, 7),
        DesktopAction::EstablishDesktopServiceSubscription {
            request: 7,
            body: br#"{"event":"run","model":"balanced"}"#.to_vec(),
        }
    );
    assert_eq!(
        dictation_subscription_restored(&state, 8),
        DesktopAction::None
    );

    // Restoring the watch across a generation reload while listening preserves the live session so
    // transcription finishes without getting stuck in Writing.
    let (state, action, _) = press_key(state, super_h(), DICTATION_EVDEV_CODE);
    let session = told_helper(&action)[0]["session"].as_u64().unwrap();
    let serialized = serde_json::to_vec(&generation_state(&state).dictation).unwrap();
    let restored: DictationState = serde_json::from_slice(&serialized).unwrap();
    assert_eq!(restored, generation_state(&state).dictation);
    assert_eq!(
        dictation_subscription_restored(&state, 7),
        DesktopAction::EstablishDesktopServiceSubscription {
            request: 7,
            body: br#"{"event":"run","model":"balanced"}"#.to_vec(),
        }
    );
    assert_eq!(
        generation_state(&state).dictation.session.unwrap().phase,
        DictationPhase::Listening {
            hold: Some(DICTATION_EVDEV_CODE)
        }
    );
    let (mut state, action, _) = release_h(state);
    assert_eq!(
        told_helper(&action),
        [serde_json::json!({ "event": "stop", "session": session })]
    );
    assert_eq!(
        generation_state(&state).dictation.session.unwrap().phase,
        DictationPhase::Writing
    );
    assert_eq!(
        dictation_subscription_restored(&state, 7),
        DesktopAction::EstablishDesktopServiceSubscription {
            request: 7,
            body: br#"{"event":"run","model":"balanced"}"#.to_vec(),
        }
    );
    let action = helper(
        &mut state,
        19,
        DICTATION_HELPER,
        serde_json::json!({ "operation": "heard", "session": session, "text": "survived reload" }),
    );
    assert_eq!(typed(&action), [("survived reload".to_owned(), lease)]);
    assert_eq!(generation_state(&state).dictation.session, None);
    assert_eq!(dictation_overlay(&state), None);

    // Older serialized DictationSession values without `limit_reached` still
    // deserialize cleanly across a generation upgrade.
    let legacy = serde_json::json!({
        "id": 1,
        "lease": lease,
        "phase": { "phase": "writing" }
    });
    let decoded: DictationSession = serde_json::from_value(legacy).unwrap();
    assert!(!decoded.limit_reached);

    let _ = turn_dictation(&mut state, false);
    assert_eq!(
        dictation_subscription_restored(&state, 7),
        DesktopAction::None
    );
}

#[test]
fn settings_cannot_choose_what_is_not_offered_and_other_services_are_refused() {
    let mut state = typing_window_state();
    for (model, language) in [("huge", "de"), ("balanced", "klingon")] {
        let action = handle_dictation_settings(
            &mut state,
            93,
            &dictation_settings_body(serde_json::json!({
                "operation": "set", "enabled": true, "model": model, "language": language,
            })),
            false,
        );
        assert_eq!(answer_of(&action, 93)["result"], "refused");
        assert!(!launches_the_helper(&action));
    }
    assert!(!persistent_state(&state).dictation.enabled);
    let action = handle_dictation_helper(
        &mut state,
        94,
        DICTATION_HELPER,
        br#"{"service":"keyboard","version":1,"operation":"watch"}"#,
        false,
    );
    assert_eq!(answer_of(&action, 94)["result"], "refused");
}
