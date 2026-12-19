fn polkit_origin(pid: u32, start_ticks: u64) -> DesktopServiceOrigin {
    DesktopServiceOrigin {
        installed_program: Default::default(),
        confined_application: None,
        service_context: BTreeMap::new(),
        peer: DesktopServiceProcess {
            pid: 900,
            start_ticks: 9_000,
            program: "/usr/lib/seeddesk/seeddesk-desktop".to_owned(),
        },
        delegated: Some(DesktopServiceProcess {
            pid,
            start_ticks,
            program: "/usr/bin/pkcheck".to_owned(),
        }),
        bus_application_id: Some(SEEDTERM_APPLICATION_ID.to_owned()),
    }
}

fn polkit_body(pid: u32, start_ticks: u64, conversation: u64) -> Vec<u8> {
    serde_json::to_vec(&crate::polkit::RelayCall::Authentication {
        version: crate::polkit::RELAY_VERSION,
        conversation,
        process_pid: pid,
        process_start_ticks: start_ticks,
        action: "change protected test settings".to_owned(),
        account: "seedtest".to_owned(),
        prompt: "Password".to_owned(),
        notes: Vec::new(),
        info_only: false,
        factor_error: false,
    })
    .unwrap()
}

fn open_polkit_prompt(state: &mut DesktopState, request: u64, conversation: u64) -> DesktopAction {
    let pid = 4242;
    let start_ticks = 42_420;
    handle_desktop_service_request(
        state,
        request,
        DesktopServiceRequestSource::ActiveDesktop,
        SEEDTERM_APPLICATION_ID.to_owned(),
        DesktopApplicationInstance::Launch { serial: 7 },
        polkit_origin(pid, start_ticks),
        polkit_body(pid, start_ticks, conversation),
        false,
    )
}

#[track_caller]
fn polkit_answer(action: DesktopAction) -> crate::polkit::RelayAnswer {
    decode_service_reply(&action)
}

fn polkit_primary(state: &mut DesktopState, pressed: bool) -> Option<DesktopAction> {
    handle_polkit_pointer_button(
        state,
        PRIMARY_POINTER_BUTTON,
        if pressed {
            DesktopPointerButtonState::Pressed
        } else {
            DesktopPointerButtonState::Released
        },
    )
}

#[test]
fn polkit_inventory_binds_the_subject_and_each_same_label_prompt_lifetime() {
    let _clock = StableTargetClock::new();
    let _secret = crate::polkit::hold_test_secret();
    let mut application = catalog_app(SEEDTERM_APPLICATION_ID, 940, 620);
    application.title = "SeedTerm".to_owned();
    let _catalog = hold_catalog(vec![application]);
    let mut state = desk_state();
    state.outputs = vec![rect(0, 0, 1280, 800)];
    rehome_displays(&mut state);
    open_polkit_prompt(&mut state, 851, 101);
    let prompt = generation_state(&state).authentication.clone().unwrap();
    polkit_settle_wait(&prompt);
    fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
    update_generation_state(&mut state, |generation| {
        generation.authentication.as_mut().unwrap().action =
            "Change protected SeedDesk test settings".to_owned();
    });
    refresh_scene(&mut state);
    let initial = shell_ui_inventory(&state);
    let painted_centres = state
        .scene
        .iter()
        .map(|element| {
            (
                i64::from(element.rectangle.x) + i64::from(element.rectangle.width) / 2,
                i64::from(element.rectangle.y) + i64::from(element.rectangle.height) / 2,
            )
        })
        .collect::<BTreeSet<_>>();
    assert!(initial.nodes_complete,
        "the actual 1280x800 PolicyKit prompt returned partial inventory with {} painted centres and {} semantic nodes",
        painted_centres.len(), initial.nodes.len());
    assert_eq!(initial.nodes_total, Some(initial.nodes.len()));
    validate_widget_inventory_payload(&initial).unwrap();
    let original = "polkit:l:7:1092:a5b4:353:65";
    let field = format!("{original}:credential");
    assert!(initial.nodes.iter().any(|node| matches!(
        node.value.as_ref(),
        Some(WidgetValue::Scope { complete: true, modal: Some(modal), .. })
            if modal.identity == original
    )));
    let credential = initial
        .nodes
        .iter()
        .find(|node| node.control_id.as_deref() == Some(&field))
        .unwrap();
    assert_eq!(credential.interaction.focused, Some(true));
    assert!(credential.interaction.enabled);
    assert!(credential.value.is_none());
    assert_eq!(
        initial.authentication,
        Some(lock_authentication_observation(&state))
    );

    for character in "InventorySecret734".chars() {
        crate::polkit::append_secret(101, character);
    }
    refresh_scene(&mut state);
    let typed = shell_ui_inventory(&state);
    assert!(!serde_json::to_string(&typed)
        .unwrap()
        .contains("InventorySecret734"));
    assert!(typed
        .nodes
        .iter()
        .any(|node| node.control_id.as_deref() == Some(&field)));
    cancel_polkit_prompt(&mut state);
    open_polkit_prompt(&mut state, 852, 102);
    refresh_scene(&mut state);
    let replacement = shell_ui_inventory(&state);
    validate_widget_inventory_payload(&replacement).unwrap();
    assert!(replacement
        .nodes
        .iter()
        .all(|node| node.control_id.as_deref() != Some(original)
            && node.control_id.as_deref() != Some(&field)));
    assert!(replacement
        .nodes
        .iter()
        .any(|node| node.control_id.as_deref() == Some("polkit:l:7:1092:a5b4:354:66:credential")));
    cancel_polkit_prompt(&mut state);
}

