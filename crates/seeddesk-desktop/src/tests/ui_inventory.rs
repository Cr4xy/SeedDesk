#[test]
fn visible_warning_inventory_preserves_text_and_scrolls_without_glyph_truncation() {
    let warnings = (0..40)
        .map(|index| warnings::for_test(
            &format!("warning-{index}"),
            &format!("Upgradeable component {index}: {}", "descriptive package ".repeat(8)),
            &format!("1.{index} installed; 2.{index} available; held by package configuration; package lists checked within the last hour"),
        ))
        .collect::<Vec<_>>();
    let _held = hold_snapshot(warnings.clone());
    let mut state = desk_state();
    for first in [0, 10, 30] {
        update_generation_state(&mut state, |generation| {
            generation.warning_window = Some(WarningWindow { output: 0, first });
        });
        refresh_scene(&mut state);
        let (_, layout) = open_warning_window(&state).unwrap();
        let inventory = shell_ui_inventory(&state);
        validate_widget_inventory_payload(&inventory).unwrap();
        assert!(
            inventory.nodes_complete,
            "warning text cannot exhaust the point-probe budget"
        );
        let rows = inventory
            .nodes
            .iter()
            .filter(|node| node.role == "warning")
            .collect::<Vec<_>>();
        assert_eq!(rows.len(), layout.rows.len());
        for row in &layout.rows {
            let node = rows
                .iter()
                .find(|node| node.region == WidgetRegion::logical(row.rectangle))
                .unwrap();
            let warning = &warnings[row.warning];
            assert_eq!(
                node.control_id.as_deref(),
                Some(format!("warning-{}", warning.identity().as_str()).as_str())
            );
            assert_eq!(
                node.value,
                Some(WidgetValue::text(
                    &format!("{}\n{}", warning.title, warning.detail),
                    None
                ))
            );
        }
        let title = inventory
            .nodes
            .iter()
            .find(|node| node.label == "Warnings title")
            .unwrap();
        assert_eq!(title.value, Some(WidgetValue::text("Warnings (40)", None)));
    }
}

#[test]
fn warning_text_requires_the_current_visible_row_source_label_and_geometry() {
    let _held = hold_warnings(3);
    let mut state = desk_state();
    update_generation_state(&mut state, |generation| {
        generation.warning_window = Some(WarningWindow {
            output: 0,
            first: 0,
        });
    });
    refresh_scene(&mut state);
    let inventory = shell_ui_inventory(&state);
    let row = inventory
        .nodes
        .iter()
        .find(|node| node.role == "warning")
        .unwrap();
    let mut node = widget_node(
        &row.label,
        &row.role,
        false,
        open_warning_window(&state).unwrap().1.rows[0].rectangle,
        row.sources.clone(),
    );
    node.region.clone_from(&row.region);
    assert!(warning_text_value(&state, &node).is_some());
    node.label.push_str(" foreign");
    assert!(warning_text_value(&state, &node).is_none());
    node.label.clone_from(&row.label);
    node.sources.clear();
    assert!(warning_text_value(&state, &node).is_none());
    node.sources.clone_from(&row.sources);
    node.region = WidgetRegion::logical(state.outputs[0]);
    assert!(warning_text_value(&state, &node).is_none());
    update_generation_state(&mut state, |generation| generation.warning_window = None);
    refresh_scene(&mut state);
    assert!(shell_ui_inventory(&state)
        .nodes
        .iter()
        .all(|node| node.role != "warning" && node.label != "Warnings title"));
}

#[test]
fn shell_inventory_is_bounded_and_declares_complete_evidence() {
    let layouts = [
        vec![rect(0, 0, 1280, 720)],
        vec![rect(0, 0, 1280, 800), rect(1280, 0, 1280, 800)],
    ];
    for outputs in layouts {
        for notification_count in [0, 2] {
            let mut state = screen_state(Point { x: 10.0, y: 10.0 }, &outputs);
            for id in 1..=notification_count {
                add_notification(
                    &mut state,
                    published_notification(id, "Removable device connected", &[("open", "Open")]),
                    true,
                );
            }
            refresh_scene(&mut state);
            let inventory = shell_ui_inventory(&state);
            assert!(inventory.nodes.len() <= MAX_WIDGET_INVENTORY_NODES);
            assert_eq!(inventory.nodes_complete, inventory.nodes_total.is_some());
            assert!(inventory.nodes_complete,
            "the initial shell must permit a complete negative menu observation: outputs={outputs:?}, notifications={notification_count}, scene={}, rasters={}, background={}, background_rasters={}, nodes={}",
            state.scene.len(), state.scene_rasters.len(), state.background.len(), state.background_rasters.len(), inventory.nodes.len());
            assert!(inventory.nodes.iter().any(|node| node.role == "output"));
            assert!(
                inventory.nodes.iter().any(|node| node.role == "background"),
                "the complete empty shell includes its point-provider background fallback"
            );
            for (index, node) in inventory.nodes.iter().enumerate() {
                assert!(node.parent.is_none_or(|parent| parent < index));
            }
            for popup in notification_popup_layouts(&state) {
                for target in std::iter::once(popup.card.close).chain(popup.card.actions) {
                    assert!(
                        inventory
                            .nodes
                            .iter()
                            .any(|node| node.region == WidgetRegion::logical(target)
                                && node.sources.contains(&NOTIFICATION_POPUP_DRAW.source())),
                        "every real popup target must survive the finite partition"
                    );
                }
            }
            if notification_count > 0 {
                let mut decoration = state.scene[0].clone();
                decoration.pointer_opaque = false;
                decoration.rectangle.width = 1;
                decoration.rectangle.height = 1;
                for x in 0..5000 {
                    decoration.rectangle.x = x * 3;
                    decoration.rectangle.y = 600 * SCENE_UNITS_PER_PIXEL;
                    state.scene.push(decoration.clone());
                }
                assert!(
                    !shell_ui_inventory(&state).nodes_complete,
                    "paint outside the popup panels must retain genuine truncation"
                );
                update_generation_state(&mut state, |generation| generation.menu_output = Some(0));
                assert!(
                    notification_inventory_panels(&state).is_empty(),
                    "a higher menu must keep its own discovery"
                );
            }
        }
    }
    // Reported camera activity adds an indicator on both outputs. Its art
    // must not make an otherwise ordinary shell unknown.
    let camera = crate::camera::stand_in(one_running_camera());
    reset_camera_awareness();
    refresh_camera_awareness();
    let mut state = screen_state(
        Point { x: 10.0, y: 10.0 },
        &[rect(0, 0, 1280, 800), rect(1280, 0, 1280, 800)],
    );
    refresh_scene(&mut state);
    let rows = camera_awareness_layout(&state).indicators;
    assert_eq!(rows.len(), 2);
    let mut decoration = state.scene[0].clone();
    decoration.pointer_opaque = false;
    decoration.rectangle.width = 1;
    decoration.rectangle.height = 1;
    for row in &rows {
        for x in 0..5000 {
            decoration.rectangle.x = row.rectangle.x * SCENE_UNITS_PER_PIXEL + x * 3;
            decoration.rectangle.y = (row.rectangle.y + 2) * SCENE_UNITS_PER_PIXEL;
            state.scene.push(decoration.clone());
        }
    }
    let inventory = shell_ui_inventory(&state);
    validate_widget_inventory_payload(&inventory).unwrap();
    assert!(
        inventory.nodes_complete,
        "camera indicator glyphs have finite hit regions"
    );
    for row in rows {
        assert!(inventory
            .nodes
            .iter()
            .any(|node| node.label == "Camera details"
                && node.region == WidgetRegion::logical(row.rectangle)
                && node.interaction.supports_press));
    }
    for x in 0..5000 {
        decoration.rectangle.x = x * 3;
        decoration.rectangle.y = 100 * SCENE_UNITS_PER_PIXEL;
        state.scene.push(decoration.clone());
    }
    assert!(
        !shell_ui_inventory(&state).nodes_complete,
        "unrelated discovery outside camera plates retains its bound"
    );
    drop(camera);
    reset_camera_awareness();
}

