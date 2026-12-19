fn set_input_method(engine: Option<&str>) -> Vec<u8> {
    keyboard_body(KeyboardServiceRequest::SetInputMethod {
        service: KEYBOARD_SERVICE.to_owned(),
        version: KEYBOARD_SERVICE_VERSION,
        engine: engine.map(str::to_owned),
    })
}

fn every_action(action: &DesktopAction) -> Vec<DesktopAction> {
    flatten_actions(action.clone())
        .into_iter()
        .filter(|item| *item != DesktopAction::None)
        .collect()
}

fn configured_input_method(action: &DesktopAction) -> Option<InputMethodPolicy> {
    every_action(action)
        .into_iter()
        .find_map(|action| match action {
            DesktopAction::ConfigureInputMethod { input_method } => Some(input_method),
            _ => None,
        })
}

fn started_engine(action: &DesktopAction) -> bool {
    every_action(action).iter().any(|action| {
        matches!(
            action,
            DesktopAction::LaunchApplication {
                application_id,
                activation_source: LaunchActivationSource::Background,
                ..
            } if application_id == INPUT_METHOD_APPLICATION_ID
        )
    })
}

fn press_super_space(state: DesktopState) -> (DesktopState, DesktopAction, bool) {
    press_key(state, MOD_SUPER, SPACE_EVDEV_CODE)
}

fn broker_holds(
    mut state: DesktopState,
    policy: InputMethodPolicy,
    connected: bool,
) -> DesktopState {
    state.keyboard.input_method = seeddesk_core::desktop_protocol::DesktopInputMethod {
        policy,
        connected,
        grabbed: connected,
    };
    state
}

fn typing_through(engine_enabled: bool) -> InputMethodPolicy {
    InputMethodPolicy {
        application_id: Some(INPUT_METHOD_APPLICATION_ID.to_owned()),
        enabled: engine_enabled,
        launch_environment: BTreeMap::from([
            ("QT_IM_MODULE".to_owned(), "fcitx".to_owned()),
            ("QT_IM_MODULES".to_owned(), "wayland;fcitx".to_owned()),
        ]),
    }
}

#[test]
fn choosing_fcitx5_names_the_engine_enables_it_and_starts_it() {
    forget_input_method_engine_started();
    let mut state = desk_state();
    let action = keyboard_request(&mut state, set_input_method(Some("fcitx5")));
    assert_eq!(configured_input_method(&action), Some(typing_through(true)));
    assert!(
        started_engine(&action),
        "the engine is a background launch of the registry entry: {action:?}"
    );
    let KeyboardServiceReply::Keyboard {
        input_method,
        input_method_active,
        ..
    } = keyboard_answer(&action)
    else {
        panic!("a choice is answered with the keyboard");
    };
    assert_eq!(input_method.as_deref(), Some("fcitx5"));
    assert!(input_method_active);
    assert_eq!(
        owned_persistent_state(&state).input_method,
        Some(InputMethodChoice {
            engine: InputMethodEngine::Fcitx5,
            active: true,
        })
    );
    let typing = typing_method(&state);
    assert!(
        typing.input_method,
        "the bar says an input method is in use"
    );
    assert_eq!(typing.label, INPUT_METHOD_LABEL);
    assert!(
        typing.detail.contains("not running"),
        "the broker has not reported the engine connected yet: {}",
        typing.detail
    );
}

#[test]
fn x11_gtk_programs_compose_through_xim_only_while_an_input_method_is_chosen() {
    use seeddesk_core::desktop_protocol::DesktopXSetting;
    forget_input_method_engine_started();
    let mut state = desk_state();
    assert_eq!(desktop_x_settings(&state).get("Gtk/IMModule"), None);
    keyboard_request(&mut state, set_input_method(Some("fcitx5")));
    assert_eq!(
        desktop_x_settings(&state).get("Gtk/IMModule"),
        Some(&DesktopXSetting::String("xim".to_owned()))
    );
    keyboard_request(&mut state, set_input_method(None));
    assert_eq!(desktop_x_settings(&state).get("Gtk/IMModule"), None);
}

#[test]
fn an_engine_this_desktop_cannot_start_is_refused() {
    forget_input_method_engine_started();
    let mut state = desk_state();
    let action = keyboard_request(&mut state, set_input_method(Some("ibus")));
    assert!(matches!(
        keyboard_answer(&action),
        KeyboardServiceReply::Unavailable { .. }
    ));
    assert_eq!(configured_input_method(&action), None);
    assert!(!started_engine(&action));
    assert_eq!(owned_persistent_state(&state).input_method, None);
}