#[test]
fn polkit_inventory_keeps_one_control_when_readiness_changes_between_probes() {
    let _clock = StableTargetClock::new();
    let _secret = crate::polkit::hold_test_secret();
    let mut state = desk_state();
    open_polkit_prompt(&mut state, 854, 104);
    let prompt = generation_state(&state).authentication.clone().unwrap();
    let layout = polkit_prompt_layout(&state, &prompt).unwrap();
    state.pointer = stable_target_point(layout.authenticate);
    polkit_settle_wait(&prompt);
    let settling = shell_widget_inspection(&state).unwrap();
    assert!(!settling.nodes.last().unwrap().interactive);
    fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
    let ready = shell_widget_inspection(&state).unwrap();
    assert!(ready.nodes.last().unwrap().interactive);
    for paths in [[&settling, &ready], [&ready, &settling]] {
        let mut nodes = Vec::new();
        let mut identities = InventoryIndex::default();
        for path in paths {
            assert!(insert_inspection_path(
                &state,
                &path.nodes,
                &[],
                &mut nodes,
                &mut identities,
                MAX_WIDGET_INVENTORY_NODES
            ));
        }
        let inventory = WidgetInventoryPayload {
            authentication: Some(lock_authentication_observation(&state)),
            build_id: build_id().to_owned(),
            nodes_total: Some(nodes.len()),
            nodes_complete: true,
            nodes,
        };
        validate_widget_inventory_payload(&inventory).unwrap();
        let identity = format!("{}:authenticate", polkit_prompt_identity(&prompt).unwrap());
        let buttons = inventory
            .nodes
            .iter()
            .filter(|node| node.control_id.as_deref() == Some(identity.as_str()))
            .collect::<Vec<_>>();
        assert_eq!(buttons.len(), 1);
        assert!(
            !buttons[0].interaction.enabled && !buttons[0].interaction.supports_press,
            "a readiness disagreement cannot authorize input"
        );
    }
    cancel_polkit_prompt(&mut state);
}

#[test]
fn polkit_inventory_withholds_input_when_the_current_key_route_is_elsewhere() {
    let _clock = StableTargetClock::new();
    let _secret = crate::polkit::hold_test_secret();
    let mut state = desk_state();
    open_polkit_prompt(&mut state, 853, 103);
    let prompt = generation_state(&state).authentication.clone().unwrap();
    polkit_settle_wait(&prompt);
    fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
    let prompt = generation_state(&state).authentication.clone().unwrap();
    let layout = polkit_prompt_layout(&state, &prompt).unwrap();
    state.pointer = pt(f64::from(layout.field.x + 2), f64::from(layout.field.y + 2));
    let inspection = shell_widget_inspection(&state).unwrap();
    let field = inspection.nodes.last().unwrap();
    assert_eq!(polkit_prompt_control_focus(&state, field), Some(true));
    assert!(polkit_prompt_scope(&state, prompt.output).is_some());

    // Display confirmation owns keys while the same authentication request
    // remains live behind it. Mere request or field presence cannot admit input.
    state.display_change = DisplayChange::Pending {
        id: 7,
        remaining_millis: 15_000,
    };
    assert_eq!(
        InteractionRoute::of(&state).keyboard(),
        InteractionOwner::DisplayConfirmation
    );
    assert!(generation_state(&state).authentication.is_some());
    assert_eq!(polkit_prompt_control_focus(&state, field), Some(false));
    assert!(polkit_prompt_scope(&state, prompt.output).is_none());
    refresh_scene(&mut state);
    assert!(shell_ui_inventory(&state).nodes.iter().all(|node| !node
        .control_id
        .as_deref()
        .is_some_and(|id| id.starts_with("polkit:"))));
    state.display_change = DisplayChange::Idle;
    assert_eq!(polkit_prompt_control_focus(&state, field), Some(true));
    cancel_polkit_prompt(&mut state);
}