#[test]
fn switcher_inventory_identifies_same_title_windows_and_rejects_retired_slots() {
    let mut state = desk_state();
    state.windows.retain(|window| window.mapped);
    assert_eq!(state.windows.len(), 2);
    for window in &mut state.windows {
        window.title = "File Explorer".to_owned();
    }
    let mut state = tab(state, alt());
    refresh_scene(&mut state);

    let identities = |state: &DesktopState| {
        let switcher = switcher_state(state).unwrap();
        let view = switcher_view(state, &switcher).unwrap();
        let layout = switcher_layout(view.shell, view.slots.len(), view.index, view.first).unwrap();
        let inventory = shell_ui_inventory(state);
        validate_widget_inventory_payload(&inventory).unwrap();
        assert!(inventory.nodes_complete);
        layout
            .rows
            .iter()
            .zip(view.slots.iter().skip(layout.first))
            .map(|(row, slot)| {
                let node = inventory
                    .nodes
                    .iter()
                    .find(|node| {
                        node.role == "list_item"
                            && node.sources.contains(&SWITCHER_DRAW.source())
                            && node.region == WidgetRegion::logical(row.row)
                    })
                    .unwrap();
                assert_eq!(
                    node.control_id,
                    Some(format!("switcher-window-{}", slot.window))
                );
                (slot.window, node.control_id.clone().unwrap())
            })
            .collect::<Vec<_>>()
    };
    let before = identities(&state);
    assert_ne!(
        before[0].1, before[1].1,
        "equal titles must not merge window authority"
    );

    let mut reordered = release_alt(state.clone());
    for window in &mut reordered.windows {
        window.title = "Renamed Explorer".to_owned();
    }
    reordered = tab(reordered, alt());
    refresh_scene(&mut reordered);
    let after = identities(&reordered);
    assert_ne!(
        before[0].0, after[0].0,
        "the focus handoff must reorder the displayed slots"
    );
    assert_eq!(
        before.iter().cloned().collect::<BTreeMap<_, _>>(),
        after.into_iter().collect::<BTreeMap<_, _>>()
    );

    let row = shown_switcher(&state).rows[0].row;
    state = drag_event(
        state,
        DesktopEvent::PointerMotion {
            position: centre_of(row),
        },
    );
    let retired = before[0].0;
    state.windows.retain(|window| window.id != retired);
    if state.focused_window == Some(retired) {
        state.focused_window = None;
    }
    state.windows.push(window_at(4, TERMINAL_APPLICATION_ID));
    state = migrate_state(state);
    refresh_scene(&mut state);
    let inspection = shell_hierarchy_at(&state, centre_of(row));
    let held = inspection.nodes.last().unwrap();
    assert_eq!(held.role, "list_item");
    assert!(!held.interactive);
    assert!(switcher_window_control_id(&state, held).is_none());
    let inventory = shell_ui_inventory(&state);
    validate_widget_inventory_payload(&inventory).unwrap();
    assert!(inventory
        .nodes
        .iter()
        .all(|node| node.control_id.as_deref()
            != Some(format!("switcher-window-{retired}").as_str())));
}

#[test]
fn in_flight_inventory_state_is_bounded_and_survives_generation_migration() {
    let outputs = [rect(0, 0, 1280, 720)];
    let mut state = screen_state(Point { x: 10.0, y: 10.0 }, &outputs);
    let pending = PendingUiInventory {
        request: 9,
        sources_total: 2,
        sources_complete: true,
        remaining_micros: 1_000_000,
        windows: vec![PendingUiInventoryWindow {
            window: 7,
            query: Some(11),
            reply: Some(WidgetInventoryProviderReply::Unsupported),
        }],
    };
    update_generation_state(&mut state, |generation| {
        generation.ui_inventory = Some(pending.clone());
    });
    validate_private_state(&state).unwrap();

    let migrated = migrate_state(state);
    assert_eq!(
        owned_generation_state(&migrated).ui_inventory,
        Some(pending)
    );

    let mut invalid = migrated;
    update_generation_state(&mut invalid, |generation| {
        let pending = generation.ui_inventory.as_mut().unwrap();
        pending.windows[0].query = None;
    });
    assert!(validate_private_state(&invalid).is_err());
}

#[test]
fn individually_bounded_provider_replies_stay_bounded_in_combined_generation_state() {
    let outputs = [rect(0, 0, 1280, 720)];
    let mut state = screen_state(Point { x: 10.0, y: 10.0 }, &outputs);
    refresh_scene(&mut state);
    let node = shell_ui_inventory(&state).nodes[0].clone();
    let windows = (1..=5)
        .map(|window| PendingUiInventoryWindow {
            window,
            query: Some(u32::try_from(window).unwrap()),
            reply: Some(WidgetInventoryProviderReply::Provided {
                inventory: WidgetInventoryPayload {
                    authentication: None,
                    build_id: build_id().to_owned(),
                    nodes_total: Some(MAX_WIDGET_INVENTORY_NODES),
                    nodes_complete: true,
                    nodes: vec![node.clone(); MAX_WIDGET_INVENTORY_NODES],
                },
            }),
        })
        .collect();
    let mut pending = PendingUiInventory {
        request: 1,
        sources_total: 6,
        sources_complete: true,
        remaining_micros: 1_000_000,
        windows,
    };
    bound_pending_ui_inventory(&mut pending);
    let carried = pending
        .windows
        .iter()
        .filter_map(|window| match window.reply.as_ref()? {
            WidgetInventoryProviderReply::Provided { inventory } => Some(inventory),
            WidgetInventoryProviderReply::Unsupported
            | WidgetInventoryProviderReply::Unavailable => None,
        })
        .collect::<Vec<_>>();
    assert!(
        carried
            .iter()
            .map(|inventory| inventory.nodes.len())
            .sum::<usize>()
            <= MAX_UI_INVENTORY_NODES
    );
    assert!(
        carried.iter().any(|inventory| !inventory.nodes_complete),
        "the fifth maximum-size provider cannot remain silently complete"
    );
    assert!(serde_json::to_vec(&pending).unwrap().len() <= MAX_WIDGET_INSPECTION_BYTES);
}