#[test]
fn super_space_switches_between_the_input_method_and_the_layout() {
    forget_input_method_engine_started();
    let mut state = desk_state();
    keyboard_request(&mut state, set_input_method(Some("fcitx5")));
    let state = broker_holds(state, typing_through(true), true);

    let (state, action, consumed) = press_super_space(state);
    assert!(
        consumed,
        "the combination never reaches the focused application"
    );
    assert_eq!(
        configured_input_method(&action),
        Some(typing_through(false)),
        "the engine stays named and connected, and fields stop going to it"
    );
    assert!(
        !started_engine(&action),
        "a connected engine is never started again"
    );
    assert!(
        !typing_method(&state).input_method,
        "the bar shows the layout again"
    );
    let state = broker_holds(state, typing_through(false), true);

    let (state, action, consumed) = press_super_space(state);
    assert!(consumed);
    assert_eq!(configured_input_method(&action), Some(typing_through(true)));
    let typing = typing_method(&state);
    assert!(typing.input_method);
    assert_eq!(typing.detail, "Input method: Fcitx5");
}

#[test]
fn super_space_without_an_input_method_is_kept_and_changes_nothing() {
    forget_input_method_engine_started();
    let state = desk_state();
    let (state, action, consumed) = press_super_space(state);
    assert!(
        consumed,
        "the combination is the desktop's whether or not one was chosen"
    );
    assert_eq!(configured_input_method(&action), None);
    assert!(!started_engine(&action));
    assert_eq!(owned_persistent_state(&state).input_method, None);
}

#[test]
fn an_engine_that_is_not_running_is_started_once_until_somebody_asks_again() {
    forget_input_method_engine_started();
    let mut state = desk_state();
    let action = keyboard_request(&mut state, set_input_method(Some("fcitx5")));
    assert!(started_engine(&action));
    // The broker accepted the declaration and no engine connected — Fcitx5
    // is not installed, or it exited.
    let state = broker_holds(state, typing_through(true), false);
    let mut state = state;
    let settled = settle_input_method(&mut state);
    assert!(
        !started_engine(&settled),
        "a missing engine is not started on every request"
    );
    assert_eq!(
        settled,
        DesktopAction::None,
        "the broker holds what is wanted"
    );

    let (state, _, _) = press_super_space(state);
    let state = broker_holds(state, typing_through(false), false);
    let (_, action, _) = press_super_space(state);
    assert!(started_engine(&action), "asking again starts it again");
}

#[test]
fn a_successor_generation_asks_for_nothing_the_broker_already_holds() {
    forget_input_method_engine_started();
    let mut state = desk_state();
    keyboard_request(&mut state, set_input_method(Some("fcitx5")));
    let mut state = broker_holds(state, typing_through(true), true);
    // A reload is a new process, which has started nothing.
    forget_input_method_engine_started();
    assert_eq!(settle_input_method(&mut state), DesktopAction::None);
}

#[test]
fn stopping_the_input_method_withdraws_it_from_the_broker() {
    forget_input_method_engine_started();
    let mut state = desk_state();
    keyboard_request(&mut state, set_input_method(Some("fcitx5")));
    let mut state = broker_holds(state, typing_through(true), true);
    let action = keyboard_request(&mut state, set_input_method(None));
    assert_eq!(
        configured_input_method(&action),
        Some(InputMethodPolicy::default()),
        "no application may act as the input method any more"
    );
    assert_eq!(owned_persistent_state(&state).input_method, None);
    assert!(!typing_method(&state).input_method);
}

#[test]
fn a_desktop_that_chose_no_input_method_asks_the_broker_for_nothing() {
    forget_input_method_engine_started();
    let mut state = desk_state();
    assert_eq!(settle_input_method(&mut state), DesktopAction::None);
}

#[test]
fn the_registry_starts_the_engine_on_wayland_with_a_session_bus() {
    let spec = generation_manifest(desktop_policy())
        .applications
        .into_iter()
        .find(|application| application.id == INPUT_METHOD_APPLICATION_ID)
        .expect("the registry declares the input method entry");
    assert_eq!(spec.display_server, ApplicationDisplayServer::Wayland);
    assert_eq!(
        spec.background, None,
        "it starts only when somebody chose it"
    );
    assert_eq!(
        spec.source,
        ApplicationSource::Bundled {
            artifact: SESSION_BUS_HOLDER_ARTIFACT.to_owned(),
        }
    );
    assert!(
        spec.arguments.contains(&ApplicationValue::Literal {
            text: "exec fcitx5".to_owned(),
        }),
        "{:?}",
        spec.arguments
    );
}