#[test]
fn a_trusted_polkit_request_draws_a_modal_uncaptured_prompt() {
    let _secret = crate::polkit::hold_test_secret();
    let _catalog = hold_catalog(vec![catalog_app(SEEDTERM_APPLICATION_ID, 940, 620)]);
    let mut state = desk_state();
    let focused = state.focused_window;
    assert_eq!(open_polkit_prompt(&mut state, 801, 91), DesktopAction::None);
    let prompt = owned_generation_state(&state)
        .authentication
        .expect("the trusted request opens a prompt");
    assert_eq!(prompt.restore_focus, focused);
    assert_eq!(state.focused_window, None);
    assert!(polkit_application_name(&prompt).contains(SEEDTERM_APPLICATION_ID));
    assert!(polkit_application_name(&prompt).contains("/usr/bin/pkcheck"));

    refresh_scene(&mut state);
    assert_eq!(state.appearance.scene_plane, ScenePlane::Modal);
    assert_eq!(state.capture_scene_plane, ScenePlane::Chrome);
    let output = state.outputs[0];
    assert!(state.scene.iter().any(
        |element| element.rectangle == SceneRect::from_logical(output)
            && element.rgba == curtain_rgba()
    ));
    assert!(state.capture_scene.iter().all(|element| element.rectangle
        != SceneRect::from_logical(output)
        || element.rgba != curtain_rgba()));
    assert!(state
        .capture_scene
        .iter()
        .all(|element| element.rgba != panel_rgba()));

    let layout = polkit_prompt_layout(&state, &prompt).unwrap();
    state.pointer = pt(f64::from(layout.panel.x + 2), f64::from(layout.panel.y + 2));
    let inspection = shell_widget_inspection(&state).expect("the prompt panel is inspectable");
    validate_widget_inspection(&inspection).unwrap();
    let label = &inspection.nodes.last().unwrap().label;
    assert!(label.contains(SEEDTERM_APPLICATION_ID));
    assert!(label.contains("change protected test settings"));
    assert!(label.contains("seedtest"));

    let field = layout.field;
    state.pointer = pt(f64::from(field.x + 2), f64::from(field.y + 2));
    let inspection = shell_widget_inspection(&state).expect("the prompt is inspectable");
    assert_eq!(inspection.nodes.last().unwrap().label, "Password");

    update_generation_state(&mut state, |generation| {
        let prompt = generation.authentication.as_mut().unwrap();
        prompt.action = "a".repeat(crate::polkit::MAX_DISPLAY_TEXT_BYTES);
        prompt.prompt = "p".repeat(crate::polkit::MAX_DISPLAY_TEXT_BYTES);
    });
    state.pointer = pt(f64::from(layout.panel.x + 2), f64::from(layout.panel.y + 2));
    validate_widget_inspection(&shell_widget_inspection(&state).unwrap()).unwrap();

    crate::polkit::clear_secret(None);
}

#[test]
fn authentication_input_is_process_local_and_cancellation_restores_focus() {
    let _clock = StableTargetClock::new();
    let _secret = crate::polkit::hold_test_secret();
    let mut state = desk_state();
    let focused = state.focused_window;
    open_polkit_prompt(&mut state, 802, 92);
    let prompt = generation_state(&state).authentication.clone().unwrap();
    polkit_settle_wait(&prompt);
    fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
    for character in "credential-canary".chars() {
        let (action, consumed) =
            handle_polkit_key(&mut state, key_press(30).with_text(character)).unwrap();
        assert_eq!(action, DesktopAction::None);
        assert!(consumed);
    }
    assert_eq!(
        crate::polkit::secret_len(92),
        "credential-canary".chars().count()
    );
    let encoded = serde_json::to_string(&state).unwrap();
    assert!(!encoded.contains("credential-canary"));
    let action = cancel_polkit_prompt(&mut state);
    assert_eq!(
        polkit_answer(action),
        crate::polkit::RelayAnswer::Cancel {
            version: crate::polkit::RELAY_VERSION
        }
    );
    assert!(owned_generation_state(&state).authentication.is_none());
    assert_eq!(state.focused_window, focused);
    assert_eq!(crate::polkit::append_secret(92, 'x'), 0);
}