#[test]
fn crowded_scene_inventory_keeps_display_controls_and_reports_truncation() {
    let mut state = open_settings_panel(two_desk_state());
    refresh_scene(&mut state);
    let mut decoration = state.scene[0].clone();
    decoration.pointer_opaque = false;
    decoration.rectangle.width = 1;
    decoration.rectangle.height = 1;
    for x in 0..5000 {
        decoration.rectangle.x = x * 3;
        decoration.rectangle.y = 1;
        state.scene.push(decoration.clone());
    }
    let inventory = shell_ui_inventory(&state);
    assert!(!inventory.nodes_complete);
    assert_eq!(inventory.nodes_total, None);
    assert!(inventory.nodes.len() <= MAX_WIDGET_INVENTORY_NODES);
    for label in [
        "Resolution",
        "Orientation",
        "Previous: Resolution",
        "Next: Orientation",
        "Apply",
        "Close",
    ] {
        assert!(
            inventory.nodes.iter().any(|node| node.label == label),
            "missing {label}"
        );
    }

    // The closed modal partition keeps the same bound: many overlapping
    // outputs can still require too many distinct point-provider cells.
    let mut modal = display_trial_state();
    modal.outputs = (0..40)
        .map(|offset| Rect {
            x: offset * 2,
            y: offset * 2,
            width: 1280,
            height: 800,
        })
        .collect();
    rehome_displays(&mut modal);
    refresh_scene(&mut modal);
    let over_bound = shell_ui_inventory(&modal);
    assert!(!over_bound.nodes_complete);
    assert_eq!(over_bound.nodes_total, None);
    modal.outputs[0].width = 0;
    let malformed = shell_ui_inventory(&modal);
    assert!(!malformed.nodes_complete);
    assert_eq!(malformed.nodes_total, None);
}

/// Broker handles one collection at a time and releases its slot on completion, so a new request ID
/// means it stopped waiting for the prior collection; holding the old correlation drops the new
/// request and all subsequent reads.
#[test]
fn a_new_broker_request_replaces_a_collection_the_broker_stopped_waiting_for() {
    let outputs = [rect(0, 0, 1280, 720)];
    let mut state = screen_state(Point { x: 10.0, y: 10.0 }, &outputs);
    // One visible window, so a collection has a provider to wait for rather
    // than finishing inside the request that starts it.
    state.windows.push(DesktopWindow {
        launch_context: 0,
        client_connection: 0,
        id: 7,
        rectangle: rect(100, 100, 400, 300),
        mapped: true,
        application_id: Some("terminal".to_owned()),
        application_instance: None,
        external_parent_handles: Vec::new(),
        client_modal: false,
        client_app_id: String::new(),
        menu_entries: Vec::new(),
        title: String::new(),
        decoration: WindowDecoration::Client,
        parent: None,
        arrival: WindowArrival::Launched,
        client_size: None,
        size_limits: WindowSizeLimits::default(),
        presentation: WindowPresentation::default(),
    });
    refresh_scene(&mut state);
    update_generation_state(&mut state, |generation| {
        generation.ui_inventory = Some(PendingUiInventory {
            request: 4,
            sources_total: 2,
            sources_complete: true,
            remaining_micros: 1_000_000,
            // A provider query that was sent and never answered: exactly the
            // shape a collection nobody finished leaves behind.
            windows: vec![PendingUiInventoryWindow {
                window: 7,
                query: Some(11),
                reply: None,
            }],
        });
    });

    // The same request again is the one to ignore; nothing about the
    // collection already running for it has changed.
    assert!(matches!(
        begin_ui_inventory(&mut state, 4),
        DesktopAction::None
    ));
    assert_eq!(
        owned_generation_state(&state).ui_inventory.unwrap().request,
        4,
        "a repeated request leaves its own collection alone"
    );

    let action = begin_ui_inventory(&mut state, 5);
    let pending = owned_generation_state(&state).ui_inventory.unwrap();
    assert_eq!(pending.request, 5, "the newer request owns the collection");
    assert_eq!(
        pending.remaining_micros, UI_INVENTORY_TIMEOUT_MICROS,
        "the replacement is a fresh collection rather than the old one renamed"
    );
    assert_eq!(
        pending.windows.len(),
        1,
        "the new collection enumerates the windows visible now"
    );
    assert!(
        pending.windows[0].reply.is_none(),
        "no answer to the replaced collection is carried into this one"
    );
    assert!(
        !matches!(action, DesktopAction::None),
        "the new request is answered by asking, not by silence"
    );
    validate_ui_inventory_state(&owned_generation_state(&state)).unwrap();
}

#[test]
fn menu_inventory_reports_actual_editor_bytes_and_effective_keyboard_owner() {
    let mut state = open_menu(click_focus_state());
    let search = |state: &DesktopState| {
        let mut observed = state.clone();
        refresh_scene(&mut observed);
        let inventory = shell_ui_inventory(&observed);
        validate_widget_inventory_payload(&inventory).unwrap();
        let mut matches = inventory
            .nodes
            .into_iter()
            .filter(|node| node.control_id.as_deref() == Some("start-menu-search"));
        let node = matches
            .next()
            .expect("the declared Search field is present");
        assert!(matches.next().is_none());
        node
    };
    let empty = search(&state);
    assert_eq!(empty.interaction.focused, Some(true));
    assert!(empty.interaction.supports_press);
    let empty_value = WidgetValue::text(
        "",
        Some(WidgetTextSelection {
            anchor: 0,
            cursor: 0,
        }),
    );
    assert_eq!(empty.value, Some(empty_value));
    state = type_query(state, "é文");
    state = edit_key(state, MOD_SHIFT, LEFT_EVDEV_CODE);
    let typed = search(&state);
    assert_eq!(typed.control_id, empty.control_id);
    assert_eq!(typed.label, "Search programs");
    let value = serde_json::to_value(typed.value.clone().unwrap()).unwrap();
    assert_eq!(value["text"], "é文");
    assert_eq!(value["selection"]["anchor"], 5);
    assert_eq!(value["selection"]["cursor"], 2);
    let editor = menu_session().editor;
    begin_widget_picker(&mut state, 901);
    assert_eq!(
        InteractionRoute::of(&state).keyboard(),
        InteractionOwner::WidgetPicker
    );
    let inspected = search(&state);
    assert_eq!(inspected.interaction.focused, Some(false));
    assert_eq!(inspected.value, typed.value);
    assert_eq!(menu_session().editor, editor);
    handle_widget_picker_key(&mut state, ESCAPE_EVDEV_CODE);
    assert_eq!(search(&state).interaction.focused, Some(true));
    assert_eq!(menu_session().editor, editor);
}

fn observed_panel_creation(
    state: &DesktopState,
) -> seeddesk_core::widget_inspection::WidgetModalState {
    let inventory = shell_ui_inventory(state);
    validate_widget_inventory_payload(&inventory).unwrap();
    let node = inventory
        .nodes
        .iter()
        .find(|node| node.role == "output")
        .unwrap();
    let Some(WidgetValue::Scope {
        complete: true,
        modal: Some(modal),
        work: _,
    }) = &node.value
    else {
        panic!("the actual input surface must have a known creation");
    };
    modal.clone()
}

