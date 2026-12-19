fn settled_polkit_paste_state(conversation: u64) -> DesktopState {
    let mut state = desk_state();
    open_polkit_prompt(&mut state, 910, conversation);
    fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
    state
}

#[track_caller]
fn polkit_paste_read(state: &mut DesktopState) -> u64 {
    let action = paste_into_polkit_prompt(state);
    let (request, mime_types) = expect_read_clipboard(&action);
    assert_eq!(mime_types, PLAIN_TEXT_MIME_TYPES);
    request
}

fn polkit_paste_text(state: &mut DesktopState, request: u64, text: &str) {
    accept_polkit_paste(
        state,
        request,
        Some(ClipboardText {
            mime_type: PLAIN_TEXT_MIME_TYPES[0].to_owned(),
            text: text.to_owned(),
        }),
    );
}

fn polkit_test_key(code: u32, text: Option<char>) -> KeyPress {
    let mut key = key_press(code);
    key.text = text;
    key
}

#[test]
fn polkit_paste_is_explicit_masked_bounded_and_never_submits() {
    let _clock = StableTargetClock::new();
    let mut state = settled_polkit_paste_state(501);
    let request = polkit_paste_read(&mut state);
    assert!(polkit_paste_pending(request));
    polkit_paste_text(&mut state, request, "synthetic-秘密");
    assert!(!polkit_paste_pending(request));
    assert_eq!(
        crate::polkit::secret_len(501),
        "synthetic-秘密".chars().count()
    );
    assert!(generation_state(&state).authentication.is_some());
    assert!(!serde_json::to_string(&state)
        .unwrap()
        .contains("synthetic-秘密"));
    assert!(!format!("{:?}", state.scene).contains("synthetic-秘密"));
    let request = polkit_paste_read(&mut state);
    polkit_paste_text(
        &mut state,
        request,
        &"x".repeat(MAX_SESSION_SECRET_BYTES + 1),
    );
    assert_eq!(
        crate::polkit::secret_len(501),
        "synthetic-秘密".chars().count()
    );
    assert!(generation_state(&state)
        .authentication
        .as_ref()
        .unwrap()
        .paste_error
        .is_some());
    let request = polkit_paste_read(&mut state);
    polkit_paste_text(&mut state, request, "changed\ncredential");
    assert_eq!(
        crate::polkit::secret_len(501),
        "synthetic-秘密".chars().count()
    );
    cancel_polkit_prompt(&mut state);
}

#[test]
fn polkit_paste_rejects_old_reads_after_edits_and_newer_pastes() {
    let _clock = StableTargetClock::new();
    let mut state = settled_polkit_paste_state(502);
    let old = polkit_paste_read(&mut state);
    let new = polkit_paste_read(&mut state);
    polkit_paste_text(&mut state, old, "old");
    assert_eq!(crate::polkit::secret_len(502), 0);
    assert!(polkit_paste_pending(new));
    polkit_paste_text(&mut state, new, "new");
    assert_eq!(crate::polkit::secret_len(502), 3);
    for key in [
        polkit_test_key(30, Some('a')),
        polkit_test_key(BACKSPACE_EVDEV_CODE, None),
        key_press(CLEAR_LINE_EVDEV_CODE).mods(MOD_CTRL),
    ] {
        let request = polkit_paste_read(&mut state);
        handle_polkit_key(&mut state, key);
        let length = crate::polkit::secret_len(502);
        polkit_paste_text(&mut state, request, "late");
        assert_eq!(crate::polkit::secret_len(502), length);
    }
    cancel_polkit_prompt(&mut state);
}

#[test]
fn polkit_paste_is_dropped_on_submit_cancel_lock_reload_and_replacement() {
    let _clock = StableTargetClock::new();
    for end in 0..5 {
        let mut state = settled_polkit_paste_state(503);
        let request = polkit_paste_read(&mut state);
        match end {
            0 => {
                submit_polkit_prompt(&mut state);
            }
            1 => {
                cancel_polkit_prompt(&mut state);
            }
            2 => {
                lock_desktop(&mut state);
            }
            3 => {
                discard_restored_polkit_prompt(&mut state);
            }
            _ => {
                polkit_service_request_closed(&mut state, 910);
            }
        }
        assert!(!polkit_paste_pending(request));
        if end != 2 {
            open_polkit_prompt(&mut state, 911, 503);
        }
        polkit_paste_text(&mut state, request, "stale");
        assert_eq!(crate::polkit::secret_len(503), 0);
        cancel_polkit_prompt(&mut state);
    }
}