#[track_caller]
fn expect_text_input(state: &DesktopState) -> seeddesk_core::desktop_protocol::DesktopTextInput {
    let DesktopAction::SetTextInput {
        context: Some(context),
    } = settle_shell_text_input(state)
    else {
        panic!("expected active shell text input context");
    };
    context
}

fn compose_tx(
    target: seeddesk_ui::composition::Target,
    serial: u32,
    update: seeddesk_ui::composition::Update,
) -> seeddesk_ui::composition::Transaction {
    seeddesk_ui::composition::Transaction {
        target,
        serial,
        update,
    }
}

fn preedit(text: &str, cursor_begin: i32, cursor_end: i32) -> seeddesk_ui::composition::Preedit {
    seeddesk_ui::composition::Preedit {
        text: text.into(),
        cursor_begin,
        cursor_end,
    }
}

fn local_search_fixture() -> (
    DesktopState,
    seeddesk_core::desktop_protocol::DesktopTextInput,
) {
    reset_menu_session();
    let mut state = desk_state();
    update_generation_state(&mut state, |generation| generation.menu_output = Some(0));
    let context = expect_text_input(&state);
    (state, context)
}

#[test]
fn shell_text_batches_preserve_committed_bytes_and_keep_preedit_transient() {
    use seeddesk_ui::composition::Update;
    let (state, context) = local_search_fixture();
    for text in ["ni", "你好"] {
        apply_shell_composition(
            &state,
            compose_tx(
                context.context.target,
                7,
                Update {
                    preedit: Some(preedit(text, 0, text.len() as i32)),
                    ..Default::default()
                },
            ),
        );
        assert_eq!(menu_session().query(), "");
        assert_eq!(shell_preedit().unwrap().text, text);
        assert_eq!(settle_shell_text_input(&state), DesktopAction::None);
    }
    apply_shell_composition(
        &state,
        compose_tx(
            context.context.target,
            7,
            Update {
                commit: Some("e\u{301}你好".into()),
                preedit: Some(preedit("ma", 2, 2)),
                ..Default::default()
            },
        ),
    );
    assert_eq!(menu_session().query().as_bytes(), "e\u{301}你好".as_bytes());
    let next = expect_text_input(&state);
    assert_ne!(
        next.context.target.revision,
        context.context.target.revision
    );
    assert_eq!(
        shell_preedit().unwrap().text,
        "ma",
        "the same batch's new preedit survives its committed edit"
    );
    apply_shell_composition(
        &state,
        compose_tx(next.context.target, 8, Update::default()),
    );
    assert!(
        shell_preedit().is_none(),
        "a clear-only done clears transient preedit"
    );
    assert_eq!(menu_session().query(), "e\u{301}你好");
}

#[test]
fn shell_text_batches_validate_selection_deletion_and_stale_targets_before_editing() {
    use seeddesk_ui::composition::Update;
    let (mut state, _) = local_search_fixture();
    update_menu_query(|editor| {
        *editor = Editor::with_text("a你好z".into());
        editor.place_caret(1, false);
        editor.place_caret(7, true);
    });
    let context = expect_text_input(&state);
    let transaction = |update| compose_tx(context.context.target, 5, update);
    apply_shell_composition(
        &state,
        transaction(Update {
            delete_before: 1,
            delete_after: 1,
            commit: Some("é".into()),
            preedit: Some(preedit("é", 1, 2)),
        }),
    );
    assert_eq!(
        menu_session().query(),
        "a你好z",
        "invalid preedit rejects the otherwise valid whole batch"
    );
    apply_shell_composition(
        &state,
        transaction(Update {
            delete_before: 1,
            delete_after: 1,
            commit: Some("é".into()),
            preedit: None,
        }),
    );
    assert_eq!(menu_session().query(), "é");
    settle_shell_text_input(&state);
    apply_shell_composition(
        &state,
        transaction(Update {
            commit: Some("stale".into()),
            ..Default::default()
        }),
    );
    assert_eq!(menu_session().query(), "é");
    update_generation_state(&mut state, |generation| generation.menu_output = None);
    assert_eq!(
        settle_shell_text_input(&state),
        DesktopAction::SetTextInput { context: None }
    );
    apply_shell_composition(
        &state,
        transaction(Update {
            commit: Some("closed".into()),
            ..Default::default()
        }),
    );
    assert_eq!(menu_session().query(), "é");
    assert!(shell_preedit().is_none());
}