#[test]
fn an_administrator_password_lies_in_memory_no_core_dump_contains() {
    let _clock = StableTargetClock::new();
    let _secret = crate::polkit::hold_test_secret();
    let mut state = desk_state();
    open_polkit_prompt(&mut state, 803, 97);
    let prompt = generation_state(&state).authentication.clone().unwrap();
    polkit_settle_wait(&prompt);
    fix_keyboard_clock(fixed_keyboard_clock() + BAR_SETTLE);
    for character in "kept-out-of-cores".chars() {
        let (action, consumed) =
            handle_polkit_key(&mut state, key_press(30).with_text(character)).unwrap();
        assert_eq!(action, DesktopAction::None);
        assert!(consumed);
    }
    assert_eq!(crate::polkit::secret_len(97), "kept-out-of-cores".len());
    assert!(crate::polkit::private_secret_excluded_from_core_dumps(
        secret_owner(&prompt)
    ));
    cancel_polkit_prompt(&mut state);
    crate::polkit::clear_secret(None);
}

#[test]
fn a_window_that_closed_behind_a_prompt_leaves_the_keyboard_with_the_front_one() {
    // Guards against a file dialog closing behind an active polkit prompt and stranding keyboard
    // focus on None instead of handing focus to the remaining front window.
    let _secret = crate::polkit::hold_test_secret();
    let mut state = desk_state();
    open_polkit_prompt(&mut state, 804, 94);
    state.windows.retain(|window| window.id != 1);
    cancel_polkit_prompt(&mut state);
    assert!(generation_state(&state).authentication.is_none());
    assert_eq!(
        state.focused_window,
        Some(2),
        "the keyboard falls back to the front-most window rather than to nothing"
    );
}

#[test]
fn locking_cancels_authentication_and_erases_its_input() {
    let _secret = crate::polkit::hold_test_secret();
    let mut state = desk_state();
    open_polkit_prompt(&mut state, 803, 93);
    assert_eq!(crate::polkit::append_secret(93, 'x'), 1);
    let action = lock_desktop(&mut state);
    assert_eq!(
        polkit_answer(action),
        crate::polkit::RelayAnswer::Cancel {
            version: crate::polkit::RELAY_VERSION,
        }
    );
    let generation = owned_generation_state(&state);
    assert!(generation.locked());
    assert!(generation.authentication.is_none());
    assert_eq!(crate::polkit::append_secret(93, 'y'), 0);
}

#[test]
fn a_forged_or_stale_process_identity_never_opens_the_prompt() {
    let _secret = crate::polkit::hold_test_secret();
    let mut state = desk_state();
    let answer = handle_desktop_service_request(
        &mut state,
        804,
        DesktopServiceRequestSource::ActiveDesktop,
        "forged-pretty-name".to_owned(),
        DesktopApplicationInstance::Process {
            pid: 4242,
            start_ticks: 88,
        },
        polkit_origin(4242, 99),
        polkit_body(4242, 88, 94),
        false,
    );
    assert_eq!(
        polkit_answer(answer),
        crate::polkit::RelayAnswer::Cancel {
            version: crate::polkit::RELAY_VERSION
        }
    );
    assert!(owned_generation_state(&state).authentication.is_none());
    assert_eq!(crate::polkit::append_secret(94, 'x'), 0);
}

#[test]
fn an_output_too_small_to_state_the_decision_cannot_take_a_credential() {
    let _secret = crate::polkit::hold_test_secret();
    let mut state = desk_state();
    state.outputs[0].width = 399;
    state.outputs[0].height = 339;
    let answer = open_polkit_prompt(&mut state, 809, 98);
    assert_eq!(
        polkit_answer(answer),
        crate::polkit::RelayAnswer::Cancel {
            version: crate::polkit::RELAY_VERSION
        }
    );
    assert!(owned_generation_state(&state).authentication.is_none());
    assert_eq!(crate::polkit::append_secret(98, 'x'), 0);
}

#[test]
fn a_closed_relay_and_a_restored_prompt_both_drop_sensitive_state() {
    let _secret = crate::polkit::hold_test_secret();
    let mut state = desk_state();
    open_polkit_prompt(&mut state, 805, 95);
    assert_eq!(crate::polkit::append_secret(95, 'x'), 1);
    polkit_service_request_closed(&mut state, 805);
    assert!(owned_generation_state(&state).authentication.is_none());
    assert_eq!(crate::polkit::append_secret(95, 'y'), 0);

    open_polkit_prompt(&mut state, 806, 96);
    assert_eq!(crate::polkit::append_secret(96, 'z'), 1);
    discard_restored_polkit_prompt(&mut state);
    assert!(owned_generation_state(&state).authentication.is_none());
    assert_eq!(crate::polkit::append_secret(96, 'q'), 0);
}

