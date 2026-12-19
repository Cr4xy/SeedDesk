fn kept_copy(
    entry: u64,
    kind: seeddesk_core::desktop_protocol::ClipboardHistoryKind,
    preview: &str,
    client_app_id: Option<&str>,
) -> seeddesk_core::desktop_protocol::ClipboardHistoryEntry {
    seeddesk_core::desktop_protocol::ClipboardHistoryEntry {
        entry,
        copied_at: 1_700_000_000 + entry,
        kind,
        preview: preview.to_owned(),
        size: None,
        bytes: preview.len() as u64,
        source: seeddesk_core::desktop_protocol::ClipboardHistorySource {
            application_id: None,
            client_app_id: client_app_id.map(str::to_owned),
        },
        saved: true,
    }
}

fn clipboard_state() -> DesktopState {
    use seeddesk_core::desktop_protocol::ClipboardHistoryKind;
    let mut state = click_focus_state();
    let mut picture = kept_copy(1, ClipboardHistoryKind::Picture, "", None);
    picture.size = Some((640, 480));
    state.clipboard_history = vec![
        kept_copy(
            3,
            ClipboardHistoryKind::Text,
            "  first line\n\tsecond line  ",
            Some("org.example.Notes"),
        ),
        kept_copy(
            2,
            ClipboardHistoryKind::Text,
            "grocery list",
            Some("org.example.Notes"),
        ),
        picture,
    ];
    // Consumes the once-per-process policy declaration so individual tests do not observe it.
    let _ = settle_clipboard_history(&state);
    state
}

/// The actions an answer carries apart from declaring the history policy,
/// which the first answer of every generation carries whatever it was asked.
fn actions_besides_policy(action: DesktopAction) -> Vec<DesktopAction> {
    flat_actions(action)
        .into_iter()
        .filter(|action| !matches!(action, DesktopAction::ConfigureClipboardHistory { .. }))
        .collect()
}

fn press_super_v(state: DesktopState) -> (DesktopState, DesktopAction, bool) {
    press_key(state, MOD_SUPER, PASTE_EVDEV_CODE)
}

fn press_delete(state: DesktopState, shift: bool) -> (DesktopState, DesktopAction, bool) {
    press_key(
        state,
        ShortcutModifiers { shift, ..MOD_NONE },
        DELETE_EVDEV_CODE,
    )
}

#[test]
fn super_v_opens_the_menu_on_the_clipboard_heading_and_puts_it_away_again() {
    let (state, action, consumed) = press_super_v(clipboard_state());
    assert!(consumed, "Super+V is the desktop's");
    assert!(actions_besides_policy(action).is_empty());
    assert!(open_menu_output(&state).is_some());
    assert_eq!(menu_session().filter, MenuFilter::Clipboard);
    assert!(menu_rail_filters(&menu_items()).contains(&MenuFilter::Clipboard));

    // V is let go between the two presses, as fingers do: a press of a key
    // still down is that key repeating, never the shortcut a second time.
    let (state, _, _) = key_event(
        state,
        key_press(PASTE_EVDEV_CODE).mods(MOD_SUPER).released(),
    );
    let (state, _, consumed) = press_super_v(state);
    assert!(consumed);
    assert!(
        open_menu_output(&state).is_none(),
        "a second Super+V puts the menu away"
    );
}

#[test]
fn super_v_turns_a_menu_open_on_programs_to_the_clipboard_heading() {
    let state = open_menu(clipboard_state());
    assert_eq!(menu_session().filter, MenuFilter::All);
    let (state, _, _) = press_super_v(state);
    assert!(open_menu_output(&state).is_some());
    assert_eq!(menu_session().filter, MenuFilter::Clipboard);
}

#[test]
fn the_catalogue_runs_the_clipboard_history_that_start_shows_as_its_own_heading() {
    let mut state = clipboard_state();
    let action = catalogue_action(&state, "clipboard-history")
        .expect("a rebound key and seeddesk-action reach the clipboard history");
    assert_eq!(action.command, DesktopCommand::ClipboardHistory);
    assert!(
        !action.start,
        "Start's rail already holds the Clipboard heading"
    );
    run_desktop_command(&mut state, action.command, None);
    assert!(open_menu_output(&state).is_some());
    assert_eq!(menu_session().filter, MenuFilter::Clipboard);
}