#[test]
fn polkit_paste_arrival_and_hidden_field_guards_drop_input() {
    let _clock = StableTargetClock::new();
    let mut state = desk_state();
    open_polkit_prompt(&mut state, 912, 504);
    let paste = key_press(PASTE_EVDEV_CODE).mods(MOD_CTRL);
    assert_eq!(
        handle_polkit_key(&mut state, paste).unwrap().0,
        DesktopAction::None
    );
    assert!(polkit_shield_key(&state, &paste));
    fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
    assert!(polkit_shield_key(&state, &paste.released()));
    let (request, _) = expect_read_clipboard(&handle_polkit_key(&mut state, paste).unwrap().0);
    state.display_change = DisplayChange::Pending {
        id: 7,
        remaining_millis: 15_000,
    };
    settle_polkit_prompt(&mut state);
    state.display_change = DisplayChange::Idle;
    polkit_paste_text(&mut state, request, "hidden");
    assert_eq!(crate::polkit::secret_len(504), 0);
    let shift_insert = key_press(110).mods(MOD_SHIFT);
    assert!(matches!(
        handle_polkit_key(&mut state, shift_insert).unwrap().0,
        DesktopAction::ReadClipboard { .. }
    ));
    cancel_polkit_prompt(&mut state);
}

fn open_polkit_factor(state: &mut DesktopState, request: u64, conversation: u64) {
    let mut body: serde_json::Value =
        serde_json::from_slice(&polkit_body(4242, 42_420, conversation)).unwrap();
    body["info_only"] = true.into();
    body["notes"] = serde_json::json!(["Touch the fingerprint sensor"]);
    assert_eq!(
        handle_polkit_service_request(
            state,
            request,
            SEEDTERM_APPLICATION_ID.to_owned(),
            DesktopApplicationInstance::Launch { serial: 7 },
            polkit_origin(4242, 42_420),
            serde_json::to_vec(&body).unwrap(),
            false
        ),
        DesktopAction::None
    );
}

fn polkit_factor_update(
    state: &mut DesktopState,
    conversation: u64,
    info_only: bool,
    notes: Vec<String>,
) -> DesktopAction {
    let body = serde_json::to_vec(&crate::polkit::RelayCall::AuthenticationUpdate {
        version: crate::polkit::RELAY_VERSION,
        conversation,
        process_pid: 4242,
        process_start_ticks: 42_420,
        prompt: if info_only {
            "Follow the authentication instructions"
        } else {
            "Password"
        }
        .to_owned(),
        notes,
        info_only,
        factor_error: false,
    })
    .unwrap();
    handle_polkit_service_request(
        state,
        981,
        SEEDTERM_APPLICATION_ID.to_owned(),
        DesktopApplicationInstance::Launch { serial: 7 },
        polkit_origin(4242, 42_420),
        body,
        false,
    )
}

#[test]
fn polkit_info_only_factor_is_live_cancellable_and_cannot_submit_or_paste() {
    let _clock = StableTargetClock::new();
    let mut state = desk_state();
    open_polkit_factor(&mut state, 980, 601);
    fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
    let prompt = generation_state(&state).authentication.clone().unwrap();
    assert!(prompt.info_only);
    assert_eq!(prompt.notes, ["Touch the fingerprint sensor"]);
    assert_eq!(submit_polkit_prompt(&mut state), DesktopAction::None);
    assert_eq!(paste_into_polkit_prompt(&mut state), DesktopAction::None);
    assert_eq!(
        handle_polkit_key(&mut state, polkit_test_key(30, Some('a')))
            .unwrap()
            .0,
        DesktopAction::None
    );
    assert_eq!(crate::polkit::secret_len(601), 0);
    assert!(generation_state(&state).authentication.is_some());
    assert_eq!(
        polkit_answer(cancel_polkit_prompt(&mut state)),
        crate::polkit::RelayAnswer::Cancel {
            version: crate::polkit::RELAY_VERSION
        }
    );
    assert!(generation_state(&state).authentication.is_none());
}

