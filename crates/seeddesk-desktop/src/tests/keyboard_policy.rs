fn keyboard_body(request: KeyboardServiceRequest) -> Vec<u8> {
    serde_json::to_vec(&request).unwrap()
}

fn keyboard_query() -> Vec<u8> {
    keyboard_body(KeyboardServiceRequest::Query {
        service: KEYBOARD_SERVICE.to_owned(),
        version: KEYBOARD_SERVICE_VERSION,
    })
}

fn keyboard_set(layout: &str, variant: &str, options: &str) -> Vec<u8> {
    keyboard_body(KeyboardServiceRequest::Set {
        service: KEYBOARD_SERVICE.to_owned(),
        version: KEYBOARD_SERVICE_VERSION,
        layout: layout.to_owned(),
        variant: variant.to_owned(),
        options: options.to_owned(),
    })
}

#[track_caller]
fn keyboard_answer(action: &DesktopAction) -> KeyboardServiceReply {
    match action {
        DesktopAction::Batch { actions } => {
            decode_service_reply(actions.last().expect("an answered request"))
        }
        other => decode_service_reply(other),
    }
}

#[track_caller]
fn configured_keyboard(action: &DesktopAction) -> KeyboardPolicy {
    flatten_actions(action.clone())
        .into_iter()
        .find_map(|item| match item {
            DesktopAction::ConfigureKeyboard { keyboard } => Some(keyboard),
            _ => None,
        })
        .unwrap_or_else(|| panic!("no keyboard was configured by {action:?}"))
}

fn asked_the_broker_for_a_keyboard(action: &DesktopAction) -> bool {
    flatten_actions(action.clone())
        .iter()
        .any(|item| matches!(item, DesktopAction::ConfigureKeyboard { .. }))
}

fn keyboard_request(state: &mut DesktopState, body: Vec<u8>) -> DesktopAction {
    app_service_call(
        state,
        71,
        SETTINGS_APPLICATION_ID,
        4,
        asking_program("/opt/seeddesk/settings", 5310),
        body,
    )
}

/// Cross-package wire contract: mirrors apps/settings/crates/input/src/keyboard/service.rs JSON
/// payloads because the two crates share no Rust types.
#[test]
fn the_requests_the_keyboard_page_really_sends_are_understood() {
    forget_keyboard_asked_for();
    let mut state = desk_state();
    for body in [
        r#"{"operation":"query","service":"keyboard","version":1}"#,
        r#"{"operation":"reset","service":"keyboard","version":1}"#,
        concat!(
            r#"{"operation":"set","service":"keyboard","version":1,"#,
            r#""layout":"de,us","variant":"nodeadkeys,","#,
            r#""options":"grp:alt_shift_toggle"}"#
        ),
        r#"{"operation":"set_input_method","service":"keyboard","version":1,"engine":"fcitx5"}"#,
        r#"{"operation":"set_input_method","service":"keyboard","version":1,"engine":null}"#,
    ] {
        let action = keyboard_request(&mut state, body.as_bytes().to_vec());
        assert!(
            matches!(
                keyboard_answer(&action),
                KeyboardServiceReply::Keyboard { .. }
            ),
            "the desktop did not understand {body}"
        );
    }
    assert_eq!(
        owned_persistent_state(&state).keyboard,
        Some(KeyboardChoice {
            layout: "de,us".to_owned(),
            variant: "nodeadkeys,".to_owned(),
            options: "grp:alt_shift_toggle".to_owned(),
        })
    );

    let answer = serde_json::to_string(&KeyboardServiceReply::Keyboard {
        version: KEYBOARD_SERVICE_VERSION,
        layout: "de".to_owned(),
        variant: String::new(),
        options: String::new(),
        chosen: false,
        default_layout: "de".to_owned(),
        default_variant: String::new(),
        default_options: String::new(),
        input_method: Some("fcitx5".to_owned()),
        input_method_active: true,
    })
    .expect("a bounded answer");
    assert_eq!(
        answer,
        concat!(
            r#"{"result":"keyboard","version":1,"layout":"de","variant":"","options":"","#,
            r#""chosen":false,"default_layout":"de","default_variant":"","default_options":"","#,
            r#""input_method":"fcitx5","input_method_active":true}"#
        )
    );
    let refusal = serde_json::to_string(&KeyboardServiceReply::Unavailable {
        version: KEYBOARD_SERVICE_VERSION,
        reason: "No layout was chosen.".to_owned(),
    })
    .expect("a bounded refusal");
    assert_eq!(
        refusal,
        r#"{"result":"unavailable","version":1,"reason":"No layout was chosen."}"#
    );
}