#[test]
fn clock_and_calendar_creation_survives_edits_and_migration_but_not_reopening() {
    let mut state = ticked_desk_state();
    fix_keyboard_clock(seeddesk_core::clock::behaviour());
    open_time_settings(&mut state, 0, false);
    refresh_scene(&mut state);
    let first = observed_panel_creation(&state);
    assert_eq!(first.title, "Clock settings");
    activate_time_setting(&mut state, 1);
    refresh_scene(&mut state);
    assert!(locale_bar_wait().is_some());
    assert_eq!(observed_panel_creation(&state), first);
    state = migrate_state(state);
    assert_eq!(observed_panel_creation(&state), first);
    let inventory = shell_ui_inventory(&state);
    let selected = inventory
        .nodes
        .iter()
        .find(|node| node.label == "● 12-hour clock")
        .unwrap();
    assert_eq!(
        selected.control_id,
        Some(format!("{}:row:1", first.identity))
    );
    activate_time_setting(&mut state, 8);
    assert!(generation_state(&state).time_settings.is_none());
    open_time_settings(&mut state, 0, false);
    refresh_scene(&mut state);
    let reopened = observed_panel_creation(&state);
    assert_eq!(reopened.title, first.title);
    assert_ne!(reopened.identity, first.identity);
    activate_time_setting(&mut state, 8);

    let remaining = locale_bar_wait().expect("the widened clock quarantines displaced controls");
    fix_keyboard_clock(fixed_keyboard_clock() + remaining + Duration::from_millis(1));
    assert!(locale_bar_wait().is_none());
    let mut state = open_calendar_panel(state);
    refresh_scene(&mut state);
    let calendar = observed_panel_creation(&state);
    let (mut state, _) = press_in(state, desk_calendar_layout().next);
    refresh_scene(&mut state);
    assert_eq!(observed_panel_creation(&state), calendar);
    state = migrate_state(state);
    assert_eq!(observed_panel_creation(&state), calendar);
    let (state, _) = press_in(state, desk_clock_box());
    assert!(calendar_state(&state).is_none());
    let mut state = open_calendar_panel(state);
    refresh_scene(&mut state);
    assert_ne!(observed_panel_creation(&state).identity, calendar.identity);
}

#[test]
fn display_scale_inventory_observes_the_draft_without_claiming_a_committed_change() {
    let mut state = open_settings_panel(desk_state());
    refresh_scene(&mut state);
    let first = observed_panel_creation(&state);
    let value = |state: &DesktopState| {
        let inventory = shell_ui_inventory(state);
        validate_widget_inventory_payload(&inventory).unwrap();
        let mut values = inventory.nodes.into_iter().filter(|node| {
            node.control_id
                .as_deref()
                .is_some_and(|id| id.ends_with(":scale-value"))
        });
        let value = values
            .next()
            .expect("the drawn scale has its read-only slot");
        assert!(values.next().is_none());
        value
    };
    let before = value(&state);
    assert_eq!(before.label, "1.00");
    assert_eq!(before.role, "text");
    assert!(!before.interaction.supports_press);
    let layout = settings_layout(desk_shell()).unwrap();
    let (_, area, increment) = stepper_boxes(layout.scale);
    assert_eq!(before.region, WidgetRegion::logical(area));
    let (mut state, _) = press_in(state, increment);
    refresh_scene(&mut state);
    let draft = value(&state);
    assert_eq!(draft.label, "1.01");
    assert_eq!(draft.control_id, before.control_id);
    assert_eq!(state.displays[0].scale_percent, 100);
    assert_eq!(
        settings_state(&state).unwrap().displays[0].scale_percent,
        101
    );
    assert_eq!(observed_panel_creation(&state), first);
    state = migrate_state(state);
    assert_eq!(value(&state).control_id, before.control_id);
    assert_eq!(value(&state).label, "1.01");
    // The new text slot cannot change the point provider's draggable value.
    state.pointer = pt(
        f64::from(area.x + area.width / 2),
        f64::from(area.y + area.height / 2),
    );
    let point = shell_widget_inspection(&state).unwrap();
    assert_eq!(point.nodes.last().unwrap().role, "stepper");
    assert_eq!(point.nodes.last().unwrap().label, "Render scale");
    let (mut state, action) = press_in(state, layout.apply);
    assert!(matches!(action, DesktopAction::ConfigureDisplays { .. }));
    assert!(settings_state(&state).is_none());
    assert_eq!(state.displays[0].scale_percent, 100);
    refresh_scene(&mut state);
    assert!(shell_ui_inventory(&state).nodes.iter().all(|node| {
        !node
            .control_id
            .as_deref()
            .is_some_and(|id| id.ends_with(":scale-value"))
    }));
    let mut reopened = open_settings_panel(state);
    refresh_scene(&mut reopened);
    assert_ne!(observed_panel_creation(&reopened).identity, first.identity);
    assert_eq!(value(&reopened).label, "1.00");
}

#[test]
fn display_confirmation_creation_tracks_actual_prompt_lifetime_and_survives_migration() {
    let mut state = display_trial_state();
    let first = observed_panel_creation(&state);
    assert_eq!(first.title, "Display confirmation");
    let dialogs = |state: &DesktopState| {
        let inventory = shell_ui_inventory(state);
        validate_widget_inventory_payload(&inventory).unwrap();
        let dialogs = inventory
            .nodes
            .iter()
            .filter(|node| node.role == "dialog" && node.label == "Display confirmation")
            .map(|node| {
                node.control_id
                    .clone()
                    .expect("each drawn dialog owns its output")
            })
            .collect::<BTreeSet<_>>();
        assert_eq!(dialogs.len(), state.outputs.len());
        dialogs
    };
    let first_dialogs = dialogs(&state);
    state.display_change = DisplayChange::Pending {
        id: 7,
        remaining_millis: 12_000,
    };
    settle_display_confirmation(&mut state);
    assert_eq!(observed_panel_creation(&state), first);
    state = migrate_state(state);
    assert_eq!(observed_panel_creation(&state), first);
    assert_eq!(dialogs(&state), first_dialogs);
    state.display_change = DisplayChange::Finished {
        id: 7,
        outcome: DisplayChangeOutcome::Kept,
    };
    settle_display_confirmation(&mut state);
    assert!(generation_state(&state).display_surface.is_none());
    state.display_change = DisplayChange::Pending {
        id: 8,
        remaining_millis: 15_000,
    };
    settle_display_confirmation(&mut state);
    let second = observed_panel_creation(&state);
    assert_eq!(second.title, first.title);
    assert_ne!(second.identity, first.identity);
}

#[test]
fn older_display_prompt_gets_one_creation_when_its_actual_transaction_is_settled() {
    let mut state = display_trial_state();
    let mut encoded = serde_json::to_value(owned_generation_state(&state)).unwrap();
    assert!(encoded
        .as_object_mut()
        .unwrap()
        .remove("display_surface")
        .is_some());
    let restored: GenerationState = serde_json::from_value(encoded.clone()).unwrap();
    assert_eq!(restored.display_prompt, Some((7, true)));
    assert!(restored.display_surface.is_none());
    encoded["display_surface"] = serde_json::json!("");
    assert!(serde_json::from_value::<GenerationState>(encoded).is_err());
    write_generation_state(&mut state, restored);

    let inventory = shell_ui_inventory(&state);
    validate_widget_inventory_payload(&inventory).unwrap();
    let outputs = inventory
        .nodes
        .iter()
        .filter(|node| node.role == "output")
        .collect::<Vec<_>>();
    assert_eq!(outputs.len(), state.outputs.len());
    for output in outputs {
        assert_eq!(
            output.value,
            Some(WidgetValue::Scope {
                complete: false,
                modal: None,
                work: None,
            })
        );
    }
    assert!(generation_state(&state).display_surface.is_none());

    state = migrate_state(state);
    let first = observed_panel_creation(&state);
    assert_eq!(first.title, "Display confirmation");
    settle_display_confirmation(&mut state);
    assert_eq!(observed_panel_creation(&state), first);
    state = migrate_state(state);
    assert_eq!(observed_panel_creation(&state), first);
}