#[test]
fn polkit_factor_updates_keep_the_anchor_and_guard_each_typed_transition() {
    let _clock = StableTargetClock::new();
    let mut state = desk_state();
    open_polkit_factor(&mut state, 980, 602);
    fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
    let held = polkit_test_key(RETURN_EVDEV_CODE, None);
    assert!(polkit_shield_key(&state, &held));
    assert_eq!(
        polkit_answer(polkit_factor_update(
            &mut state,
            602,
            false,
            vec!["Use your password instead".into()]
        )),
        crate::polkit::RelayAnswer::Ready {
            version: crate::polkit::RELAY_VERSION
        }
    );
    let prompt = generation_state(&state).authentication.clone().unwrap();
    assert_eq!(prompt.broker_request, 980);
    assert!(!prompt.info_only);
    assert!(polkit_settle_wait(&prompt).is_some());
    assert_eq!(submit_polkit_prompt(&mut state), DesktopAction::None);
    fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
    assert!(polkit_shield_key(&state, &held.released()));
    let request = polkit_paste_read(&mut state);
    handle_polkit_key(&mut state, polkit_test_key(30, Some('x')));
    polkit_factor_update(&mut state, 602, true, vec!["Touch the sensor again".into()]);
    polkit_paste_text(&mut state, request, "stale password");
    assert_eq!(crate::polkit::secret_len(602), 0);
    polkit_service_request_closed(&mut state, 981);
    assert!(
        generation_state(&state).authentication.is_some(),
        "an update's close cannot close its anchor"
    );
    polkit_service_request_closed(&mut state, 980);
    assert!(generation_state(&state).authentication.is_none());
}

#[test]
fn polkit_factor_updates_reject_stale_lifetimes_and_foreign_subjects() {
    let _clock = StableTargetClock::new();
    let mut state = desk_state();
    open_polkit_factor(&mut state, 980, 603);
    assert_eq!(
        polkit_answer(polkit_factor_update(&mut state, 604, false, Vec::new())),
        crate::polkit::RelayAnswer::Cancel {
            version: crate::polkit::RELAY_VERSION
        }
    );
    for difference in 0..5 {
        let mut origin = polkit_origin(4242, 42_420);
        let mut serial = 7;
        let mut application = SEEDTERM_APPLICATION_ID.to_owned();
        let mut notes = Vec::new();
        match difference {
            0 => serial = 8,
            1 => application = "other-application".to_owned(),
            2 => origin.peer.start_ticks += 1,
            3 => origin.delegated.as_mut().unwrap().start_ticks += 1,
            _ => notes.push("x".repeat(crate::polkit::MAX_DISPLAY_TEXT_BYTES + 1)),
        }
        let body = serde_json::to_vec(&crate::polkit::RelayCall::AuthenticationUpdate {
            version: crate::polkit::RELAY_VERSION,
            conversation: 603,
            process_pid: 4242,
            process_start_ticks: origin.delegated.as_ref().unwrap().start_ticks,
            prompt: "Password".into(),
            notes,
            info_only: false,
            factor_error: false,
        })
        .unwrap();
        let action = handle_polkit_service_request(
            &mut state,
            982,
            application,
            DesktopApplicationInstance::Launch { serial },
            origin,
            body,
            false,
        );
        assert_eq!(
            polkit_answer(action),
            crate::polkit::RelayAnswer::Cancel {
                version: crate::polkit::RELAY_VERSION
            },
            "identity difference {difference}"
        );
    }
    assert!(
        generation_state(&state)
            .authentication
            .as_ref()
            .unwrap()
            .info_only
    );
    cancel_polkit_prompt(&mut state);
    assert_eq!(
        polkit_answer(polkit_factor_update(&mut state, 603, false, Vec::new())),
        crate::polkit::RelayAnswer::Cancel {
            version: crate::polkit::RELAY_VERSION
        }
    );
}