#[test]
fn a_session_starts_on_the_keyboard_this_desktop_declares() {
    forget_keyboard_asked_for();
    let mut state = desk_state();
    let answer = keyboard_answer(&keyboard_request(&mut state, keyboard_query()));
    let KeyboardServiceReply::Keyboard {
        layout,
        variant,
        options,
        chosen,
        default_layout,
        ..
    } = answer
    else {
        panic!("a query must be answered with the keyboard");
    };
    assert_eq!(layout, desktop_policy().keyboard.layout);
    assert_eq!(variant, desktop_policy().keyboard.variant);
    assert_eq!(options, desktop_policy().keyboard.options);
    assert_eq!(default_layout, desktop_policy().keyboard.layout);
    assert!(
        !chosen,
        "nobody has chosen anything, so the window says so rather than claiming a choice"
    );
    assert!(
        !asked_the_broker_for_a_keyboard(&keyboard_request(&mut state, keyboard_query())),
        "asking what the keyboard is never changes it"
    );
}

#[test]
fn a_chosen_keyboard_is_asked_for_and_remembered() {
    forget_keyboard_asked_for();
    let mut state = desk_state();
    let action = keyboard_request(&mut state, keyboard_set("us", "", ""));
    let keyboard = configured_keyboard(&action);
    assert_eq!(keyboard.layout, "us");
    assert_eq!(
        keyboard.model,
        desktop_policy().keyboard.model,
        "only the chosen part of the declaration changes; the rest stays this desktop's"
    );
    assert_eq!(
        keyboard.repeat,
        desktop_policy().keyboard.repeat,
        "and so does the repeat schedule the shell's own fields follow"
    );
    let KeyboardServiceReply::Keyboard {
        layout,
        chosen,
        default_layout,
        ..
    } = keyboard_answer(&action)
    else {
        panic!("a set must be answered with the keyboard it produced");
    };
    assert_eq!(layout, "us");
    assert!(chosen);
    assert_eq!(
        default_layout,
        desktop_policy().keyboard.layout,
        "the desktop's own keyboard stays offered, so there is a way back"
    );
    assert_eq!(
        owned_persistent_state(&state).keyboard,
        Some(KeyboardChoice {
            layout: "us".to_owned(),
            variant: String::new(),
            options: String::new(),
        }),
        "the choice is kept past the end of this session"
    );
}

#[test]
fn several_layouts_and_the_key_that_switches_them_are_one_choice() {
    forget_keyboard_asked_for();
    let mut state = desk_state();
    let action = keyboard_request(
        &mut state,
        keyboard_set("de,us", "nodeadkeys,", "grp:alt_shift_toggle"),
    );
    let keyboard = configured_keyboard(&action);
    assert_eq!(keyboard.layout, "de,us");
    assert_eq!(keyboard.variant, "nodeadkeys,");
    assert_eq!(keyboard.options, "grp:alt_shift_toggle");
}

#[test]
fn the_broker_is_asked_once_for_a_keyboard_it_is_already_typing_on() {
    forget_keyboard_asked_for();
    let mut state = desk_state();
    let first = keyboard_request(&mut state, keyboard_set("us", "", ""));
    assert!(asked_the_broker_for_a_keyboard(&first));
    let again = keyboard_request(&mut state, keyboard_set("us", "", ""));
    assert!(
        !asked_the_broker_for_a_keyboard(&again),
        "choosing the keyboard already in force costs the session nothing"
    );
    assert_eq!(settle_keyboard(&state), DesktopAction::None);
}