#[test]
fn competing_or_unrepresentable_panel_owners_never_claim_modal_absence() {
    let mut state = open_settings_panel(ticked_desk_state());
    open_time_settings(&mut state, 0, false);
    let Some(WidgetValue::Scope {
        complete: false,
        modal: None,
        work: None,
    }) = panel_surface_scope(&state, 0)
    else {
        panic!("competing retained panels are unknown");
    };
    update_generation_state(&mut state, |g| g.settings = None);
    let current = observed_panel_creation(&state);
    assert_eq!(current.title, "Clock settings");
    state.outputs.clear();
    assert_eq!(
        panel_surface_scope(&state, 0),
        Some(WidgetValue::Scope {
            complete: false,
            modal: None,
            work: None,
        })
    );

    let mut state = ticked_desk_state();
    let output = shell(state.outputs[0]);
    begin_shutdown_confirmation(&mut state, output, SessionDirective::PowerOff);
    confirm_shutdown(&mut state);
    refresh_scene(&mut state);
    assert!(matches!(
        generation_state(&state).shutdown,
        Some(ShutdownState::Running(_))
    ));
    let inventory = shell_ui_inventory(&state);
    validate_widget_inventory_payload(&inventory).unwrap();
    for node in inventory.nodes.iter().filter(|node| node.role == "output") {
        assert_eq!(
            node.value,
            Some(WidgetValue::Scope {
                complete: false,
                modal: None,
                work: None,
            })
        );
    }
}

#[test]
fn display_work_tracks_the_broker_transaction_after_its_prompt_retires() {
    use seeddesk_core::widget_inspection::{WidgetWorkSnapshot, WidgetWorkState};
    let check = |state: &DesktopState, identity: &str, status| {
        let inventory = shell_ui_inventory(state);
        validate_widget_inventory_payload(&inventory).unwrap();
        let mut outputs = 0;
        for node in inventory.nodes.iter().filter(|node| node.role == "output") {
            let Some(WidgetValue::Scope {
                complete: true,
                modal,
                work: Some(work),
            }) = &node.value
            else {
                panic!("each output must report the actual display transaction");
            };
            assert_eq!(
                work,
                &WidgetWorkSnapshot {
                    identity: identity.to_owned(),
                    state: status,
                }
            );
            if status == WidgetWorkState::Succeeded {
                assert!(modal.is_none());
            }
            outputs += 1;
        }
        assert_eq!(outputs, state.outputs.len());
    };
    let mut state = display_trial_state();
    check(&state, "7", WidgetWorkState::Pending);
    state = migrate_state(state);
    check(&state, "7", WidgetWorkState::Pending);
    state.display_change = DisplayChange::Finished {
        id: 7,
        outcome: DisplayChangeOutcome::Kept,
    };
    settle_display_confirmation(&mut state);
    refresh_scene(&mut state);
    check(&state, "7", WidgetWorkState::Succeeded);
    assert!(generation_state(&state).display_surface.is_none());
    state = migrate_state(state);
    check(&state, "7", WidgetWorkState::Succeeded);
    for (id, outcome) in (8..).zip([
        DisplayChangeOutcome::Reverted,
        DisplayChangeOutcome::Recovered,
        DisplayChangeOutcome::ApplyFailed,
        DisplayChangeOutcome::SaveFailed,
        DisplayChangeOutcome::RecoveryFailed,
    ]) {
        state.display_change = DisplayChange::Pending {
            id,
            remaining_millis: 15_000,
        };
        settle_display_confirmation(&mut state);
        refresh_scene(&mut state);
        check(&state, &id.to_string(), WidgetWorkState::Pending);
        state.display_change = DisplayChange::Finished { id, outcome };
        settle_display_confirmation(&mut state);
        refresh_scene(&mut state);
        check(&state, &id.to_string(), WidgetWorkState::Failed);
    }
}

#[test]
fn invalid_display_work_withholds_the_whole_scope() {
    let mut state = display_trial_state();
    state.display_change = DisplayChange::Pending {
        id: 0,
        remaining_millis: 15_000,
    };
    settle_display_confirmation(&mut state);
    refresh_scene(&mut state);
    let inventory = shell_ui_inventory(&state);
    validate_widget_inventory_payload(&inventory).unwrap();
    let outputs = inventory
        .nodes
        .iter()
        .filter(|node| node.role == "output")
        .collect::<Vec<_>>();
    assert_eq!(outputs.len(), state.outputs.len());
    for node in outputs {
        assert_eq!(
            node.value,
            Some(WidgetValue::Scope {
                complete: false,
                modal: None,
                work: None,
            })
        );
    }
}

