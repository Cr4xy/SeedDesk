fn printing_request() -> portal::PrintDialogRequest {
    let options = seeddesk_printing::Options {
        media: "iso_a4_210x297mm".into(),
        sides: "one-sided".into(),
        color: "monochrome".into(),
        copies: 1,
    };
    portal::PrintDialogRequest {
        parent_window: String::new(),
        title: "Fixture document".into(),
        modal: true,
        printers: vec![seeddesk_printing::Printer {
            name: "Fixture".into(),
            identity: None,
            state: "Ready".into(),
            state_presentation: None,
            accepting: true,
            media: vec![options.media.clone()],
            sides: vec![options.sides.clone(), "two-sided-long-edge".into()],
            color: vec![options.color.clone()],
            formats: vec!["application/pdf".into()],
            max_copies: 9,
            defaults: options.clone(),
        }],
        selected: 0,
        options,
        render: portal::PrintRenderOptions::default(),
        can_render: true,
    }
}
fn printing_policy(
    state: &mut DesktopState,
    call: portal::PolicyCall,
    serial: u64,
) -> DesktopAction {
    portal_service_call(
        state,
        serial,
        "trusted-browser",
        DesktopApplicationInstance::Launch { serial: 44 },
        asking_program("/usr/bin/example", 4242),
        portal::encode_policy_call(call).unwrap(),
    )
}
fn printing_begin(state: &mut DesktopState, request: portal::PrintDialogRequest) -> DesktopAction {
    printing_policy(
        state,
        portal::PolicyCall::ChoosePrint {
            request_handle: "/org/freedesktop/portal/desktop/request/1_2/print".into(),
            request: Box::new(request),
        },
        202,
    )
}
fn printing_enter(state: &mut DesktopState) -> DesktopAction {
    super::print_key(state, &key_press(RETURN_EVDEV_CODE))
}
#[test]
fn printing_dialog_requires_deliberate_consent_survives_migration_and_consumes_it_once() {
    let mut state = desk_state();
    assert_eq!(
        printing_begin(&mut state, printing_request()),
        DesktopAction::None
    );
    update_generation_state(&mut state, |g| g.portal_print.as_mut().unwrap().focus = 6);
    assert_eq!(
        printing_enter(&mut state),
        DesktopAction::None,
        "automatic controls wait half a second"
    );
    advance_print_dialog(&mut state, 500_000);
    refresh_scene(&mut state);
    assert_eq!(state.appearance.scene_plane, ScenePlane::Modal);
    assert!(state.scene.iter().any(|s| s.rgba == portal_veil_rgba()));
    assert!(state
        .capture_scene
        .iter()
        .all(|s| s.rgba != portal_veil_rgba()));
    assert!(shell_ui_inventory(&state)
        .nodes
        .iter()
        .any(|node| node.label == "Print"));
    validate_portal_state(&state, &owned_generation_state(&state), false).unwrap();
    state = migrate_state(state);
    assert!(matches!(
        portal_reply_from(printing_enter(&mut state)),
        portal::PolicyReply::PrintChosen { .. }
    ));
    assert!(owned_generation_state(&state).portal_print.is_none());
    let complete = portal::PolicyCall::CompletePrint {
        request_handle: "/org/freedesktop/portal/desktop/request/1_2/print".into(),
        parent_window: String::new(),
    };
    assert_eq!(
        portal_reply_from(printing_policy(&mut state, complete.clone(), 203)),
        portal::PolicyReply::Accepted
    );
    assert!(matches!(
        portal_reply_from(printing_policy(&mut state, complete, 204)),
        portal::PolicyReply::Refused { .. }
    ));
}

#[test]
fn printing_consent_wait_only_asks_for_wake_ups_the_broker_honours() {
    let mut state = desk_state();
    printing_begin(&mut state, printing_request());
    update_generation_state(&mut state, |g| g.portal_print.as_mut().unwrap().focus = 6);
    // Steps past MIN_DESKTOP_WAKE_MICROS because requesting a sub-floor wake remainder fails the
    // generation.
    let step = MIN_DESKTOP_WAKE_MICROS + 100;
    while owned_generation_state(&state)
        .portal_print
        .as_ref()
        .is_some_and(|dialog| dialog.wait_micros > 0)
    {
        refresh_scene(&mut state);
        let wake = state
            .wake_after_micros
            .expect("a dialog still counting its wait down asks to be woken again");
        assert!(
            (MIN_DESKTOP_WAKE_MICROS..=MAX_DESKTOP_WAKE_MICROS).contains(&wake),
            "the print dialog asked to be woken after {wake} microseconds"
        );
        assert_eq!(
            printing_enter(&mut state),
            DesktopAction::None,
            "the wait had not run out, so Return was not consent"
        );
        advance_print_dialog(&mut state, step);
    }
    // The wait really ran out under those steps rather than standing still at a
    // remainder nothing could take away.
    refresh_scene(&mut state);
    assert!(matches!(
        portal_reply_from(printing_enter(&mut state)),
        portal::PolicyReply::PrintChosen { .. }
    ));
}