#[test]
fn a_replacement_generation_asks_for_the_kept_choice_itself() {
    forget_keyboard_asked_for();
    let mut state = desk_state();
    keyboard_request(&mut state, keyboard_set("us", "", ""));
    // On reload, the broker applies the new process's manifest keyboard on adoption; the saved
    // choice crosses in durable state so the new process must re-request it.
    forget_keyboard_asked_for();
    let keyboard = configured_keyboard(&settle_keyboard(&state));
    assert_eq!(keyboard.layout, "us");
    assert_eq!(
        settle_keyboard(&state),
        DesktopAction::None,
        "and asks only once"
    );
}

#[test]
fn a_desktop_that_has_chosen_nothing_asks_the_broker_for_nothing() {
    forget_keyboard_asked_for();
    let state = desk_state();
    assert_eq!(
        settle_keyboard(&state),
        DesktopAction::None,
        "the broker already gave the seat this generation's manifest keyboard"
    );
}

#[test]
fn withdrawing_a_choice_puts_the_desktops_own_keyboard_back() {
    forget_keyboard_asked_for();
    let mut state = desk_state();
    keyboard_request(&mut state, keyboard_set("us", "", ""));
    let action = keyboard_request(
        &mut state,
        keyboard_body(KeyboardServiceRequest::Reset {
            service: KEYBOARD_SERVICE.to_owned(),
            version: KEYBOARD_SERVICE_VERSION,
        }),
    );
    assert_eq!(
        configured_keyboard(&action).layout,
        desktop_policy().keyboard.layout,
        "the broker is told, because the seat is still typing on the chosen one"
    );
    assert_eq!(owned_persistent_state(&state).keyboard, None);
    let KeyboardServiceReply::Keyboard { chosen, .. } = keyboard_answer(&action) else {
        panic!("a reset must be answered with the keyboard");
    };
    assert!(!chosen);
}

#[test]
fn a_keyboard_nothing_could_look_up_is_refused_in_words_a_person_can_act_on() {
    forget_keyboard_asked_for();
    let mut state = desk_state();
    for (layout, variant, options) in [
        ("", "", ""),
        ("de; rm -rf /", "", ""),
        ("de us", "", ""),
        ("de", "", "grp:alt_shift_toggle\nmore"),
        ("de,us,fr,es,it", "", ""),
        ("de", "nodeadkeys,mac", ""),
        (&"a".repeat(MAX_KEYBOARD_FIELD_BYTES + 1), "", ""),
    ] {
        let action = keyboard_request(&mut state, keyboard_set(layout, variant, options));
        let KeyboardServiceReply::Unavailable { reason, .. } = keyboard_answer(&action) else {
            panic!("{layout:?} must be refused rather than sent to the seat");
        };
        assert!(
            !asked_the_broker_for_a_keyboard(&action),
            "a refused ask never reaches the broker"
        );
        assert!(
            reason.ends_with("try again."),
            "a refusal says what to do next: {reason}"
        );
        assert!(
            !reason.to_ascii_lowercase().contains("xkb"),
            "and says it without protocol vocabulary: {reason}"
        );
    }
    assert_eq!(
        owned_persistent_state(&state).keyboard,
        None,
        "nothing refused is remembered"
    );
}

#[test]
fn only_keyboard_control_may_change_the_keyboard() {
    forget_keyboard_asked_for();
    let mut state = desk_state();
    let action = app_service_call(
        &mut state,
        72,
        FILE_EXPLORER_APPLICATION_ID,
        5,
        asking_program("/opt/seeddesk/file-explorer", 5311),
        keyboard_set("us", "", ""),
    );
    assert!(
        !asked_the_broker_for_a_keyboard(&action),
        "the seat is shared by everything on the machine, so one application asks for it"
    );
    assert_eq!(owned_persistent_state(&state).keyboard, None);
}