#[test]
fn shell_text_anchor_deltas_preserve_the_edit_revision_and_pending_preedit() {
    use seeddesk_ui::composition::Update;
    let (mut state, context) = local_search_fixture();
    apply_shell_composition(
        &state,
        compose_tx(
            context.context.target,
            9,
            Update {
                preedit: Some(preedit("ni", 2, 2)),
                ..Default::default()
            },
        ),
    );
    state.outputs[0].height -= 100;
    let moved = expect_text_input(&state);
    assert_ne!(
        moved.context.cursor_rectangle,
        context.context.cursor_rectangle
    );
    assert_eq!(moved.context.target, context.context.target);
    assert_eq!(shell_preedit().unwrap().text, "ni");
    apply_shell_composition(
        &state,
        compose_tx(
            context.context.target,
            9,
            Update {
                commit: Some("你".into()),
                ..Default::default()
            },
        ),
    );
    assert_eq!(menu_session().query(), "你");
}

#[test]
fn shell_text_pointer_cancels_preedit_and_reinjection_does_not_start_local_repeat() {
    use seeddesk_ui::composition::Update;
    let (mut state, context) = local_search_fixture();
    apply_shell_composition(
        &state,
        compose_tx(
            context.context.target,
            7,
            Update {
                preedit: Some(preedit("ni", 2, 2)),
                ..Default::default()
            },
        ),
    );
    let (_, output) = open_menu_output(&state).unwrap();
    let layout = menu_layout(output).unwrap();
    press_menu_search(
        &layout,
        pt(
            f64::from(layout.search_text.x),
            f64::from(layout.search_text.y),
        ),
        PRIMARY_POINTER_BUTTON,
    );
    assert!(shell_preedit().is_none());
    settle_shell_text_input(&state);
    let next = shell_text_input_context().unwrap();
    assert!(next.context.target.revision > context.context.target.revision);
    apply_shell_composition(
        &state,
        compose_tx(
            context.context.target,
            7,
            Update {
                commit: Some("cancelled".into()),
                ..Default::default()
            },
        ),
    );
    assert_eq!(menu_session().query(), "");
    let context = next;
    set_held_key(None);
    let key = key_press(16).with_text('q').remote();
    shell_reinjected_key(&mut state, context.context.target, key, None);
    settle_shell_text_input(&state);
    shell_reinjected_key(&mut state, context.context.target, key.released(), None);
    assert_eq!(menu_session().query(), "q");
    assert!(
        held_key().is_none(),
        "engine reinjection has its own repeat schedule"
    );
    // A revoked epoch and a closed field cannot accept another old press or
    // release, and neither can leave a repeat behind.
    let current = shell_text_input_context().unwrap();
    reset_shell_composition(current.context.target);
    settle_shell_text_input(&state);
    shell_reinjected_key(&mut state, current.context.target, key, None);
    update_generation_state(&mut state, |generation| generation.menu_output = None);
    settle_shell_text_input(&state);
    shell_reinjected_key(&mut state, current.context.target, key.released(), None);
    assert_eq!(menu_session().query(), "q");
    assert!(held_key().is_none());
}