#[test]
fn external_modal_requests_cannot_cover_or_wait_behind_authentication() {
    let _secret = crate::polkit::hold_test_secret();
    let mut state = desk_state();
    open_polkit_prompt(&mut state, 807, 97);

    assert!(matches!(
        begin_widget_picker(&mut state, 41),
        DesktopAction::CompleteWidgetPick {
            picker: 41,
            selection: None
        }
    ));
    assert!(matches!(
        begin_window_process_picker(&mut state, 42, WindowPickPurpose::FindProcess),
        DesktopAction::CompleteWindowProcessPick {
            picker: 42,
            window: None
        }
    ));

    let body = portal::encode_policy_call(portal::PolicyCall::Screenshot {
        request_handle: "/org/freedesktop/portal/desktop/request/1_2/during_auth".to_owned(),
        interactive: true,
        target: 0,
    })
    .unwrap();
    let action = portal_service_call(
        &mut state,
        808,
        "browser",
        DesktopApplicationInstance::Launch { serial: 8 },
        asking_program("/usr/bin/browser", 4242),
        body,
    );
    assert_eq!(
        portal::decode_policy_reply(expect_service_reply(&action).1).unwrap(),
        portal::PolicyReply::Refused {
            reason: portal::Refusal::Limit
        }
    );

    let directory = tempfile::tempdir().unwrap();
    let chooser_body = portal::encode_policy_call(portal::PolicyCall::ChooseFiles {
        request_handle: "/org/freedesktop/portal/desktop/request/1_2/files_during_auth".to_owned(),
        request: Box::new(portal::FileChooserRequest {
            parent_window: String::new(),
            title: "Choose a file".to_owned(),
            accept_label: None,
            modal: true,
            kind: portal::FileChooserKind::OpenFile {
                multiple: false,
                directory: false,
            },
            filters: Vec::new(),
            current_filter: None,
            choices: Vec::new(),
            current_folder: Some(directory.path().to_str().unwrap().as_bytes().to_vec()),
            current_file: None,
            current_name: None,
        }),
    })
    .unwrap();
    let action = portal_service_call(
        &mut state,
        809,
        "browser",
        DesktopApplicationInstance::Launch { serial: 8 },
        asking_program("/usr/bin/browser", 4242),
        chooser_body,
    );
    assert_eq!(
        portal::decode_policy_reply(expect_service_reply(&action).1).unwrap(),
        portal::PolicyReply::Refused {
            reason: portal::Refusal::Limit
        }
    );
    assert!(owned_generation_state(&state).portal_file_chooser.is_none());

    let output = shell_outputs(&state)[0];
    begin_shutdown_confirmation(&mut state, output, SessionDirective::PowerOff);
    let generation = owned_generation_state(&state);
    assert!(generation.authentication.is_some());
    assert!(generation.widget_picker.is_none());
    assert!(generation.portal_picker.is_none());
    assert!(generation.shutdown.is_none());
    validate_private_state(&state).unwrap();

    crate::polkit::clear_secret(None);
}

/// A file question is put by an ordinary application window now, so a
/// credential prompt arriving while one is pending is drawn as usual. The
/// exclusion the desktop keeps is between the curtains it draws itself.
#[test]
fn a_pending_file_question_does_not_turn_an_authentication_request_away() {
    let _secret = crate::polkit::hold_test_secret();
    let mut explorer = catalog_app(FILE_EXPLORER_APPLICATION_ID, 1000, 640);
    explorer.open_path = true;
    let _catalog = hold_catalog(vec![explorer]);
    let directory = tempfile::tempdir().unwrap();
    let mut state = desk_state();
    let chooser_body = portal::encode_policy_call(portal::PolicyCall::ChooseFiles {
        request_handle: "/org/freedesktop/portal/desktop/request/1_2/files_before_auth".to_owned(),
        request: Box::new(portal::FileChooserRequest {
            parent_window: String::new(),
            title: "Choose a file".to_owned(),
            accept_label: None,
            modal: true,
            kind: portal::FileChooserKind::OpenFile {
                multiple: false,
                directory: false,
            },
            filters: Vec::new(),
            current_filter: None,
            choices: Vec::new(),
            current_folder: Some(directory.path().to_str().unwrap().as_bytes().to_vec()),
            current_file: None,
            current_name: None,
        }),
    })
    .unwrap();
    assert!(matches!(
        portal_service_call(
            &mut state,
            810,
            "browser",
            DesktopApplicationInstance::Launch { serial: 8 },
            asking_program("/usr/bin/browser", 4242),
            chooser_body
        ),
        DesktopAction::LaunchApplication { .. }
    ));
    assert!(generation_state(&state).portal_file_chooser.is_some());

    assert_eq!(open_polkit_prompt(&mut state, 811, 98), DesktopAction::None);
    let generation = owned_generation_state(&state);
    assert!(generation.authentication.is_some());
    assert!(
        generation.portal_file_chooser.is_some(),
        "the pending question is left exactly as it was"
    );
    validate_private_state(&state).unwrap();

    crate::polkit::clear_secret(None);
}