#[test]
fn printing_point_inspection_consumes_its_input_without_granting_consent() {
    let mut state = desk_state();
    printing_begin(&mut state, printing_request());
    advance_print_dialog(&mut state, 500_000);
    update_generation_state(&mut state, |g| g.portal_print.as_mut().unwrap().focus = 6);
    refresh_scene(&mut state);
    let control = shell_ui_inventory(&state)
        .nodes
        .into_iter()
        .find(|node| node.label == "Print")
        .unwrap();
    let rectangle = control.region.spans[0].rectangle;
    let point = pt(
        (f64::from(rectangle.x) + f64::from(rectangle.width) / 2.0)
            / f64::from(SCENE_UNITS_PER_PIXEL),
        (f64::from(rectangle.y) + f64::from(rectangle.height) / 2.0)
            / f64::from(SCENE_UNITS_PER_PIXEL),
    );
    let (state, _) = pointer_event(state, DesktopEvent::WidgetPickRequested { picker: 301 });
    let (state, _) = pointer_event(state, DesktopEvent::PointerMotion { position: point });
    assert_eq!(state.appearance.cursor, widget_crosshair_cursor());
    let picker = owned_generation_state(&state).widget_picker.unwrap();
    assert_eq!(picker.inspection.nodes.last().unwrap().label, "Print");
    let (state, action) = pointer_event(state, pointer_down_event(PRIMARY_POINTER_BUTTON, point));
    assert_eq!(action, DesktopAction::None);
    assert!(owned_generation_state(&state).portal_print.is_some());
    let (state, action) = pointer_event(state, pointer_up_event(PRIMARY_POINTER_BUTTON, point));
    let DesktopAction::CompleteWidgetPick {
        selection: Some(selection),
        ..
    } = action
    else {
        panic!("inspection must consume the click and return the Print control");
    };
    assert_eq!(selection.window, None);
    assert_eq!(selection.inspection.application_id, "seeddesk-desktop");
    assert_eq!(
        selection.inspection.desktop_ancestors,
        selection.inspection.nodes.len()
    );
    let selected = &selection.inspection.nodes[selection.selected];
    assert_eq!(selected.label, control.label);
    assert_eq!(selected.region, control.region);
    assert_eq!(selected.sources, control.sources);
    assert!(owned_generation_state(&state)
        .portal_print_completions
        .is_empty());

    // Keyboard confirmation and cancellation also belong to the inspector,
    // even when the underlying dialog's focused control is Print.
    let (state, _) = pointer_event(state, DesktopEvent::WidgetPickRequested { picker: 302 });
    let (state, action, consumed) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    assert!(consumed);
    assert!(matches!(
        action,
        DesktopAction::CompleteWidgetPick {
            selection: Some(_),
            ..
        }
    ));
    assert!(owned_generation_state(&state).portal_print.is_some());
    let (state, _) = pointer_event(state, DesktopEvent::WidgetPickRequested { picker: 303 });
    let (state, action, _) = press_key(state, MOD_NONE, ESCAPE_EVDEV_CODE);
    assert!(matches!(
        action,
        DesktopAction::CompleteWidgetPick {
            selection: None,
            ..
        }
    ));
    assert!(owned_generation_state(&state).portal_print.is_some());

    let (locked, _) = pointer_event(
        state.clone(),
        DesktopEvent::WidgetPickRequested { picker: 304 },
    );
    let (locked, _, consumed) = press_key(locked, MOD_SUPER, LOCK_EVDEV_CODE);
    assert!(consumed);
    assert!(owned_generation_state(&locked).locked());
    assert!(owned_generation_state(&locked).portal_print.is_none());
    assert!(owned_generation_state(&locked).widget_picker.is_none());

    // Uncovered again, the dialog settles before it takes a press.
    settle_portal_question_for_test(&state);
    let (state, action) = pointer_event(state, pointer_down_event(PRIMARY_POINTER_BUTTON, point));
    assert!(matches!(
        portal_reply_from(action),
        portal::PolicyReply::PrintChosen { .. }
    ));
    assert!(owned_generation_state(&state).portal_print.is_none());
    assert_eq!(
        owned_generation_state(&state)
            .portal_print_completions
            .len(),
        1
    );
}