#[test]
fn shell_text_rename_cancellation_and_held_reinjection_reject_retired_epochs() {
    use seeddesk_ui::composition::Update;
    let _home = desktop_session(&[(b"notes.txt", false)]);
    let mut state = bare_desktop_state();
    begin_desktop_rename(&state, Some(b"notes.txt"));
    update_desktop_rename(|editor| editor.place_caret(0, false));
    settle_shell_text_input(&state);
    let context = shell_text_input_context().unwrap();
    apply_shell_composition(
        &state,
        compose_tx(
            context.context.target,
            4,
            Update {
                preedit: Some(preedit("ni", 2, 2)),
                ..Default::default()
            },
        ),
    );
    let field = desktop_rename_field(&state).unwrap();
    let editor = desktop_rename().unwrap().editor;
    assert_eq!(
        desktop_rename_preedit_target_for(&editor),
        Some(context.context.target)
    );
    let _ = desktop_rename_text_cursor(&editor, field);
    assert_eq!(preedit_layout_owner(), Some(context.context.target));
    place_rename_caret(field, pt(f64::from(field.text.x), f64::from(field.text.y)));
    assert_eq!(
        preedit_layout_owner(),
        None,
        "rename pointer cancellation clears its layout immediately"
    );
    settle_shell_text_input(&state);
    let next = shell_text_input_context().unwrap();
    assert_eq!(desktop_rename().unwrap().editor.caret(), 0);
    assert!(next.context.target.revision > context.context.target.revision);
    assert!(desktop_rename_preedit().is_none());
    apply_shell_composition(
        &state,
        compose_tx(
            context.context.target,
            4,
            Update {
                commit: Some("stale".into()),
                ..Default::default()
            },
        ),
    );
    assert_eq!(desktop_rename().unwrap().editor.text(), "notes.txt");
    set_held_key(None);
    let key = key_press(16).with_text('q').remote();
    shell_reinjected_key(&mut state, next.context.target, key, None);
    settle_shell_text_input(&state);
    assert_eq!(desktop_rename().unwrap().editor.text(), "qnotes.txt");
    let held = shell_text_input_context().unwrap();
    reset_shell_composition(held.context.target);
    settle_shell_text_input(&state);
    shell_reinjected_key(&mut state, held.context.target, key, None);
    end_desktop_rename(RenameEnd::Cancelled);
    settle_shell_text_input(&state);
    shell_reinjected_key(&mut state, held.context.target, key.released(), None);
    assert!(desktop_rename().is_none());
    assert!(held_key().is_none());
}

#[test]
fn shell_text_ordered_returned_keys_follow_only_successfully_applied_transitions() {
    use seeddesk_ui::composition::Update;
    let (mut state, context) = local_search_fixture();
    let key = |text| key_press(16).with_text(text).remote();
    apply_shell_transaction(
        &state,
        compose_tx(
            context.context.target,
            8,
            Update {
                commit: Some("你".into()),
                ..Default::default()
            },
        ),
        41,
    );
    settle_shell_text_input(&state);
    shell_reinjected_key(&mut state, context.context.target, key('q'), Some(41));
    shell_reinjected_key(&mut state, context.context.target, key('w'), Some(41));
    assert_eq!(menu_session().query(), "你qw");
    // An unproven old reset cannot clear the successful transition, while an
    // ordered engine reset carries the same explicit proof as returned keys.
    let before_reset = shell_text_input_context().unwrap().context.target;
    reset_shell_transaction(context.context.target, None);
    assert_eq!(
        shell_text_input_context().unwrap().context.target,
        before_reset
    );
    reset_shell_transaction(context.context.target, Some(41));
    let current = shell_text_input_context().unwrap();
    reset_shell_composition(current.context.target);
    settle_shell_text_input(&state);
    shell_reinjected_key(&mut state, context.context.target, key('x'), Some(41));
    assert_eq!(menu_session().query(), "你qw");
    let current = shell_text_input_context().unwrap();
    apply_shell_transaction(
        &state,
        compose_tx(
            current.context.target,
            9,
            Update {
                delete_before: u32::MAX,
                commit: Some("invalid".into()),
                ..Default::default()
            },
        ),
        42,
    );
    shell_reinjected_key(&mut state, current.context.target, key('r'), Some(42));
    assert_eq!(
        menu_session().query(),
        "你qwr",
        "rejected batch does not lose a key at the unchanged valid context"
    );
    update_generation_state(&mut state, |generation| generation.menu_output = None);
    settle_shell_text_input(&state);
    shell_reinjected_key(&mut state, context.context.target, key('x'), Some(41));
    assert_eq!(menu_session().query(), "你qwr");
}

#[test]
fn shell_text_ordered_commit_and_returned_enter_rename_exactly_once() {
    use seeddesk_ui::composition::Update;
    let home = desktop_session(&[(b"notes.txt", false)]);
    let mut state = bare_desktop_state();
    begin_desktop_rename(&state, Some(b"notes.txt"));
    settle_shell_text_input(&state);
    let context = shell_text_input_context().unwrap();
    apply_shell_transaction(
        &state,
        compose_tx(
            context.context.target,
            5,
            Update {
                commit: Some("会議".into()),
                ..Default::default()
            },
        ),
        52,
    );
    settle_shell_text_input(&state);
    assert_eq!(desktop_rename().unwrap().editor.text(), "会議.txt");
    let key = key_press(RETURN_EVDEV_CODE).remote();
    shell_reinjected_key(&mut state, context.context.target, key, Some(52));
    complete_desktop_mutations(&mut state);
    shell_reinjected_key(&mut state, context.context.target, key, Some(52));
    assert!(desktop_rename().is_none());
    assert!(home
        .path()
        .join(DESKTOP_DIRECTORY_NAME)
        .join("会議.txt")
        .is_file());
    assert!(!home
        .path()
        .join(DESKTOP_DIRECTORY_NAME)
        .join("notes.txt")
        .exists());
}