#[test]
fn kept_copies_are_listed_newest_first_on_one_line_each() {
    let (_state, _, _) = press_super_v(clipboard_state());
    assert_eq!(
        listed_names(),
        [
            "first line second line",
            "grocery list",
            "Picture · 640 × 480"
        ]
    );
    let items = menu_items();
    let layout = menu_layout(shell(output())).unwrap();
    let standing = &items[layout.selected_item().unwrap()];
    assert!(
        standing
            .detail
            .contains("Enter puts it back on the clipboard"),
        "the status line says what Enter does: {}",
        standing.detail
    );
    assert!(
        standing.detail.contains("Shift+Delete"),
        "a copy from a known program offers to stop remembering it"
    );
}

#[test]
fn files_and_empty_text_have_names_of_their_own() {
    use seeddesk_core::desktop_protocol::ClipboardHistoryKind;
    let files = kept_copy(
        1,
        ClipboardHistoryKind::Files,
        "file:///home/person/Holiday%20photo.png\r\nfile:///home/person/notes.txt\r\n",
        None,
    );
    assert_eq!(
        clipboard_row_name(&files),
        "Holiday photo.png and 1 more file"
    );
    let empty = kept_copy(2, ClipboardHistoryKind::Text, " \n ", None);
    assert_eq!(clipboard_row_name(&empty), "Empty text");
}

#[test]
fn kept_copies_never_stand_under_a_heading_of_programs() {
    let state = open_menu(clipboard_state());
    let _ = state;
    let names = listed_names();
    for kept in ["first line second line", "grocery list"] {
        assert!(
            !names.iter().any(|name| name == kept),
            "{kept} is not a program"
        );
    }
    let items = menu_items();
    assert!(items
        .iter()
        .any(|item| item.filter == MenuFilter::Clipboard));
    assert!(!menu_filter_admits(MenuFilter::All, MenuFilter::Clipboard));
}

#[test]
fn typing_narrows_kept_copies_and_keeps_them_newest_first() {
    let (state, _, _) = press_super_v(clipboard_state());
    let state = type_query(state, "line");
    let _ = state;
    assert_eq!(listed_names(), ["first line second line"]);
}

#[test]
fn return_puts_the_standing_copy_back_and_closes_the_menu() {
    let (state, _, _) = press_super_v(clipboard_state());
    let (state, _, _) = press_key(state, MOD_NONE, DOWN_EVDEV_CODE);
    let (state, action, consumed) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    assert!(consumed);
    assert_eq!(
        actions_besides_policy(action),
        [DesktopAction::RestoreClipboardHistory { entry: 2 }]
    );
    assert!(open_menu_output(&state).is_none());
}

#[test]
fn delete_forgets_the_standing_copy_at_once() {
    use seeddesk_core::desktop_protocol::ClipboardHistoryForget;
    let (state, _, _) = press_super_v(clipboard_state());
    let (state, action, consumed) = press_delete(state, false);
    assert!(consumed);
    assert_eq!(
        actions_besides_policy(action),
        [DesktopAction::ForgetClipboardHistory {
            forget: ClipboardHistoryForget::Entries { entries: vec![3] },
        }]
    );
    assert!(
        open_menu_output(&state).is_some(),
        "forgetting keeps the menu open"
    );
    assert_eq!(
        listed_names(),
        ["grocery list", "Picture · 640 × 480"],
        "the forgotten copy leaves the list before the broker answers"
    );
    assert!(
        clipboard_history_preferences(&state)
            .never_remember
            .is_empty(),
        "plain Delete stops remembering nothing"
    );
}