#[test]
fn printing_abandoned_preparation_releases_its_bounded_consent_marker() {
    let mut state = desk_state();
    printing_begin(&mut state, printing_request());
    advance_print_dialog(&mut state, 500_000);
    update_generation_state(&mut state, |g| g.portal_print.as_mut().unwrap().focus = 6);
    printing_enter(&mut state);
    assert_eq!(
        owned_generation_state(&state)
            .portal_print_completions
            .len(),
        1
    );
    advance_print_dialog(&mut state, 120_000_000);
    assert!(owned_generation_state(&state)
        .portal_print_completions
        .is_empty());
}
#[test]
fn printing_parent_ownership_hidden_overlay_lock_and_disconnect_are_enforced() {
    let mut state = desk_state();
    let mut request = printing_request();
    request.parent_window = "wayland:print-parent".into();
    assert!(matches!(
        portal_reply_from(printing_begin(&mut state, request.clone())),
        portal::PolicyReply::Refused { .. }
    ));
    state.windows[0].application_id = Some("trusted-browser".into());
    state.windows[0].application_instance = Some(DesktopApplicationInstance::Launch { serial: 44 });
    state.windows[0].external_parent_handles = vec![request.parent_window.clone()];
    let parent = state.windows[0].id;
    assert_eq!(printing_begin(&mut state, request), DesktopAction::None);
    state
        .windows
        .iter_mut()
        .find(|w| w.id == parent)
        .unwrap()
        .presentation
        .shown = false;
    assert!(!print_claims_keyboard(&state));
    assert!(!print_claims_pointer(&state));
    assert_eq!(portal_window_overlay(&state).unwrap().parent, parent);
    let mut invalid = owned_generation_state(&state);
    invalid.portal_print.as_mut().unwrap().request.selected = 99;
    assert!(
        validate_portal_state(&state, &invalid, false).is_err(),
        "invalid reload state is rejected before drawing"
    );
    portal_service_request_closed(&mut state, 202);
    assert!(owned_generation_state(&state).portal_print.is_none());
    printing_begin(&mut state, printing_request());
    lock_desktop(&mut state);
    assert!(owned_generation_state(&state).portal_print.is_none());
    assert!(owned_generation_state(&state)
        .portal_print_completions
        .is_empty());
    assert!(matches!(
        portal_reply_from(printing_begin(&mut state, printing_request())),
        portal::PolicyReply::Refused {
            reason: portal::Refusal::Locked
        }
    ));
}

fn printing_scope(state: &DesktopState) -> WidgetInventoryNode {
    let payload = shell_ui_inventory(state);
    validate_widget_inventory_payload(&payload).unwrap();
    payload
        .nodes
        .into_iter()
        .find(|node| node.role == "output")
        .unwrap()
}

fn printing_modal(
    state: &DesktopState,
) -> Option<seeddesk_core::widget_inspection::WidgetModalState> {
    let scope = printing_scope(state);
    assert!(scope
        .control_id
        .as_deref()
        .is_some_and(|id| id.starts_with("output:")));
    let Some(WidgetValue::Scope {
        complete: true,
        modal,
        work: None,
    }) = scope.value
    else {
        panic!("the actual output modal state is known");
    };
    modal
}

fn printing_dialog_node(state: &DesktopState, identity: &str) -> WidgetInventoryNode {
    shell_ui_inventory(state)
        .nodes
        .into_iter()
        .find(|node| node.control_id.as_deref() == Some(identity))
        .unwrap()
}