#[test]
fn polkit_absorbs_ordinary_input_and_does_not_arm_repeat_while_settling() {
    let _clock = StableTargetClock::new();
    let _secret = crate::polkit::hold_test_secret();
    let at = fixed_keyboard_clock();
    let mut state = desk_state();
    open_polkit_prompt(&mut state, 881, 181);
    refresh_scene(&mut state);
    let prompt = generation_state(&state).authentication.clone().unwrap();
    let layout = polkit_prompt_layout(&state, &prompt).unwrap();
    assert!(state.wake_after_micros.is_some_and(|wait| wait <= 500_000));
    for rectangle in [layout.field, layout.cancel, layout.authenticate] {
        state.pointer = stable_target_point(rectangle);
        assert!(
            !shell_widget_inspection(&state)
                .unwrap()
                .nodes
                .last()
                .unwrap()
                .interactive
        );
        assert_eq!(polkit_primary(&mut state, true), Some(DesktopAction::None));
        assert!(generation_state(&state).authentication.is_some());
        assert!(state.scene.iter().any(|element| element.rectangle
            == SceneRect::from_logical(rectangle)
            && element.rgba == settling_veil_rgba()));
    }
    let result = handle_polkit_key(&mut state, key_press(30).with_text('a'));
    assert_eq!(result, Some((DesktopAction::None, true)));
    assert_eq!(crate::polkit::secret_len(181), 0);
    fix_keyboard_clock(at + Duration::from_millis(499));
    state.pointer = stable_target_point(layout.cancel);
    assert_eq!(polkit_primary(&mut state, true), Some(DesktopAction::None));
    fix_keyboard_clock(at + BAR_SETTLE);
    assert!(
        shell_widget_inspection(&state)
            .unwrap()
            .nodes
            .last()
            .unwrap()
            .interactive
    );
    assert_eq!(polkit_primary(&mut state, true), Some(DesktopAction::None));
    let action = polkit_primary(&mut state, false).unwrap();
    assert!(matches!(
        polkit_answer(action),
        crate::polkit::RelayAnswer::Cancel { .. }
    ));
    open_polkit_prompt(&mut state, 882, 182);
    state.pointer = stable_target_point(layout.authenticate);
    assert_eq!(polkit_primary(&mut state, true), Some(DesktopAction::None));
    set_held_key(None);
    let (_, _, consumed) = key_event(state.clone(), key_press(30).with_text('a'));
    assert!(consumed);
    assert!(held_key().is_none());
    let newly_opened = fixed_keyboard_clock();
    for code in [
        RETURN_EVDEV_CODE,
        KEYPAD_ENTER_EVDEV_CODE,
        BACKSPACE_EVDEV_CODE,
        30,
    ] {
        assert_eq!(
            handle_polkit_key(&mut state, key_press(code).with_text('a')),
            Some((DesktopAction::None, true))
        );
    }
    assert_eq!(crate::polkit::secret_len(182), 0);
    fix_keyboard_clock(newly_opened + BAR_SETTLE);
    handle_polkit_key(&mut state, key_press(30).with_text('b'));
    assert_eq!(crate::polkit::secret_len(182), 1);
    let (action, consumed) = handle_polkit_key(&mut state, key_press(RETURN_EVDEV_CODE)).unwrap();
    assert!(consumed);
    assert!(matches!(
        polkit_answer(action),
        crate::polkit::RelayAnswer::Submit { .. }
    ));
}

#[test]
fn authentication_buttons_require_the_original_prompt_and_a_same_button_release() {
    let _clock = StableTargetClock::new();
    let _secret = crate::polkit::hold_test_secret();
    for authenticate in [false, true] {
        for outside in [false, true] {
            let mut state = desk_state();
            open_polkit_prompt(&mut state, 881, 181);
            let at = fixed_keyboard_clock();
            fix_keyboard_clock(at + BAR_SETTLE);
            let layout = polkit_prompt_layout(
                &state,
                generation_state(&state).authentication.as_ref().unwrap(),
            )
            .unwrap();
            let start = center_of(if authenticate {
                layout.authenticate
            } else {
                layout.cancel
            });
            state.pointer = start;
            assert_eq!(polkit_primary(&mut state, true), Some(DesktopAction::None));
            state.pointer = if outside {
                pt(1.0, 1.0)
            } else {
                center_of(if authenticate {
                    layout.cancel
                } else {
                    layout.authenticate
                })
            };
            assert_eq!(polkit_primary(&mut state, false), Some(DesktopAction::None));
            assert!(generation_state(&state).authentication.is_some());
            state.pointer = start;
            assert_eq!(polkit_primary(&mut state, false), Some(DesktopAction::None));
            polkit_primary(&mut state, true);
            polkit_service_request_closed(&mut state, 881);
            open_polkit_prompt(&mut state, 882, 182);
            fix_keyboard_clock(at + BAR_SETTLE * 2);
            assert_eq!(polkit_primary(&mut state, false), Some(DesktopAction::None));
            assert!(generation_state(&state).authentication.is_some());
            polkit_primary(&mut state, true);
            let action = polkit_primary(&mut state, false).unwrap();
            assert!(matches!(
                action,
                DesktopAction::AnswerDesktopServiceRequest { request: 882, .. }
            ));
        }
    }
}