/// While desktops switch, leaving windows remain shown on screen; omitting them caused the broker
/// to reject the inventory as mismatched, stalling paused-clock readers like the footage recorder.
#[test]
fn an_inventory_asked_while_desktops_turn_collects_the_windows_turning_away() {
    let _theme = AppearanceGuard::shipped_theme("conversation-pit", false, false);
    let mut state = click_focus_state();
    refresh_scene(&mut state);
    let mut state = validated_wake(state, 1_000_000);
    move_window_to_desktop(&mut state, 2, 1);
    refresh_scene(&mut state);
    let mut state = validated_wake(state, 1_000_000);
    switch_virtual_desktop(&mut state, 1);
    refresh_scene(&mut state);
    let state = validated_wake(state, seeddesk_ui::appearance::motion::frame_micros());
    let shown = state
        .windows
        .iter()
        .filter(|window| window.mapped && window.presentation.shown)
        .map(|window| window.id)
        .collect::<Vec<_>>();
    assert!(
        shown.contains(&1) && shown.contains(&2),
        "the broker shows the window turning away and the one turning in: {shown:?}"
    );
    // A request whose state the broker changed since the last answer settles
    // the desktops before its event, as migration does, which puts the
    // leaving window away with its desktop until the request composes.
    let mut state = state;
    settle_virtual_desktops(&mut state);
    assert!(state
        .windows
        .iter()
        .any(|window| window.id == 1 && !window.presentation.shown));
    let (state, _) = expect_updated(answered_event(
        state,
        DesktopEvent::UiInventoryRequested { request: 3 },
    ));
    let pending = owned_generation_state(&state)
        .ui_inventory
        .expect("the collection waits for the windows' programs");
    assert_eq!(
        pending
            .windows
            .iter()
            .map(|window| window.window)
            .collect::<Vec<_>>(),
        shown,
        "the collection is of the windows the broker shows, the one turning away among them"
    );
    assert_eq!(pending.sources_total, shown.len() + 1);
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct CanonicalInventoryNode {
    role: String,
    label: String,
    control_id: Option<String>,
    value_json: String,
    interaction_json: String,
    sources_json: String,
    region_json: String,
    children: Vec<CanonicalInventoryNode>,
}

fn canonicalize_inventory_subtree(
    nodes: &[WidgetInventoryNode],
    children_map: &[Vec<usize>],
    index: usize,
) -> CanonicalInventoryNode {
    let node = &nodes[index];
    let mut children = children_map[index]
        .iter()
        .map(|&child| canonicalize_inventory_subtree(nodes, children_map, child))
        .collect::<Vec<_>>();
    children.sort();
    CanonicalInventoryNode {
        role: node.role.clone(),
        label: node.label.clone(),
        control_id: node.control_id.clone(),
        value_json: serde_json::to_string(&node.value).unwrap(),
        interaction_json: serde_json::to_string(&node.interaction).unwrap(),
        sources_json: serde_json::to_string(&node.sources).unwrap(),
        region_json: serde_json::to_string(&node.region).unwrap(),
        children,
    }
}

fn canonical_inventory(
    inventory: &WidgetInventoryPayload,
) -> (bool, Option<usize>, Vec<CanonicalInventoryNode>) {
    let mut children_map = vec![Vec::new(); inventory.nodes.len()];
    let mut roots = Vec::new();
    for (index, node) in inventory.nodes.iter().enumerate() {
        match node.parent {
            Some(parent) => children_map[parent].push(index),
            None => roots.push(index),
        }
    }
    let mut tree = roots
        .into_iter()
        .map(|root| canonicalize_inventory_subtree(&inventory.nodes, &children_map, root))
        .collect::<Vec<_>>();
    tree.sort();
    (inventory.nodes_complete, inventory.nodes_total, tree)
}

#[derive(Clone, Debug, PartialEq, Eq, PartialOrd, Ord)]
struct CanonicalReaderNode {
    role: String,
    name: String,
    enabled: bool,
    editable: bool,
    defunct: bool,
    focused: bool,
    selected: bool,
    children: Vec<CanonicalReaderNode>,
}

fn canonical_reader_tree(
    windows: &[seeddesk_ui::accessibility::WindowSnapshot],
) -> Vec<CanonicalReaderNode> {
    use seeddesk_ui::accessibility::{
        Bridge, Value, ACCESSIBLE, ROOT, STATE_DEFUNCT, STATE_EDITABLE, STATE_ENABLED,
        STATE_FOCUSED, STATE_SELECTED,
    };
    fn walk(bridge: &mut Bridge, path: &str) -> Vec<CanonicalReaderNode> {
        let children = reader_answer(bridge, path, ACCESSIBLE, "GetChildren", vec![]).body[0]
            .as_items()
            .unwrap()
            .iter()
            .map(|reference| {
                reference.as_items().unwrap()[1]
                    .as_str()
                    .unwrap()
                    .to_owned()
            })
            .collect::<Vec<_>>();
        let mut out = Vec::with_capacity(children.len());
        for child in children {
            let role = reader_answer(bridge, &child, ACCESSIBLE, "GetRoleName", vec![]).body[0]
                .as_str()
                .unwrap()
                .to_owned();
            let name = reader_answer(
                bridge,
                &child,
                "org.freedesktop.DBus.Properties",
                "Get",
                vec![Value::Str(ACCESSIBLE.into()), Value::Str("Name".into())],
            )
            .body[0]
                .as_str()
                .unwrap()
                .to_owned();
            let states = reader_answer(bridge, &child, ACCESSIBLE, "GetState", vec![]).body[0]
                .as_items()
                .unwrap()[0]
                .as_u64()
                .unwrap();
            out.push(CanonicalReaderNode {
                role,
                name,
                enabled: states & (1 << STATE_ENABLED) != 0,
                editable: states & (1 << STATE_EDITABLE) != 0,
                defunct: states & (1 << STATE_DEFUNCT) != 0,
                focused: states & (1 << STATE_FOCUSED) != 0,
                selected: states & (1 << STATE_SELECTED) != 0,
                children: walk(bridge, &child),
            });
        }
        out.sort();
        out
    }
    let mut out = Vec::with_capacity(windows.len());
    for window in windows {
        let mut bridge = Bridge::new(":1.5", "SeedDesk");
        bridge.update(std::slice::from_ref(window));
        out.extend(walk(&mut bridge, ROOT));
    }
    out.sort();
    out
}

/// Independent unpartitioned brute-force oracle: probes every paint element
/// center in the scene/background plus output centers and semantic seeds
/// without base-surface partitions or fallback fast-skips.
fn unpartitioned_baseline_inventory(
    state: &DesktopState,
    limit: usize,
) -> (WidgetInventoryPayload, usize) {
    let mut candidates = BTreeMap::new();
    inventory_paint_candidates(state, &mut candidates);
    let sharing = portal_share_semantics::ring_stops(state);
    for stop in &sharing {
        for span in &stop.region.spans {
            let rectangle = span.rectangle;
            let x = i64::from(rectangle.x) + i64::from(rectangle.width) / 2;
            let y = i64::from(rectangle.y) + i64::from(rectangle.height) / 2;
            candidates.insert((x, y), (-1, std::cmp::Reverse(0)));
        }
    }
    for output in &state.outputs {
        let x = i64::from(output.x) * i64::from(SCENE_UNITS_PER_PIXEL)
            + i64::from(output.width) * i64::from(SCENE_UNITS_PER_PIXEL) / 2;
        let y = i64::from(output.y) * i64::from(SCENE_UNITS_PER_PIXEL)
            + i64::from(output.height) * i64::from(SCENE_UNITS_PER_PIXEL) / 2;
        candidates.insert((x, y), (-1, std::cmp::Reverse(0)));
    }
    if let Some((_, output)) = open_menu_output(state) {
        if let Some(layout) = menu_layout(output) {
            let rectangle = SceneRect::from_logical(layout.search);
            let x = i64::from(rectangle.x) + i64::from(rectangle.width) / 2;
            let y = i64::from(rectangle.y) + i64::from(rectangle.height) / 2;
            candidates.insert((x, y), (-1, std::cmp::Reverse(0)));
        }
    }
    if let Some(map) = current_dwell_controller(state) {
        for rectangle in [map.resume, map.cancel] {
            let rectangle = SceneRect::from_logical(rectangle);
            candidates.insert(
                (
                    i64::from(rectangle.x) + i64::from(rectangle.width) / 2,
                    i64::from(rectangle.y) + i64::from(rectangle.height) / 2,
                ),
                (-1, std::cmp::Reverse(0)),
            );
        }
    }
    let mut ordered = candidates.into_iter().collect::<Vec<_>>();
    ordered.sort_unstable_by_key(|(point, priority)| (*priority, *point));

    let mut nodes = Vec::new();
    let mut identities = InventoryIndex::default();
    let mut nodes_complete = true;
    for output in &state.outputs {
        if !insert_inspection_path(
            state,
            std::slice::from_ref(&output_widget_node(*output)),
            &sharing,
            &mut nodes,
            &mut identities,
            limit,
        ) {
            nodes_complete = false;
            break;
        }
    }
    let mut probe = state.clone();
    let mut probes_run = 0;
    if nodes.len() < limit {
        for ((x, y), _) in ordered {
            probes_run += 1;
            probe.set_pointer(Point {
                x: x as f64 / f64::from(SCENE_UNITS_PER_PIXEL),
                y: y as f64 / f64::from(SCENE_UNITS_PER_PIXEL),
            });
            let inspection = pointer_widget_context(&probe).0;
            if !insert_inspection_path(
                state,
                &inspection.nodes,
                &sharing,
                &mut nodes,
                &mut identities,
                limit,
            ) {
                nodes_complete = false;
                break;
            }
        }
    }
    append_settings_scale_value(state, &mut nodes, &mut nodes_complete, limit);
    let inventory = WidgetInventoryPayload {
        authentication: Some(lock_authentication_observation(state)),
        build_id: build_id().to_owned(),
        nodes_total: nodes_complete.then_some(nodes.len()),
        nodes_complete,
        nodes,
    };
    (inventory, probes_run)
}

fn install_three_monitor_desktop_fixtures() {
    let entries = [
        ("Quarterly Report 2026.pdf", false),
        ("Projects", true),
        ("Release Checklist.md", false),
        ("Design Notes", true),
        ("meeting-transcript.txt", false),
        ("Screenshots", true),
        ("budget-forecast.csv", false),
        ("Archive", true),
        ("system-architecture-diagram.svg", false),
        ("README.md", false),
        ("Logs", true),
        ("scratchpad.rs", false),
    ]
    .into_iter()
    .map(|(name, directory)| entry(name, directory))
    .collect::<Vec<_>>();
    let total = entries.len();
    DESKTOP.with(|desktop| {
        *desktop.borrow_mut() = Some(DesktopDirectory {
            path: std::path::PathBuf::from("/tmp/seeddesk-test-desktop"),
            entries: Rc::new(entries),
            total,
            available: Rc::new(vec![true; total]),
            held: seeddesk_ui::stable_list::StableList::default(),
            epoch: 1,
            pending: None,
            polled: None,
            worker: None,
            unavailable: None,
        });
    });
}

fn realistic_three_monitor_state() -> DesktopState {
    install_three_monitor_desktop_fixtures();
    let outputs = [
        rect(0, 0, 1920, 1080),
        rect(1920, 0, 1966, 823),
        rect(3886, 0, 1920, 1080),
    ];
    let mut state = screen_state(Point { x: 400.0, y: 400.0 }, &outputs);
    rehome_displays(&mut state);
    if let Some(display) = state.displays.get_mut(1) {
        display.scale_percent = 175;
    }
    if let Some(display) = state.displays.get_mut(2) {
        display.scale_percent = 200;
    }

    let make_window =
        |id: u64, title: &str, app: &str, rectangle: Rect, decoration: WindowDecoration| {
            DesktopWindow {
                launch_context: 0,
                client_connection: 0,
                id,
                rectangle,
                mapped: true,
                application_id: Some(app.to_owned()),
                application_instance: None,
                external_parent_handles: Vec::new(),
                client_modal: false,
                client_app_id: app.to_owned(),
                menu_entries: Vec::new(),
                title: title.to_owned(),
                decoration,
                parent: None,
                arrival: WindowArrival::Launched,
                client_size: None,
                size_limits: WindowSizeLimits::default(),
                presentation: WindowPresentation::default(),
            }
        };

    // Place a server-decorated window partially overlapping a desktop tile on
    // monitor 0, and a higher window partially covering that lower window's
    // title bar, plus windows across all three monitors.
    state.windows = vec![
        make_window(
            1,
            "Quarterly Architecture Review Document",
            "editor",
            rect(80, 110, 760, 520),
            WindowDecoration::Server,
        ),
        make_window(
            2,
            "Build Output & Diagnostics Terminal",
            "terminal",
            rect(320, 90, 740, 480),
            WindowDecoration::Server,
        ),
        make_window(
            3,
            "SeedDesk Documentation Browser",
            "browser",
            rect(1120, 120, 720, 620),
            WindowDecoration::Client,
        ),
        make_window(
            4,
            "Ultrawide Code Workspace — crates/seeddesk-desktop",
            "editor",
            rect(2000, 90, 920, 620),
            WindowDecoration::Server,
        ),
        make_window(
            5,
            "System Monitor & Frame Statistics",
            "monitor",
            rect(2960, 110, 860, 580),
            WindowDecoration::Client,
        ),
        make_window(
            6,
            "Release Notes & Changelog Draft",
            "notes",
            rect(3960, 100, 820, 640),
            WindowDecoration::Server,
        ),
        make_window(
            7,
            "Reference Specification Viewer",
            "viewer",
            rect(4820, 130, 880, 640),
            WindowDecoration::Client,
        ),
        make_window(
            8,
            "Communication & Mail Inbox",
            "mail",
            rect(4300, 320, 760, 520),
            WindowDecoration::Server,
        ),
    ];
    state.focused_window = Some(2);
    state = publishing(
        state,
        &[
            ("Music Player", Some([40, 180, 110, 255])),
            ("Cloud Sync", Some([60, 130, 220, 255])),
            ("Chat Client", Some([210, 80, 90, 255])),
            ("Mail Notifier", Some([220, 160, 40, 255])),
        ],
    );
    let display_names = state
        .displays
        .iter()
        .map(|display| display.name.clone())
        .collect::<Vec<_>>();
    update_generation_state(&mut state, |generation| {
        generation.clock = Some(WallClockTime {
            year: 2026,
            month: 8,
            day: 4,
            hour: 14,
            minute: 30,
            second: 1,
        });
        for (index, name) in display_names.into_iter().enumerate() {
            generation.frame_rates.insert(name, 60 + index as u32);
        }
    });
    refresh_scene(&mut state);
    state
}

fn collect_with_probe_count(state: &DesktopState, limit: usize) -> (WidgetInventoryPayload, usize) {
    let mut collection = ShellInventoryCollection::start(state.clone(), limit, false);
    while collection.probe() {}
    let probes = collection.probes_run();
    let (_, inventory) = collection.finish();
    (inventory, probes)
}

#[test]
fn partitioned_shell_inventory_matches_unpartitioned_baseline_across_overlays_and_occlusion() {
    std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(|| {
            let _clock = StableTargetClock::new();
            let base = realistic_three_monitor_state();

            let assert_equivalent = |scenario: &str, state: &DesktopState| {
                // Validate the bounded diagnostic inventory payload too (128-node limit).
                let diag = shell_ui_inventory(state);
                validate_widget_inventory_payload(&diag).unwrap_or_else(|error| {
                    panic!("{scenario}: invalid diagnostic payload: {error}: {:#?}", diag.nodes)
                });
                let (actual, actual_probes) = collect_with_probe_count(state, READER_NODES);
                assert!(
                    actual.nodes_complete,
                    "{scenario}: optimized collection must remain complete (probes={actual_probes}, nodes={})",
                    actual.nodes.len()
                );
                let (baseline, baseline_probes) =
                    unpartitioned_baseline_inventory(state, READER_NODES);
                // Partitioned server title-bar resize rims can legitimately
                // hit a visible window's interior fallback even when a centered
                // overlay covers the monitor center (where paint-center-only
                // probing has no interior candidate). Split leaf fallback
                // window nodes from the shell control forest so we verify:
                // 1) exact 1:1 equality of every shell node/tree,
                // 2) zero dropped window fallbacks (baseline ⊆ actual), and
                // 3) any extra window fallback is a real mapped+shown window.
                let is_leaf_window_fallback = |node: &CanonicalInventoryNode| {
                    node.role == "window"
                        && node.label == "Application window"
                        && node.children.is_empty()
                };
                let split_tree = |mut roots: Vec<CanonicalInventoryNode>| {
                    let mut fallbacks = std::collections::BTreeSet::new();
                    for root in &mut roots {
                        let mut kept = Vec::with_capacity(root.children.len());
                        for child in std::mem::take(&mut root.children) {
                            if is_leaf_window_fallback(&child) {
                                fallbacks.insert(child);
                            } else {
                                kept.push(child);
                            }
                        }
                        root.children = kept;
                    }
                    (roots, fallbacks)
                };
                let (actual_complete, actual_total, actual_roots) = canonical_inventory(&actual);
                let (baseline_complete, _, baseline_roots) = canonical_inventory(&baseline);
                assert!(actual_complete && baseline_complete);
                assert_eq!(actual_total, Some(actual.nodes.len()));
                let (actual_shell, actual_fallbacks) = split_tree(actual_roots);
                let (baseline_shell, baseline_fallbacks) = split_tree(baseline_roots);
                assert_eq!(
                    actual_shell, baseline_shell,
                    "{scenario}: optimized shell forest (probes={actual_probes}) must match unpartitioned baseline (probes={baseline_probes})"
                );
                assert!(
                    baseline_fallbacks.is_subset(&actual_fallbacks),
                    "{scenario}: optimized collection dropped window fallback nodes: {:?}",
                    baseline_fallbacks
                        .difference(&actual_fallbacks)
                        .collect::<Vec<_>>()
                );
                for extra in actual_fallbacks.difference(&baseline_fallbacks) {
                    assert!(
                        state.windows.iter().any(|window| {
                            window.mapped
                                && window.presentation.shown
                                && serde_json::to_string(&WidgetRegion::logical(window.rectangle))
                                    .unwrap()
                                    == extra.region_json
                        }),
                        "{scenario}: unexpected non-window fallback node {extra:?}"
                    );
                }
                let actual_reader = reader_windows_from(state, &actual);
                let baseline_reader = reader_windows_from(state, &baseline);
                assert_eq!(
                    canonical_reader_tree(&actual_reader),
                    canonical_reader_tree(&baseline_reader),
                    "{scenario}: AT-SPI reader trees must match exactly"
                );
            };

            // A: Clean 3-monitor desktop with overlapping windows, title bars,
            // desktop icons, tray icons, clock, and FPS.
            assert_equivalent("three-monitor-idle", &base);

            // B: Open Start menu overlapping bars, windows, and desktop icons.
            let mut start_menu = base.clone();
            toggle_menu(&mut start_menu);
            refresh_scene(&mut start_menu);
            assert_equivalent("start-menu", &start_menu);

            // C: Open Settings panel.
            let mut settings = open_settings_panel(base.clone());
            refresh_scene(&mut settings);
            assert_equivalent("settings-panel", &settings);

            // D: Open Calendar panel.
            let mut calendar = open_calendar_panel(base.clone());
            refresh_scene(&mut calendar);
            assert_equivalent("calendar-panel", &calendar);

            // E: Open Time settings panel.
            let mut time_settings = base.clone();
            open_time_settings(&mut time_settings, 0, false);
            refresh_scene(&mut time_settings);
            assert_equivalent("time-settings-panel", &time_settings);

            // F: Notification popups overlapping windows and desktop icons.
            let mut popups = base.clone();
            add_notification(
                &mut popups,
                published_notification(1, "Backup finished", &[("open", "Open folder")]),
                true,
            );
            add_notification(
                &mut popups,
                published_notification(2, "Build completed", &[("view", "View log")]),
                true,
            );
            refresh_scene(&mut popups);
            assert_equivalent("notification-popups", &popups);

            // G: Notification center open.
            let mut center = popups.clone();
            open_notification_center(&mut center, 0);
            refresh_scene(&mut center);
            assert_equivalent("notification-center", &center);

            // H: Alt+Tab Switcher over an open Start menu.
            let mut switcher = tab(start_menu.clone(), alt());
            refresh_scene(&mut switcher);
            assert_equivalent("switcher-over-start-menu", &switcher);

            // I: Camera awareness indicator + On-screen keyboard above bars/windows.
            let camera = crate::camera::stand_in(one_running_camera());
            reset_camera_awareness();
            refresh_camera_awareness();
            reset_onscreen_keyboard();
            let mut overlays = base.clone();
            overlays.input_routing.keyboard_target = Some(
                seeddesk_core::desktop_protocol::KeyInputLease {
                    target: seeddesk_core::desktop_protocol::KeyInputTarget::Generation,
                    epoch: 1,
                    keyboard_epoch: 1,
                },
            );
            update_generation_state(&mut overlays, |generation| {
                generation.onscreen_keyboard_visible = true;
            });
            settle_onscreen_keyboard(&mut overlays);
            let legend = |text: String, keysym| seeddesk_core::desktop_protocol::KeyLegend {
                keysym,
                symbol_name: text.clone(),
                text,
            };
            receive_input_routing(
                &mut overlays,
                seeddesk_core::desktop_protocol::InputRoutingEvent::KeyDescriptions {
                    descriptions: seeddesk_core::desktop_protocol::KeyDescriptionsEvent {
                        request: None,
                        keyboard_epoch: 1,
                        group: 0,
                        shift: false,
                        level_three: false,
                        caps_lock: false,
                        num_lock: false,
                        control: false,
                        alt: false,
                        logo: false,
                        keys: (1..=126u32)
                            .map(|code| seeddesk_core::desktop_protocol::KeyDescription {
                                code,
                                base: legend(format!("k{code}"), code),
                                shift: legend(format!("K{code}"), code),
                                level_three: None,
                                shift_level_three: None,
                            })
                            .collect(),
                    },
                },
            );
            settle_onscreen_keyboard(&mut overlays);
            refresh_scene(&mut overlays);
            assert_equivalent("camera-and-onscreen-keyboard", &overlays);
            reset_onscreen_keyboard();
            drop(camera);
            reset_camera_awareness();

            // J: Keyboard ring focus standing on a bar control.
            let (ring, _, consumed) = ring_key(base.clone(), super_b(), FOCUS_BAR_EVDEV_CODE);
            assert!(consumed);
            assert_equivalent("keyboard-focus-ring", &ring);

            // K: Lock screen protective curtain with password field.
            let mut locked = locked_state();
            refresh_scene(&mut locked);
            assert_equivalent("lock-screen", &locked);
        })
        .unwrap()
        .join()
        .unwrap();
}

#[test]
fn multi_output_idle_desktop_collapses_thousands_of_paint_candidates_to_bounded_probes() {
    std::thread::Builder::new()
        .stack_size(16 * 1024 * 1024)
        .spawn(|| {
            let state = realistic_three_monitor_state();
            let mut raw = BTreeMap::new();
            inventory_paint_candidates(&state, &mut raw);
            let raw_paint_candidates = raw.len();
            let (inventory, actual_probes) = collect_with_probe_count(&state, READER_NODES);
            validate_widget_inventory_payload(&inventory).unwrap();
            assert!(
                inventory.nodes_complete,
                "three-monitor idle desktop inventory must stay complete"
            );
            assert!(
                raw_paint_candidates >= 1_000,
                "fixture must reproduce a multi-thousand paint-element scene (got {raw_paint_candidates})"
            );
            assert!(
                actual_probes * 10 <= raw_paint_candidates,
                "partitioned probing must cut probes by at least 10x (raw={raw_paint_candidates}, actual={actual_probes})"
            );
            assert!(
                actual_probes <= 250,
                "three-monitor idle desktop must settle within a tight bounded probe count (got {actual_probes} vs raw {raw_paint_candidates})"
            );
        })
        .unwrap()
        .join()
        .unwrap();
}