#[test]
fn delete_with_text_after_the_caret_still_edits_the_field() {
    let (state, _, _) = press_super_v(clipboard_state());
    let state = type_query(state, "li");
    let (state, _, _) = press_key(state, MOD_NONE, LEFT_EVDEV_CODE);
    let (_state, action, consumed) = press_delete(state, false);
    assert!(consumed);
    assert!(
        actions_besides_policy(action).is_empty(),
        "Delete erased a character"
    );
    assert_eq!(menu_session().query(), "l");
}

#[test]
fn shift_delete_also_stops_remembering_the_copy_s_program() {
    use seeddesk_core::desktop_protocol::ClipboardHistoryForget;
    let (state, _, _) = press_super_v(clipboard_state());
    let (state, action, consumed) = press_delete(state, true);
    assert!(consumed);
    let actions = flat_actions(action);
    assert!(actions.contains(&DesktopAction::ForgetClipboardHistory {
        forget: ClipboardHistoryForget::Entries { entries: vec![3] },
    }));
    assert_eq!(
        clipboard_history_preferences(&state).never_remember,
        ["org.example.Notes"]
    );
    let policy = actions
        .iter()
        .find_map(|action| match action {
            DesktopAction::ConfigureClipboardHistory { policy } => Some(policy),
            _ => None,
        })
        .expect("the broker is told at once");
    assert!(policy
        .never_remember
        .iter()
        .any(|identity| identity == "org.example.Notes"));
}

#[test]
fn the_policy_always_excludes_known_password_managers_and_keeps_nothing_while_off() {
    let mut preferences = ClipboardHistoryPreferences::default();
    let policy = clipboard_history_policy_for(&preferences);
    assert_eq!(policy.keep, DEFAULT_CLIPBOARD_HISTORY_KEEP);
    for identity in BUILT_IN_NEVER_REMEMBER {
        assert!(policy.never_remember.iter().any(|held| held == identity));
    }
    seeddesk_core::desktop_protocol::validate_clipboard_history_policy(&policy).unwrap();

    preferences.remember = false;
    preferences.never_remember = vec!["KEEPASSXC".to_owned(), "org.example.Vault".to_owned()];
    let policy = clipboard_history_policy_for(&preferences);
    assert_eq!(policy.keep, 0, "off records nothing new");
    assert_eq!(
        policy
            .never_remember
            .iter()
            .filter(|held| held.eq_ignore_ascii_case("keepassxc"))
            .count(),
        1,
        "a name differing only in case is one program"
    );
    assert!(policy
        .never_remember
        .iter()
        .any(|held| held == "org.example.Vault"));
}

#[test]
fn a_stored_choice_reads_back_tolerantly() {
    let read = |value: serde_json::Value| -> ClipboardHistoryPreferences {
        serde_json::from_value(value).unwrap()
    };
    assert_eq!(
        read(serde_json::json!(null)),
        ClipboardHistoryPreferences::default()
    );
    assert_eq!(read(serde_json::json!({"keep": 999_999})).keep, 1000);
    assert_eq!(
        read(serde_json::json!({"never_remember": ["  Vault ", "", "vault", 7]})).never_remember,
        ["Vault"]
    );
}

fn clipboard_history_request(state: &mut DesktopState, body: &str) -> DesktopAction {
    handle_desktop_service_request(
        state,
        82,
        DesktopServiceRequestSource::Application,
        SETTINGS_APPLICATION_ID.to_owned(),
        DesktopApplicationInstance::Launch { serial: 8 },
        asking_program("/opt/seeddesk/settings", 5320),
        body.as_bytes().to_vec(),
        false,
    )
}

fn clipboard_history_answer(action: &DesktopAction) -> ClipboardHistoryReply {
    let answer = flat_actions(action.clone())
        .into_iter()
        .find_map(|action| match action {
            DesktopAction::AnswerDesktopServiceRequest { body, .. } => Some(body),
            _ => None,
        })
        .expect("every request is answered");
    serde_json::from_slice(&answer).expect("the desktop answers in the service's own terms")
}