#[test]
fn printing_inventory_owns_dialog_creation_and_the_actual_painted_document() {
    set_tray_menu(None);
    let mut state = desk_state();
    assert_eq!(printing_modal(&state), None);
    printing_begin(&mut state, printing_request());
    advance_print_dialog(&mut state, 500_000);
    refresh_scene(&mut state);
    let original = printing_modal(&state).unwrap();
    let retained = owned_generation_state(&state).portal_print.unwrap();
    assert_eq!(original.identity, retained.identity.as_str());
    assert_eq!(original.title, "Print document");
    let inventory = shell_ui_inventory(&state);
    let dialog = inventory
        .nodes
        .iter()
        .position(|node| node.control_id.as_deref() == Some(original.identity.as_str()))
        .unwrap();
    let receiver = &inventory.nodes[dialog];
    assert_eq!(receiver.role, "dialog");
    assert!(receiver.interaction.interactive && receiver.interaction.enabled);
    assert_eq!(receiver.interaction.focused, Some(true));
    assert!(!receiver.interaction.supports_press);
    let document = inventory
        .nodes
        .iter()
        .find(|node| node.parent == Some(dialog) && node.label == "Document: Fixture document")
        .unwrap();
    let rectangle = document.region.spans[0].rectangle;
    state.pointer = pt(
        (f64::from(rectangle.x) + f64::from(rectangle.width) / 2.0)
            / f64::from(SCENE_UNITS_PER_PIXEL),
        (f64::from(rectangle.y) + f64::from(rectangle.height) / 2.0)
            / f64::from(SCENE_UNITS_PER_PIXEL),
    );
    let point = pointer_widget_context(&state).0;
    let exact = point.nodes.last().unwrap();
    assert_eq!(exact.label, document.label);
    assert_eq!(exact.region, document.region);
    assert_eq!(exact.sources, document.sources);

    state = migrate_state(state);
    assert_eq!(printing_modal(&state), Some(original.clone()));
    let (inspecting, _) = pointer_event(state, DesktopEvent::WidgetPickRequested { picker: 991 });
    assert!(owned_generation_state(&inspecting).widget_picker.is_some());
    assert_eq!(printing_modal(&inspecting), Some(original.clone()));
    let receiver = printing_dialog_node(&inspecting, &original.identity);
    assert!(!receiver.interaction.interactive && !receiver.interaction.enabled);
    assert_eq!(receiver.interaction.focused, Some(false));
    assert!(!receiver.interaction.supports_press);
    let (state, action, _) = press_key(inspecting, MOD_NONE, ESCAPE_EVDEV_CODE);
    assert!(matches!(action, DesktopAction::CompleteWidgetPick { .. }));
    // The Escape held through the dialog's arrival stays fenced until let go.
    let (state, _, _) = key_event(state, key_press(ESCAPE_EVDEV_CODE).released());
    assert_eq!(owned_generation_state(&state).portal_print, Some(retained));
    let receiver = printing_dialog_node(&state, &original.identity);
    assert_eq!(receiver.interaction.focused, Some(true));
    // Uncovered again, the dialog settles before it takes a key.
    settle_portal_question_for_test(&state);
    let (state, action, _) = press_key(state, MOD_NONE, ESCAPE_EVDEV_CODE);
    assert!(matches!(
        portal_reply_from(action),
        portal::PolicyReply::Refused {
            reason: portal::Refusal::Cancelled,
        }
    ));
    assert_eq!(printing_modal(&state), None);
}

#[test]
fn printing_new_dialog_cannot_reuse_identity_even_when_private_bus_paths_and_titles_repeat() {
    set_tray_menu(None);
    let mut state = desk_state();
    printing_begin(&mut state, printing_request());
    let first = printing_modal(&state).unwrap();
    portal_service_request_closed(&mut state, 202);
    assert_eq!(printing_modal(&state), None);
    let call = portal::PolicyCall::ChoosePrint {
        request_handle: "/org/freedesktop/portal/desktop/request/1_2/print".into(),
        request: Box::new(printing_request()),
    };
    let action = portal_service_call(
        &mut state,
        202,
        "trusted-browser",
        DesktopApplicationInstance::Launch { serial: 45 },
        asking_program("/usr/bin/example", 4243),
        portal::encode_policy_call(call).unwrap(),
    );
    assert_eq!(action, DesktopAction::None);
    let second = printing_modal(&state).unwrap();
    assert_ne!(first.identity, second.identity);
    assert_eq!(first.title, second.title);
    let current = owned_generation_state(&state).portal_print.unwrap();
    let mut bad = serde_json::to_value(current).unwrap();
    bad["identity"] = serde_json::json!("");
    assert!(serde_json::from_value::<PrintDialog>(bad).is_err());
}