#[test]
fn a_keyboard_request_carrying_a_descriptor_or_another_version_is_refused() {
    forget_keyboard_asked_for();
    let mut state = desk_state();
    let with_descriptor = handle_desktop_service_request(
        &mut state,
        73,
        DesktopServiceRequestSource::Application,
        SETTINGS_APPLICATION_ID.to_owned(),
        DesktopApplicationInstance::Launch { serial: 6 },
        asking_program("/opt/seeddesk/settings", 5312),
        keyboard_set("us", "", ""),
        true,
    );
    assert!(matches!(
        keyboard_answer(&with_descriptor),
        KeyboardServiceReply::Unavailable { .. }
    ));

    let other_version = keyboard_request(
        &mut state,
        keyboard_body(KeyboardServiceRequest::Query {
            service: KEYBOARD_SERVICE.to_owned(),
            version: KEYBOARD_SERVICE_VERSION + 1,
        }),
    );
    assert!(matches!(
        keyboard_answer(&other_version),
        KeyboardServiceReply::Unavailable { .. }
    ));
    assert_eq!(owned_persistent_state(&state).keyboard, None);
}

fn declaration_in(answer: KeyboardServiceReply) -> KeyboardLayoutDeclaration {
    let KeyboardServiceReply::Keyboard {
        layout,
        variant,
        options,
        chosen,
        default_layout,
        default_variant,
        default_options,
        ..
    } = answer
    else {
        panic!("expected a keyboard answer, got {answer:?}");
    };
    KeyboardLayoutDeclaration {
        layout,
        variant,
        options,
        chosen,
        default_layout,
        default_variant,
        default_options,
    }
}

fn keyboard_set_if_current(
    expected: &KeyboardLayoutDeclaration,
    layout: &str,
    variant: &str,
    options: &str,
) -> Vec<u8> {
    keyboard_body(KeyboardServiceRequest::SetIfCurrent {
        service: KEYBOARD_SERVICE.to_owned(),
        version: KEYBOARD_SERVICE_VERSION,
        expected: expected.clone(),
        layout: layout.to_owned(),
        variant: variant.to_owned(),
        options: options.to_owned(),
    })
}

/// Tests the conditional-change wire bytes and conflict reply expected by Settings; must stay in
/// sync with the encoder/decoder tests in apps/settings/crates/input/src/keyboard/service.rs.
#[test]
fn the_conditional_change_settings_sends_and_its_answer_are_understood() {
    forget_keyboard_asked_for();
    let mut state = desk_state();
    let declared = desktop_policy().keyboard;
    let body = serde_json::json!({
        "operation": "set_if_current", "service": "keyboard", "version": 1,
        "expected": {
            "layout": declared.layout, "variant": declared.variant, "options": declared.options,
            "chosen": false, "default_layout": declared.layout,
            "default_variant": declared.variant, "default_options": declared.options,
        },
        "layout": "de,us", "variant": "nodeadkeys,", "options": "grp:alt_shift_toggle",
    });
    let action = keyboard_request(&mut state, serde_json::to_vec(&body).unwrap());
    assert!(
        matches!(
            keyboard_answer(&action),
            KeyboardServiceReply::Keyboard { .. }
        ),
        "the desktop did not understand {body}"
    );
    assert_eq!(configured_keyboard(&action).layout, "de,us");

    let answer = serde_json::to_string(&KeyboardServiceReply::ChangedElsewhere {
        version: KEYBOARD_SERVICE_VERSION,
        layout: "de,us".to_owned(),
        variant: ",".to_owned(),
        options: "compose:ralt".to_owned(),
        chosen: true,
        default_layout: "de".to_owned(),
        default_variant: String::new(),
        default_options: String::new(),
        input_method: None,
        input_method_active: false,
    })
    .expect("a bounded answer");
    assert_eq!(
        answer,
        concat!(
            r#"{"result":"changed_elsewhere","version":1,"layout":"de,us","variant":",","#,
            r#""options":"compose:ralt","chosen":true,"default_layout":"de","#,
            r#""default_variant":"","default_options":"","input_method":null,"#,
            r#""input_method_active":false}"#
        )
    );
}