/// The exact bytes Settings' Clipboard page sends, and the answers it reads
/// back. The page is another package with request types of its own, so the
/// wire is all the two share.
#[test]
fn the_requests_settings_sends_about_the_clipboard_history_are_understood() {
    use seeddesk_core::desktop_protocol::ClipboardHistoryForget;
    let mut state = clipboard_state();
    let action = clipboard_history_request(
        &mut state,
        r#"{"operation":"query","service":"clipboard_history","version":1}"#,
    );
    let ClipboardHistoryReply::ClipboardHistory {
        remember,
        keep,
        maximum,
        never_remember,
        always_excluded,
        kept,
        ..
    } = clipboard_history_answer(&action)
    else {
        panic!("a query is answered with the standing choice");
    };
    assert!(remember);
    assert_eq!(keep, DEFAULT_CLIPBOARD_HISTORY_KEEP);
    assert_eq!(maximum, 1000);
    assert!(never_remember.is_empty());
    assert!(always_excluded
        .iter()
        .any(|identity| identity == "keepassxc"));
    assert_eq!(kept, 3);

    let action = clipboard_history_request(
        &mut state,
        r#"{"operation":"set","service":"clipboard_history","version":1,"remember":true,"keep":25,"never_remember":[" org.example.Vault "]}"#,
    );
    assert!(matches!(
        clipboard_history_answer(&action),
        ClipboardHistoryReply::ClipboardHistory { keep: 25, .. }
    ));
    let policy = flat_actions(action)
        .into_iter()
        .find_map(|action| match action {
            DesktopAction::ConfigureClipboardHistory { policy } => Some(policy),
            _ => None,
        })
        .expect("a changed choice reaches the broker with the answer");
    assert_eq!(policy.keep, 25);
    assert!(policy
        .never_remember
        .iter()
        .any(|held| held == "org.example.Vault"));
    assert_eq!(
        clipboard_history_preferences(&state).never_remember,
        ["org.example.Vault"]
    );

    let action = clipboard_history_request(
        &mut state,
        r#"{"operation":"forget_all","service":"clipboard_history","version":1}"#,
    );
    assert!(
        flat_actions(action.clone()).contains(&DesktopAction::ForgetClipboardHistory {
            forget: ClipboardHistoryForget::All,
        })
    );
    assert!(matches!(
        clipboard_history_answer(&action),
        ClipboardHistoryReply::ClipboardHistory { .. }
    ));

    assert_eq!(
        serde_json::to_string(&ClipboardHistoryReply::Unavailable {
            version: 1,
            reason: "No.".to_owned(),
        })
        .unwrap(),
        r#"{"result":"unavailable","version":1,"reason":"No."}"#
    );
}

#[test]
fn a_request_in_another_version_or_with_an_unusable_name_changes_nothing() {
    let mut state = clipboard_state();
    for body in [
        r#"{"operation":"query","service":"clipboard_history","version":2}"#,
        r#"{"operation":"set","service":"clipboard_history","version":1,"remember":false,"keep":5,"never_remember":["   "]}"#,
        r#"{"operation":"set","service":"clipboard_history","version":1,"remember":false,"keep":5,"never_remember":[],"more":1}"#,
    ] {
        let action = clipboard_history_request(&mut state, body);
        assert!(
            matches!(
                clipboard_history_answer(&action),
                ClipboardHistoryReply::Unavailable { .. }
            ),
            "{body}"
        );
        assert_eq!(
            clipboard_history_preferences(&state),
            ClipboardHistoryPreferences::default(),
            "{body}"
        );
    }
}

#[test]
fn a_history_failure_is_explained() {
    use seeddesk_core::desktop_protocol::ClipboardHistoryFailureKind;
    let (state, _) = pointer_event(
        clipboard_state(),
        DesktopEvent::ClipboardHistoryFailed {
            reason: ClipboardHistoryFailureKind::RestoreFailed,
        },
    );
    let generation = owned_generation_state(&state);
    assert!(generation.notifications.items.iter().any(|record| {
        record.notification.summary == "Clipboard history"
            && record
                .notification
                .body
                .contains("could not be read back from the clipboard history")
    }));
}