#[test]
fn printing_hidden_or_superseded_dialog_is_unknown_until_actual_scope_retirement() {
    set_tray_menu(None);
    let mut state = desk_state();
    let mut request = printing_request();
    request.parent_window = "wayland:print-parent".into();
    state.windows[0].application_id = Some("trusted-browser".into());
    state.windows[0].application_instance = Some(DesktopApplicationInstance::Launch { serial: 44 });
    state.windows[0].external_parent_handles = vec![request.parent_window.clone()];
    let parent = state.windows[0].id;
    printing_begin(&mut state, request);
    let original = printing_modal(&state).unwrap();
    // Opening the dialog raises its parent and changes the stack order.
    // Every subsequent operation follows the retained canonical identity.
    assert_eq!(
        owned_generation_state(&state)
            .portal_print
            .unwrap()
            .parent_window,
        Some(parent)
    );
    take_window_off_the_screen(&mut state, parent);
    assert_eq!(
        InteractionRoute::of(&state).keyboard(),
        InteractionOwner::Shell
    );
    let (mut state, _, _) = press_key(state, MOD_NONE, ESCAPE_EVDEV_CODE);
    let hidden_parent = state
        .windows
        .iter()
        .find(|window| window.id == parent)
        .unwrap();
    assert!(!hidden_parent.presentation.shown);
    let retained = owned_generation_state(&state).portal_print.unwrap();
    assert_eq!(retained.parent_window, Some(parent));
    assert_eq!(retained.identity.as_str(), original.identity);
    let unknown = Some(WidgetValue::Scope {
        complete: false,
        modal: None,
        work: None,
    });
    assert_eq!(printing_scope(&state).value, unknown);
    portal_service_request_closed(&mut state, 202);
    assert_eq!(printing_modal(&state), None);
    printing_begin(&mut state, printing_request());
    lock_desktop(&mut state);
    assert!(owned_generation_state(&state).locked());
    assert_eq!(printing_scope(&state).value, unknown);
}

fn unique_print_identities(state: &DesktopState) {
    let inventory = shell_ui_inventory(state);
    let mut seen: std::collections::BTreeMap<
        &str,
        &seeddesk_core::widget_inspection::WidgetInventoryNode,
    > = std::collections::BTreeMap::new();
    for node in &inventory.nodes {
        if let Some(id) = node.control_id.as_deref() {
            if let Some(previous) = seen.insert(id, node) {
                panic!("control {id} is carried twice:\n{previous:#?}\n{node:#?}");
            }
        }
    }
    validate_widget_inventory_payload(&inventory).unwrap();
}

#[test]
fn print_dialog_inventory_carries_one_identity_per_control() {
    let mut state = desk_state();
    assert_eq!(
        printing_begin(&mut state, printing_request()),
        DesktopAction::None
    );
    refresh_scene(&mut state);
    unique_print_identities(&state);
}

#[test]
fn print_dialog_over_its_asking_window_is_one_dialog() {
    // The acceptance guest's terminal covers the centred dialog entirely.
    let mut state = desk_state();
    for window in &mut state.windows {
        window.rectangle = rect(100, 100, 1700, 900);
    }
    assert_eq!(
        printing_begin(&mut state, printing_request()),
        DesktopAction::None
    );
    refresh_scene(&mut state);
    unique_print_identities(&state);
}

#[test]
fn print_dialog_beside_a_second_display_is_one_dialog() {
    let mut state = desk_state();
    state.outputs.push(rect(1920, 0, 1280, 720));
    rehome_displays(&mut state);
    assert_eq!(
        printing_begin(&mut state, printing_request()),
        DesktopAction::None
    );
    refresh_scene(&mut state);
    unique_print_identities(&state);
    // The dialog stands on the first display; the second is veiled by it.
    let inventory = shell_ui_inventory(&state);
    let dialogs: Vec<_> = inventory
        .nodes
        .iter()
        .filter(|node| node.role == "dialog" && node.label == "Print document")
        .collect();
    assert_eq!(dialogs.len(), 1);
    let owner = dialogs[0].parent.unwrap();
    assert_eq!(inventory.nodes[owner].role, "output");
    let veils: Vec<_> = inventory
        .nodes
        .iter()
        .filter(|node| node.role == "overlay" && node.label == "Print document")
        .collect();
    assert_eq!(veils.len(), 1);
    assert!(veils[0].control_id.is_none());
    let veiled = veils[0].parent.unwrap();
    assert_eq!(inventory.nodes[veiled].role, "output");
    assert_ne!(veiled, owner);
}