fn slow_polkit_key(
    state: DesktopState,
    code: u32,
    direction: ShortcutKeyState,
) -> (DesktopState, DesktopAction, bool) {
    let mut key = key_press(code).key_state(direction);
    key.text = (code == 30).then_some('a');
    key_event(state, key)
}

#[test]
fn slow_keys_before_or_during_authentication_arrival_never_edit_or_submit_later() {
    let _clock = StableTargetClock::new();
    let _secret = crate::polkit::hold_test_secret();
    use ShortcutKeyState::{Pressed, Released};
    for delay in [600, 1000] {
        for code in [30, RETURN_EVDEV_CODE] {
            for before in [true, false] {
                let began = fixed_keyboard_clock();
                let mut state = desk_state();
                choose_slow_keys(&mut state, false, delay);
                let (next, _, _) = slow_polkit_key(state, code, Released);
                state = next;
                choose_slow_keys(&mut state, true, delay);
                if before {
                    let (next, _, consumed) = slow_polkit_key(state, code, Pressed);
                    assert!(consumed);
                    state = next;
                    fix_keyboard_clock(began + Duration::from_millis(50));
                }
                open_polkit_prompt(&mut state, 901, 201);
                if !before {
                    fix_keyboard_clock(began + Duration::from_millis(50));
                    let (next, _, consumed) = slow_polkit_key(state, code, Pressed);
                    assert!(consumed);
                    state = next;
                }
                fix_keyboard_clock(began + Duration::from_millis(1500));
                let (next, action) = ring_wake(state, 1_450_000);
                assert!(!delivers(&action, code));
                assert!(service_answer(&action, 901).is_none());
                assert!(generation_state(&next).authentication.is_some());
                assert_eq!(crate::polkit::secret_len(201), 0);
                let (mut state, _, _) = slow_polkit_key(next, code, Released);
                // A new physical press after the guard retains Slow Keys.
                let (next, _, consumed) = slow_polkit_key(state, code, Pressed);
                assert!(consumed);
                fix_keyboard_clock(began + Duration::from_millis(1500 + u64::from(delay)));
                let (next, action) = ring_wake(next, u64::from(delay) * 1000);
                state = next;
                if code == 30 {
                    assert_eq!(crate::polkit::secret_len(201), 1);
                    assert!(service_answer(&action, 901).is_none());
                } else {
                    assert!(service_answer(&action, 901).is_some());
                    assert!(generation_state(&state).authentication.is_none());
                }
                let (mut state, _, _) = slow_polkit_key(state, code, Released);
                cancel_polkit_prompt(&mut state);
            }
        }
    }
}

#[test]
fn authentication_closure_retires_waiting_slow_keys_and_keeps_shield_release_pairs() {
    let _clock = StableTargetClock::new();
    let _secret = crate::polkit::hold_test_secret();
    use ShortcutKeyState::{Pressed, Released};
    for close in [false, true] {
        let began = fixed_keyboard_clock();
        let mut state = desk_state();
        choose_slow_keys(&mut state, true, 1000);
        open_polkit_prompt(&mut state, 911, 211);
        fix_keyboard_clock(began + BAR_SETTLE);
        let (mut state, _, _) = slow_polkit_key(state, 30, Pressed);
        if close {
            polkit_service_request_closed(&mut state, 911);
        } else {
            cancel_polkit_prompt(&mut state);
        }
        open_polkit_prompt(&mut state, 912, 212);
        fix_keyboard_clock(began + Duration::from_millis(2000));
        let (state, action) = ring_wake(state, 1_500_000);
        assert!(!delivers(&action, 30));
        assert_eq!(crate::polkit::secret_len(212), 0);
        let (mut state, _, _) = slow_polkit_key(state, 30, Released);
        // A shielded press remains suppressed through withdrawal and replacement.
        polkit_service_request_closed(&mut state, 912);
        open_polkit_prompt(&mut state, 913, 213);
        let (mut state, _, _) = slow_polkit_key(state, 30, Pressed);
        polkit_service_request_closed(&mut state, 913);
        open_polkit_prompt(&mut state, 914, 214);
        fix_keyboard_clock(began + Duration::from_millis(3500));
        let (state, _, consumed) = slow_polkit_key(state, 30, Pressed);
        assert!(
            consumed,
            "a repeated press of the still-held shielded key stays suppressed"
        );
        let (state, _, consumed) = slow_polkit_key(state, 30, Released);
        assert!(consumed);
        assert_eq!(crate::polkit::secret_len(214), 0);
        // An ordinary early release also never counts later.
        let (state, _, _) = slow_polkit_key(state, 30, Pressed);
        fix_keyboard_clock(began + Duration::from_millis(3600));
        let (state, _, _) = slow_polkit_key(state, 30, Released);
        fix_keyboard_clock(began + Duration::from_millis(5000));
        let (mut state, action) = ring_wake(state, 1_400_000);
        assert!(!delivers(&action, 30));
        assert_eq!(crate::polkit::secret_len(214), 0);
        cancel_polkit_prompt(&mut state);
    }
}