fn polkit_pointer_control(
    state: &mut DesktopState,
    rectangle: Rect,
    direction: DesktopPointerButtonState,
) -> DesktopAction {
    state.pointer = center_of(rectangle);
    handle_polkit_pointer_button(state, PRIMARY_POINTER_BUTTON, direction).unwrap()
}

#[test]
fn polkit_paste_button_requires_fresh_same_target_release_and_blocks_pending_reads() {
    let _clock = StableTargetClock::new();
    let _secret = crate::polkit::hold_test_secret();
    let mut state = desk_state();
    open_polkit_prompt(&mut state, 990, 701);
    let layout = polkit_prompt_layout(
        &state,
        generation_state(&state).authentication.as_ref().unwrap(),
    )
    .unwrap();
    assert_eq!(
        polkit_pointer_control(&mut state, layout.paste, DesktopPointerButtonState::Pressed),
        DesktopAction::None
    );
    fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
    assert_eq!(
        polkit_pointer_control(
            &mut state,
            layout.paste,
            DesktopPointerButtonState::Released
        ),
        DesktopAction::None
    );
    for destination in [layout.cancel, layout.authenticate, layout.panel] {
        polkit_pointer_control(&mut state, layout.paste, DesktopPointerButtonState::Pressed);
        assert_eq!(
            polkit_pointer_control(&mut state, destination, DesktopPointerButtonState::Released),
            DesktopAction::None
        );
    }
    assert_eq!(
        polkit_pointer_control(
            &mut state,
            layout.paste,
            DesktopPointerButtonState::Released
        ),
        DesktopAction::None
    );
    polkit_pointer_control(&mut state, layout.paste, DesktopPointerButtonState::Pressed);
    let (request, _) = expect_read_clipboard(&polkit_pointer_control(
        &mut state,
        layout.paste,
        DesktopPointerButtonState::Released,
    ));
    assert!(polkit_paste_pending(request));
    for direction in [
        DesktopPointerButtonState::Pressed,
        DesktopPointerButtonState::Released,
    ] {
        assert_eq!(
            polkit_pointer_control(&mut state, layout.paste, direction),
            DesktopAction::None
        );
        assert!(
            polkit_paste_pending(request),
            "a pending read is not replaced by a button press"
        );
    }
    polkit_paste_text(&mut state, request, "synthetic-paste");
    assert_eq!(
        crate::polkit::secret_len(701),
        "synthetic-paste".chars().count()
    );
    assert!(
        generation_state(&state).authentication.is_some(),
        "Paste never submits"
    );
    cancel_polkit_prompt(&mut state);
}

#[test]
fn polkit_control_semantics_drop_typed_actions_and_stale_releases_on_factor_changes() {
    let _clock = StableTargetClock::new();
    let _secret = crate::polkit::hold_test_secret();
    let mut state = settled_polkit_paste_state(702);
    let layout = polkit_prompt_layout(
        &state,
        generation_state(&state).authentication.as_ref().unwrap(),
    )
    .unwrap();
    refresh_scene(&mut state);
    let inventory = shell_ui_inventory(&state);
    for suffix in [":credential", ":paste", ":authenticate", ":cancel"] {
        let node = inventory
            .nodes
            .iter()
            .find(|node| {
                node.control_id
                    .as_deref()
                    .is_some_and(|id| id.ends_with(suffix))
            })
            .expect("the typed control has an exact lifetime identity");
        assert!(node.interaction.enabled, "{suffix}");
    }
    let request = polkit_paste_read(&mut state);
    let inventory = shell_ui_inventory(&state);
    let paste = inventory
        .nodes
        .iter()
        .find(|node| {
            node.control_id
                .as_deref()
                .is_some_and(|id| id.ends_with(":paste"))
        })
        .unwrap();
    assert!(!paste.interaction.enabled && !paste.interaction.supports_press);
    polkit_paste_text(&mut state, request, "synthetic");
    polkit_pointer_control(&mut state, layout.paste, DesktopPointerButtonState::Pressed);
    polkit_factor_update(&mut state, 702, true, vec!["Touch the sensor".into()]);
    fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
    refresh_scene(&mut state);
    let inventory = shell_ui_inventory(&state);
    for suffix in [":credential", ":paste", ":authenticate"] {
        assert!(
            inventory.nodes.iter().all(|node| !node
                .control_id
                .as_deref()
                .is_some_and(|id| id.ends_with(suffix))),
            "an instruction-only phase has no {suffix} control"
        );
    }
    assert!(inventory.nodes.iter().any(|node| node
        .control_id
        .as_deref()
        .is_some_and(|id| id.ends_with(":cancel"))
        && node.interaction.enabled));
    assert_eq!(
        polkit_pointer_control(
            &mut state,
            layout.paste,
            DesktopPointerButtonState::Released
        ),
        DesktopAction::None
    );
    polkit_factor_update(&mut state, 702, false, Vec::new());
    fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
    assert_eq!(
        polkit_pointer_control(
            &mut state,
            layout.paste,
            DesktopPointerButtonState::Released
        ),
        DesktopAction::None,
        "an old press cannot cross the phase change back to a typed question"
    );
    polkit_pointer_control(&mut state, layout.paste, DesktopPointerButtonState::Pressed);
    assert!(matches!(
        polkit_pointer_control(
            &mut state,
            layout.paste,
            DesktopPointerButtonState::Released
        ),
        DesktopAction::ReadClipboard { .. }
    ));
    cancel_polkit_prompt(&mut state);
}