#[test]
fn shell_text_preedit_layout_retires_on_cancel_source_output_and_lock_changes() {
    use seeddesk_ui::composition::Update;
    let (mut state, _) = local_search_fixture();
    let compose = |state: &DesktopState| {
        let context = shell_text_input_context().unwrap();
        apply_shell_composition(
            state,
            compose_tx(
                context.context.target,
                1,
                Update {
                    preedit: Some(preedit("候補", 6, 6)),
                    ..Default::default()
                },
            ),
        );
        let editor = menu_session().editor;
        let target = menu_preedit_target_for(&editor).unwrap();
        let layout = menu_layout(shell(state.outputs[context.output])).unwrap();
        let before = preedit_layout_build_count();
        let _ = menu_text_geometry(&layout, &editor);
        assert_eq!(preedit_layout_owner(), Some(target));
        let _ = menu_text_cursor(&layout, &editor);
        let _ = menu_text_hit_test(
            &layout,
            &editor,
            pt(
                f64::from(layout.search_text.x),
                f64::from(layout.search_text.y),
            ),
        );
        assert_eq!(
            preedit_layout_build_count(),
            before + 1,
            "paint, anchor and hit test share the active layout"
        );
        target
    };
    let first = compose(&state);
    cancel_shell_composition();
    assert_eq!(
        preedit_layout_owner(),
        None,
        "physical cancellation clears immediately"
    );
    assert!(menu_preedit_target_for(&menu_session().editor).is_none());
    settle_shell_text_input(&state);
    assert!(shell_text_input_context().unwrap().context.target.revision > first.revision);

    compose(&state);
    update_menu_query(|editor| {
        editor.try_insert_str("abc").unwrap();
    });
    assert!(
        menu_preedit_target_for(&menu_session().editor).is_none(),
        "changed source has no reusable target token"
    );
    prepare_shell_composition(&state);
    assert_eq!(preedit_layout_owner(), None);
    assert!(shell_preedit().is_none());
    settle_shell_text_input(&state);

    let previous = compose(&state);
    let second = Rect {
        x: state.outputs[0].right(),
        ..state.outputs[0]
    };
    state.outputs.push(second);
    update_generation_state(&mut state, |generation| generation.menu_output = Some(1));
    prepare_shell_composition(&state);
    assert_eq!(
        preedit_layout_owner(),
        None,
        "another output starts a different field lifetime"
    );
    assert!(shell_preedit().is_none());
    settle_shell_text_input(&state);
    let moved = shell_text_input_context().unwrap();
    assert_eq!(moved.output, 1);
    assert_ne!(moved.context.target.identity, previous.identity);
    let editor = menu_session().editor;
    let cursor = menu_text_cursor(&menu_layout(shell(state.outputs[1])).unwrap(), &editor);
    assert_eq!(
        moved.context.cursor_rectangle.x,
        cursor.x - state.outputs[1].x
    );
    assert_eq!(menu_session().query(), "abc");

    compose(&state);
    let _ = lock_desktop(&mut state);
    prepare_shell_composition(&state);
    assert_eq!(preedit_layout_owner(), None);
    assert!(shell_preedit().is_none());
    assert_eq!(
        settle_shell_text_input(&state),
        DesktopAction::SetTextInput { context: None }
    );
}

#[test]
fn shell_text_contexts_are_deltas_and_lock_excludes_surrounding_text() {
    let (mut state, context) = local_search_fixture();
    assert_eq!(settle_shell_text_input(&state), DesktopAction::None);
    seeddesk_core::desktop_protocol::validate_desktop_text_input(&context, &state.outputs).unwrap();
    let _ = lock_desktop(&mut state);
    assert_eq!(
        settle_shell_text_input(&state),
        DesktopAction::SetTextInput { context: None }
    );
    assert_eq!(settle_shell_text_input(&state), DesktopAction::None);
}