#[test]
fn authentication_pointer_gestures_do_not_cross_the_guard_output_order_or_lock() {
    let _clock = StableTargetClock::new();
    let _secret = crate::polkit::hold_test_secret();
    for change in 0..3 {
        let mut state = desk_state();
        state.outputs = two_screens();
        rehome_displays(&mut state);
        open_polkit_prompt(&mut state, 921, 221);
        let at = fixed_keyboard_clock();
        if change != 0 {
            fix_keyboard_clock(at + BAR_SETTLE);
        }
        let prompt = generation_state(&state).authentication.clone().unwrap();
        let start = center_of(polkit_prompt_layout(&state, &prompt).unwrap().authenticate);
        let (mut state, action) =
            pointer_down_button_at(state, start.x, start.y, PRIMARY_POINTER_BUTTON);
        assert_eq!(action, DesktopAction::None);
        if change == 0 {
            fix_keyboard_clock(at + BAR_SETTLE);
        } else if change == 1 {
            state.outputs.swap(0, 1);
            state.displays.swap(0, 1);
        } else {
            lock_desktop(&mut state);
        }
        refresh_scene(&mut state);
        let (mut state, action) = prompt_release_at(state, start);
        assert_eq!(action, DesktopAction::None);
        if change != 2 {
            assert!(generation_state(&state).authentication.is_some());
        }
        assert_eq!(crate::polkit::secret_len(221), 0);
        assert!(!polkit_pointer_claimed());
        cancel_polkit_prompt(&mut state);
    }
}

#[test]
fn confirmation_buttons_ignore_nonprimary_pointer_pairs() {
    let _clock = StableTargetClock::new();
    let _secret = crate::polkit::hold_test_secret();
    let mut state = wake(display_trial_state(), 500_000);
    state.pointer = center_of(display_confirmation_layout(state.outputs[0]).2);
    for button in [CONTEXT_MENU_BUTTON, 274] {
        for direction in [
            DesktopPointerButtonState::Pressed,
            DesktopPointerButtonState::Released,
        ] {
            assert_eq!(
                handle_display_confirmation_pointer(&mut state, button, direction),
                DesktopAction::None
            );
        }
    }
    assert!(matches!(
        state.display_change,
        DisplayChange::Pending { .. }
    ));
    let mut state = desk_state();
    open_polkit_prompt(&mut state, 931, 231);
    let at = fixed_keyboard_clock();
    fix_keyboard_clock(at + BAR_SETTLE);
    let prompt = generation_state(&state).authentication.clone().unwrap();
    let layout = polkit_prompt_layout(&state, &prompt).unwrap();
    state.pointer = center_of(layout.authenticate);
    assert!(polkit_settle_wait(&prompt).is_none());
    assert!(!polkit_pointer_claimed(), "hover needs no held press");
    refresh_scene(&mut state);
    let fill = SceneRect::from_logical(rect(
        layout.authenticate.x + lock_field_border(),
        layout.authenticate.y + lock_field_border(),
        layout.authenticate.width - lock_field_border() * 2,
        layout.authenticate.height - lock_field_border() * 2,
    ));
    assert!(
        state
            .scene
            .iter()
            .any(|element| { element.rectangle == fill && element.rgba == button_armed_rgba() }),
        "Authenticate is selected under the pointer after the guard"
    );
    for button in [CONTEXT_MENU_BUTTON, 274] {
        for direction in [
            DesktopPointerButtonState::Pressed,
            DesktopPointerButtonState::Released,
        ] {
            assert_eq!(
                handle_polkit_pointer_button(&mut state, button, direction),
                Some(DesktopAction::None)
            );
        }
    }
    assert!(generation_state(&state).authentication.is_some());
    assert!(!polkit_pointer_claimed());
    cancel_polkit_prompt(&mut state);
}