#[test]
fn a_change_built_on_a_keyboard_another_window_replaced_is_answered_with_the_current_one() {
    forget_keyboard_asked_for();
    let mut state = desk_state();
    keyboard_request(&mut state, keyboard_set("us", "", ""));
    let read_by_both = declaration_in(keyboard_answer(&keyboard_request(
        &mut state,
        keyboard_query(),
    )));
    let first = keyboard_request(
        &mut state,
        keyboard_set_if_current(&read_by_both, "de,us", "", ""),
    );
    assert_eq!(configured_keyboard(&first).layout, "de,us");

    let stale = keyboard_request(
        &mut state,
        keyboard_set_if_current(&read_by_both, "fr,us", "", ""),
    );
    assert!(
        !asked_the_broker_for_a_keyboard(&stale),
        "a refused change never reaches the seat"
    );
    let KeyboardServiceReply::ChangedElsewhere { layout, chosen, .. } = keyboard_answer(&stale)
    else {
        panic!("a stale change must be answered with the keyboard now in force");
    };
    assert_eq!(layout, "de,us");
    assert!(chosen);
    assert_eq!(
        owned_persistent_state(&state)
            .keyboard
            .map(|choice| choice.layout),
        Some("de,us".to_owned()),
        "and nothing of the stale change is kept"
    );

    let current = declaration_in(keyboard_answer(&keyboard_request(
        &mut state,
        keyboard_query(),
    )));
    let rebased = keyboard_request(
        &mut state,
        keyboard_set_if_current(&current, "fr,de,us", "", ""),
    );
    assert_eq!(configured_keyboard(&rebased).layout, "fr,de,us");
}

/// Conditional change comparisons include whether the keyboard was chosen and the desktop's own
/// keyboard, but exclude input method and key repeat which change independently.
#[test]
fn a_conditional_change_compares_every_field_of_the_layouts_and_nothing_else() {
    forget_keyboard_asked_for();
    let mut state = desk_state();
    let read = declaration_in(keyboard_answer(&keyboard_request(
        &mut state,
        keyboard_query(),
    )));
    for changed in [
        KeyboardLayoutDeclaration {
            chosen: true,
            ..read.clone()
        },
        KeyboardLayoutDeclaration {
            default_options: "compose:ralt".to_owned(),
            ..read.clone()
        },
        KeyboardLayoutDeclaration {
            default_variant: "nodeadkeys".to_owned(),
            ..read.clone()
        },
        KeyboardLayoutDeclaration {
            variant: format!("{},", read.variant),
            ..read.clone()
        },
    ] {
        let action = keyboard_request(&mut state, keyboard_set_if_current(&changed, "us", "", ""));
        assert!(
            matches!(
                keyboard_answer(&action),
                KeyboardServiceReply::ChangedElsewhere { .. }
            ),
            "{changed:?} is not the keyboard in force"
        );
        assert!(!asked_the_broker_for_a_keyboard(&action));
        assert_eq!(owned_persistent_state(&state).keyboard, None);
    }

    keyboard_request(
        &mut state,
        keyboard_body(KeyboardServiceRequest::SetInputMethod {
            service: KEYBOARD_SERVICE.to_owned(),
            version: KEYBOARD_SERVICE_VERSION,
            engine: Some("fcitx5".to_owned()),
        }),
    );
    keyboard_request(
        &mut state,
        keyboard_body(KeyboardServiceRequest::SetKeyRepeat {
            service: KEYBOARD_SERVICE.to_owned(),
            version: KEYBOARD_SERVICE_VERSION,
            repeat: Some(KeyRepeatPolicy::Disabled),
        }),
    );
    let action = keyboard_request(&mut state, keyboard_set_if_current(&read, "us", "", ""));
    assert_eq!(
        configured_keyboard(&action).layout,
        "us",
        "choosing an input method or key repeat meanwhile does not replace the layouts"
    );
    assert_eq!(
        configured_keyboard(&action).repeat,
        KeyRepeatPolicy::Disabled
    );
    assert_eq!(
        owned_persistent_state(&state).key_repeat,
        Some(KeyRepeatPolicy::Disabled),
        "a layout change preserves the independently chosen repeat"
    );

    let current = declaration_in(keyboard_answer(&keyboard_request(
        &mut state,
        keyboard_query(),
    )));
    let refused = keyboard_request(
        &mut state,
        keyboard_set_if_current(&current, "de us", "", ""),
    );
    assert!(
        matches!(
            keyboard_answer(&refused),
            KeyboardServiceReply::Unavailable { .. }
        ),
        "a change built on the keyboard in force is still checked like any other"
    );
}