#[test]
fn compressed_print_dialog_keeps_footer_actions_separate_from_scrolling_settings() {
    for height in [300, 360, 480, 720] {
        let mut state = desk_state();
        state.outputs[0] = rect(0, 0, 640, height);
        printing_begin(&mut state, printing_request());
        advance_print_dialog(&mut state, 500_000);
        settle_portal_question_for_test(&state);
        let p = generation_state(&state).portal_print.clone().unwrap();
        let (_, panel) = print_panel(&state, &p).unwrap();
        let layout = PrintLayout::new(panel, p.scroll);
        for (i, visible) in layout.visible_controls() {
            if i < 5 {
                assert!(rectangle_intersection(visible, layout.controls[5]).is_none());
                assert!(rectangle_intersection(visible, layout.controls[6]).is_none());
                assert!(visible.bottom() <= panel.bottom() - 100);
            }
        }
        refresh_scene(&mut state);
        let inventory = shell_ui_inventory(&state);
        assert!(inventory.nodes.iter().any(|node| node.label == "Print"));
        assert!(inventory.nodes.iter().any(|node| node.label == "Cancel"));
        for index in [5, 6] {
            let mut pressed = state.clone();
            pressed.pointer = centre_of(layout.controls[index]);
            assert_eq!(print_pointer_cursor(&pressed), PointerCursor::Pointer);
            let nodes = print_widget_nodes(&pressed).unwrap();
            assert_eq!(
                nodes.last().unwrap().label,
                if index == 5 { "Cancel" } else { "Print" }
            );
            assert!(print_control_id(&pressed, nodes.last().unwrap())
                .unwrap()
                .ends_with(&format!("control:{index}")));
            let action = print_button(
                &mut pressed,
                PRIMARY_POINTER_BUTTON,
                DesktopPointerButtonState::Pressed,
            )
            .unwrap();
            match (index, portal_reply_from(action)) {
                (5, portal::PolicyReply::Refused { .. }) => {}
                (6, portal::PolicyReply::PrintChosen { options, .. }) => {
                    assert_eq!(options.copies, 1)
                }
                (_, reply) => panic!("footer routed to a setting: {reply:?}"),
            }
        }
        for _ in 0..4 {
            state = press_key(state, MOD_NONE, TAB_EVDEV_CODE).0;
        }
        let p = generation_state(&state).portal_print.clone().unwrap();
        assert_eq!(p.focus, 4);
        let scrolled = PrintLayout::new(panel, p.scroll);
        let copies = scrolled
            .visible_controls()
            .into_iter()
            .find(|(i, _)| *i == 4)
            .unwrap()
            .1;
        assert_eq!(
            copies, scrolled.controls[4],
            "keyboard focus reveals the whole setting"
        );
        assert_eq!(scrolled.controls[5], layout.controls[5]);
        assert_eq!(scrolled.controls[6], layout.controls[6]);
        assert_eq!(
            generation_state(&migrate_state(state.clone()))
                .portal_print
                .as_ref()
                .unwrap()
                .scroll,
            p.scroll
        );
        state.pointer = centre_of(scrolled.settings);
        assert!(scroll_print_dialog(&mut state, -1.0));
        assert!(
            generation_state(&state)
                .portal_print
                .as_ref()
                .unwrap()
                .scroll
                <= p.scroll
        );
    }
}