#[test]
fn an_earlier_generations_question_kind_is_read_and_never_written() {
    let _clock = StableTargetClock::new();
    let mut state = desk_state();
    open_polkit_prompt(&mut state, 851, 101);
    let prompt = generation_state(&state).authentication.clone().unwrap();
    let identity = polkit_prompt_identity(&prompt);
    let wire = serde_json::to_value(&prompt).unwrap();
    assert!(wire.get("recipient").is_none());
    for earlier in [
        serde_json::json!({ "kind": "polkit" }),
        serde_json::json!({ "kind": "keyring", "phase": "editing" }),
    ] {
        let mut old_wire = wire.clone();
        old_wire
            .as_object_mut()
            .unwrap()
            .insert("recipient".to_owned(), earlier);
        let old: PolkitPrompt = serde_json::from_value(old_wire).unwrap();
        assert_eq!(old, prompt);
        assert_eq!(polkit_prompt_identity(&old), identity);
    }
    cancel_polkit_prompt(&mut state);
}

#[test]
fn arriving_and_activated_windows_never_steal_focus_from_authentication_prompts() {
    let _clock = StableTargetClock::new();
    let _secret = crate::polkit::hold_test_secret();

    // Exact application startup race: a program asks for authentication
    // while no window holds focus (e.g. right after launch), then maps and
    // activates its window milliseconds later while the question is open.
    for (had_previous_focus, conversation) in [(false, 160), (true, 161)] {
        let mut state = desk_state();
        if !had_previous_focus {
            state.focused_window = None;
        }
        let previous = state.focused_window;
        assert_eq!(
            open_polkit_prompt(&mut state, 860, conversation),
            DesktopAction::None
        );
        fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
        assert_eq!(state.focused_window, None);

        let mut arriving = state.windows[0].clone();
        arriving.id = 66;
        arriving.mapped = true;
        arriving.presentation.shown = true;
        state.windows.push(arriving);

        handle_window_arrival(&mut state, 66, true);
        activate_window(&mut state, 66);
        migrate_state_in_place(&mut state, Composition::Now);

        let prompt = generation_state(&state).authentication.clone().unwrap();
        assert_eq!(
            state.focused_window, None,
            "an arriving or activated window must never steal focus from an authentication prompt"
        );
        assert!(polkit_prompt_input_ready(&state, &prompt));
        assert!(generation_state(&state).attention_windows.contains(&66));

        assert_eq!(crate::polkit::append_secret(conversation, 'p'), 1);
        let action = submit_polkit_prompt(&mut state);
        assert_eq!(
            polkit_answer(action),
            crate::polkit::RelayAnswer::Submit {
                version: crate::polkit::RELAY_VERSION
            }
        );
        if had_previous_focus {
            assert_eq!(state.focused_window, previous);
        } else {
            assert_eq!(
                state.focused_window,
                Some(66),
                "once answered, the newly arrived window receives focus"
            );
        }
    }
}