#[test]
fn a_stored_desktop_that_never_chose_a_keyboard_still_reads() {
    let stored = serde_json::json!({
        "lock_after_seconds": 600,
        "hidden_bars": [],
        "pinned": [],
    });
    let persistent = serde_json::from_value::<PersistentState>(stored)
        .expect("a desktop written before the keyboard could be chosen");
    assert_eq!(persistent.keyboard, None);
}

#[test]
fn the_host_keyboard_file_keeps_layout_variants_and_switching_options() {
    let keyboard = super::host_keyboard::from_assignments(
        r#"
# A configured machine, including a layout with its own variant.
XKBMODEL="pc104"
XKBLAYOUT='us,de' # two layouts
XKBVARIANT=",nodeadkeys"
XKBOPTIONS="grp:alt_shift_toggle,compose:ralt"
"#,
    )
    .unwrap();
    assert_eq!(keyboard.layout, "us,de");
    assert_eq!(keyboard.model, "pc104");
    assert_eq!(keyboard.variant, ",nodeadkeys");
    assert_eq!(keyboard.options, "grp:alt_shift_toggle,compose:ralt");
    for text in [
        "XKBLAYOUT=",
        "XKBLAYOUT=us,de,fr,es,it",
        "XKBLAYOUT=$(command)",
        "XKBLAYOUT=\"us\"; command",
        "XKBLAYOUT='us",
    ] {
        assert!(
            super::host_keyboard::from_assignments(text).is_none(),
            "accepted {text}"
        );
    }
}

#[test]
fn restore_declares_the_saved_keyboard_before_any_key_is_answered() {
    forget_keyboard_asked_for();
    let mut state = desk_state();
    keyboard_request(&mut state, keyboard_set("us", "intl", "compose:ralt"));
    forget_keyboard_asked_for();
    let response = restore(state);
    let wire = super::wire_response(&mut None, response, None, Vec::new()).unwrap();
    let WireResponse::Restored { keyboard, .. } = wire else {
        panic!("restore was refused");
    };
    assert_eq!(
        (&*keyboard.layout, &*keyboard.variant, &*keyboard.options),
        ("us", "intl", "compose:ralt")
    );
}

#[test]
fn lock_keyboard_recovery_clears_the_answer_and_preserves_saved_preferences() {
    forget_keyboard_asked_for();
    let mut state = desk_state();
    keyboard_request(
        &mut state,
        keyboard_set("de,us", ",", "grp:alt_shift_toggle"),
    );
    establish_lock_curtain(&mut state);
    let (mut state, _, _) = type_character(state, 'z');
    let saved = chosen_keyboard(&state);
    let action = choose_lock_keyboard(
        &mut state,
        KeyboardChoice {
            layout: "us".into(),
            ..KeyboardChoice::default()
        },
    );
    assert_eq!(configured_keyboard(&action).layout, "us");
    assert_eq!(lock_secret_length(), 0);
    assert_eq!(generation_state(&state).lock.unwrap().typed, 0);
    assert_eq!(chosen_keyboard(&state), saved);
    assert_eq!(
        restored_keyboard(&state).layout,
        "us",
        "a locked reload must retain recovery"
    );
    state.power.unlock_requested = true;
    answer_machine_unlock(&mut state);
    assert!(generation_state(&state).lock.is_none());
    assert!(generation_state(&state).lock_keyboard.is_none());
    assert_eq!(
        configured_keyboard(&settle_keyboard(&state)).layout,
        "de,us"
    );
}