#[test]
fn print_layout_controls_preserve_human_ranges_through_confirmation_and_reload() {
    PRINT_MESSAGES.validate().unwrap();
    let mut state = desk_state();
    let mut request = printing_request();
    request.render.pages = seeddesk_printing::PageSelection::parse("2-4").unwrap();
    printing_begin(&mut state, request);
    advance_print_dialog(&mut state, 500_000);
    update_generation_state(&mut state, |g| {
        let p = g.portal_print.as_mut().unwrap();
        p.focus = 7;
    });
    printing_enter(&mut state);
    assert!(
        generation_state(&state)
            .portal_print
            .as_ref()
            .unwrap()
            .request
            .render
            .landscape
    );
    update_generation_state(&mut state, |g| {
        let p = g.portal_print.as_mut().unwrap();
        p.focus = 8;
        p.page_ranges = "6-8,1,3-6".into();
        p.range_cursor = p.page_ranges.len();
        p.range_anchor = p.range_cursor;
    });
    state = migrate_state(state);
    assert_eq!(
        generation_state(&state)
            .portal_print
            .as_ref()
            .unwrap()
            .page_ranges,
        "6-8,1,3-6"
    );
    assert_eq!(
        printing_enter(&mut state),
        DesktopAction::None,
        "Enter commits a field before approving the job"
    );
    let p = generation_state(&state).portal_print.clone().unwrap();
    assert_eq!(p.focus, 6);
    assert_eq!(p.page_ranges, "1,3-8");
    let portal::PolicyReply::PrintChosen { render, .. } =
        portal_reply_from(printing_enter(&mut state))
    else {
        panic!("explicit second Enter approves");
    };
    assert!(render.landscape);
    assert_eq!(render.portal_ranges(), "0,2-7");
}

#[test]
fn invalid_print_ranges_block_approval_and_direct_pdf_layout_stays_disabled() {
    let mut state = desk_state();
    printing_begin(&mut state, printing_request());
    advance_print_dialog(&mut state, 500_000);
    update_generation_state(&mut state, |g| {
        let p = g.portal_print.as_mut().unwrap();
        p.focus = 6;
        p.page_ranges = "0-2".into();
        p.range_cursor = 3;
        p.range_anchor = 3;
    });
    assert_eq!(printing_enter(&mut state), DesktopAction::None);
    assert!(generation_state(&state).portal_print.is_some());
    close_print_dialog(&mut state, portal::Refusal::Cancelled);
    let mut request = printing_request();
    request.can_render = false;
    assert!(valid_print_request(&request));
    request.render.landscape = true;
    assert!(
        !valid_print_request(&request),
        "direct PDF cannot ask the generation for a transform it cannot apply"
    );
    request.render.landscape = false;
    printing_begin(&mut state, request);
    advance_print_dialog(&mut state, 500_000);
    update_generation_state(&mut state, |g| g.portal_print.as_mut().unwrap().focus = 7);
    assert_eq!(printing_enter(&mut state), DesktopAction::None);
    assert!(
        !generation_state(&state)
            .portal_print
            .as_ref()
            .unwrap()
            .request
            .render
            .landscape
    );
    refresh_scene(&mut state);
    let p = generation_state(&state).portal_print.clone().unwrap();
    let (_, panel) = print_panel(&state, &p).unwrap();
    for i in [7, 8] {
        let layout = PrintLayout::new(panel, 286);
        state.pointer = centre_of(layout.controls[i]);
        update_generation_state(&mut state, |g| {
            g.portal_print.as_mut().unwrap().scroll = layout.scroll
        });
        assert_eq!(print_pointer_cursor(&state), PointerCursor::NotAllowed);
    }
}

#[test]
fn print_range_paste_follows_its_exact_editor_revision_and_never_a_successor_dialog() {
    let mut state = desk_state();
    printing_begin(&mut state, printing_request());
    advance_print_dialog(&mut state, 500_000);
    update_generation_state(&mut state, |g| g.portal_print.as_mut().unwrap().focus = 8);
    let key = key_press(47).mods(MOD_CTRL);
    let (request, _) = expect_read_clipboard(&super::print_key(&mut state, &key));
    super::print_key(&mut state, &key_press(3).with_text('2'));
    assert!(accept_print_range_paste(
        &mut state,
        request,
        Some(&ClipboardText {
            mime_type: "text/plain".into(),
            text: "5-7".into()
        })
    ));
    assert_eq!(
        generation_state(&state)
            .portal_print
            .as_ref()
            .unwrap()
            .page_ranges,
        "2"
    );
    let (request, _) = expect_read_clipboard(&super::print_key(&mut state, &key));
    close_print_dialog(&mut state, portal::Refusal::Cancelled);
    printing_begin(&mut state, printing_request());
    assert!(accept_print_range_paste(
        &mut state,
        request,
        Some(&ClipboardText {
            mime_type: "text/plain".into(),
            text: "5-7".into()
        })
    ));
    assert!(generation_state(&state)
        .portal_print
        .as_ref()
        .unwrap()
        .page_ranges
        .is_empty());
}