#[test]
fn the_lock_keyboard_menu_owns_keys_and_waits_before_automatic_appearance() {
    let mut state = desk_state();
    establish_lock_curtain(&mut state);
    let f9 = key_press(67);
    handle_lock_key(&mut state, f9);
    assert!(!generation_state(&state).lock.unwrap().keyboard_open);
    advance_lock(&mut state, SWITCH_USER_SETTLE_MICROS);
    handle_lock_key(&mut state, f9);
    assert!(generation_state(&state).lock.unwrap().keyboard_open);
    handle_lock_key(&mut state, key_press(21).with_text('y'));
    assert_eq!(
        lock_secret_length(),
        0,
        "a menu key reached the password field"
    );
    handle_lock_key(&mut state, key_press(ESCAPE_EVDEV_CODE));
    assert!(!generation_state(&state).lock.unwrap().keyboard_open);
}

#[test]
fn the_lock_keyboard_menu_lights_only_the_row_the_latest_pointer_or_arrow_chose() {
    forget_keyboard_asked_for();
    let mut state = desk_state();
    keyboard_request(&mut state, keyboard_set("de,fr", ",", ""));
    establish_lock_curtain(&mut state);
    advance_lock(&mut state, SWITCH_USER_SETTLE_MICROS);
    let f9 = key_press(67);
    let (state, ..) = key_event(state, f9);
    let rows = lock_keyboard_rows(&state);
    assert!(rows.len() >= 3, "de, fr and the US recovery row");
    let lit = |state: &DesktopState| -> Vec<usize> {
        let scene = migrate_state(state.clone()).scene.clone();
        rows.iter()
            .enumerate()
            .filter(|(_, (row, _))| {
                let fill = SceneRect::from_logical(rect(
                    row.x + lock_field_border(),
                    row.y + lock_field_border(),
                    row.width - lock_field_border() * 2,
                    row.height - lock_field_border() * 2,
                ));
                scene
                    .iter()
                    .any(|element| element.rectangle == fill && element.rgba == button_hover_rgba())
            })
            .map(|(index, _)| index)
            .collect()
    };
    let inside = |row: Rect, dy: i32| {
        pt(
            f64::from(row.x + row.width / 2),
            f64::from(row.y + row.height / 2 + dy),
        )
    };
    assert_eq!(lit(&state), vec![0], "the list opens on its first row");

    let state = updated_state(answered_event(
        state,
        DesktopEvent::PointerMotion {
            position: inside(rows[2].0, 0),
        },
    ));
    assert_eq!(lit(&state), vec![2], "the pointer moved last");

    let (state, ..) = key_event(state, key_press(UP_EVDEV_CODE));
    assert_eq!(
        lit(&state),
        vec![1],
        "the arrow moved last, from the row the pointer chose, though the pointer still rests there"
    );

    let state = updated_state(answered_event(
        state,
        DesktopEvent::PointerMotion {
            position: inside(rows[2].0, 1),
        },
    ));
    assert_eq!(lit(&state), vec![2], "moving within a row chooses it again");

    let (state, ..) = key_event(state, key_press(RETURN_EVDEV_CODE));
    assert_eq!(
        generation_state(&state).lock_keyboard.as_ref(),
        Some(&rows[2].1),
        "Enter takes the one lit row"
    );
}

fn key_repeat_set(repeat: Option<KeyRepeatPolicy>) -> Vec<u8> {
    keyboard_body(KeyboardServiceRequest::SetKeyRepeat {
        service: KEYBOARD_SERVICE.to_owned(),
        version: KEYBOARD_SERVICE_VERSION,
        repeat,
    })
}

#[test]
fn a_chosen_key_repeat_reaches_every_client_and_the_shells_own_fields() {
    forget_keyboard_asked_for();
    let mut state = desk_state();
    keyboard_request(&mut state, keyboard_set("de", "", ""));
    let chosen = KeyRepeatPolicy::Enabled {
        delay_millis: 250,
        rate_hz: 40,
    };
    let action = keyboard_request(&mut state, key_repeat_set(Some(chosen)));
    let keyboard = configured_keyboard(&action);
    assert_eq!(
        keyboard.repeat, chosen,
        "the broker announces it to clients"
    );
    assert_eq!(
        keyboard.layout, "de",
        "a repeat choice leaves the chosen layout as it was"
    );
    assert_eq!(
        effective_key_repeat(&state),
        chosen,
        "shell fields follow it"
    );
    assert_eq!(owned_persistent_state(&state).key_repeat, Some(chosen));
    let KeyboardServiceReply::KeyRepeat {
        repeat,
        chosen: is_chosen,
        default,
        delay_millis,
        rate_hz,
        ..
    } = keyboard_answer(&action)
    else {
        panic!("a repeat choice must be answered with the repeat it produced");
    };
    assert_eq!(repeat, chosen);
    assert!(is_chosen);
    assert_eq!(default, DESKTOP_KEY_REPEAT_POLICY);
    assert!(delay_millis.0 <= 250 && 250 <= delay_millis.1);
    assert!(rate_hz.0 <= 40 && 40 <= rate_hz.1);

    // A replacement generation declares the kept repeat itself.
    forget_keyboard_asked_for();
    assert_eq!(configured_keyboard(&settle_keyboard(&state)).repeat, chosen);
    assert_eq!(restored_keyboard(&state).repeat, chosen);
}

#[test]
fn key_repeat_can_be_turned_off_and_given_back_to_the_desktop() {
    forget_keyboard_asked_for();
    let mut state = desk_state();
    let off = keyboard_request(&mut state, key_repeat_set(Some(KeyRepeatPolicy::Disabled)));
    assert_eq!(configured_keyboard(&off).repeat, KeyRepeatPolicy::Disabled);
    assert_eq!(
        key_repeat_schedule(effective_key_repeat(&state)).unwrap(),
        None,
        "a field the shell draws starts no repeat either"
    );
    let reset = keyboard_request(&mut state, key_repeat_set(None));
    assert_eq!(
        configured_keyboard(&reset).repeat,
        DESKTOP_KEY_REPEAT_POLICY
    );
    assert_eq!(owned_persistent_state(&state).key_repeat, None);
    let KeyboardServiceReply::KeyRepeat { chosen, .. } = keyboard_answer(&reset) else {
        panic!("a reset must be answered with the repeat");
    };
    assert!(!chosen);
}

#[test]
fn a_key_repeat_outside_the_offered_range_is_refused_and_changes_nothing() {
    forget_keyboard_asked_for();
    let mut state = desk_state();
    for repeat in [
        KeyRepeatPolicy::Enabled {
            delay_millis: 20,
            rate_hz: 25,
        },
        KeyRepeatPolicy::Enabled {
            delay_millis: 600,
            rate_hz: 0,
        },
        KeyRepeatPolicy::Enabled {
            delay_millis: 600,
            rate_hz: 500,
        },
    ] {
        let action = keyboard_request(&mut state, key_repeat_set(Some(repeat)));
        assert!(!asked_the_broker_for_a_keyboard(&action), "{repeat:?}");
        assert!(matches!(
            keyboard_answer(&action),
            KeyboardServiceReply::Unavailable { .. }
        ));
    }
    assert_eq!(owned_persistent_state(&state).key_repeat, None);
    assert_eq!(effective_key_repeat(&state), DESKTOP_KEY_REPEAT_POLICY);
}

#[test]
fn every_offered_key_repeat_is_one_the_broker_accepts() {
    for delay_millis in [
        *KEY_REPEAT_DELAY_MILLIS.start(),
        *KEY_REPEAT_DELAY_MILLIS.end(),
    ] {
        for rate_hz in [*KEY_REPEAT_RATE_HZ.start(), *KEY_REPEAT_RATE_HZ.end()] {
            let repeat = KeyRepeatPolicy::Enabled {
                delay_millis,
                rate_hz,
            };
            assert!(key_repeat_choice_offered(repeat));
            assert!(key_repeat_schedule(repeat).unwrap().is_some(), "{repeat:?}");
        }
    }
    assert!(key_repeat_choice_offered(DESKTOP_KEY_REPEAT_POLICY));
}
