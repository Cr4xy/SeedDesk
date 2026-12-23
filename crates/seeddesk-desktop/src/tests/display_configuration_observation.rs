fn mirrored_display_trial() -> DesktopState {
    let mut state = display_trial_state();
    state.outputs[1] = state.outputs[0];
    state.displays[1].mirror_of = Some(state.displays[0].name.clone());
    refresh_scene(&mut state);
    state
}

#[test]
fn display_configuration_mirror_reports_one_exact_pending_and_kept_work() {
    use seeddesk_core::widget_inspection::WidgetWorkState;
    let mut portrait = display_trial_state();
    portrait.outputs = vec![rect(0, 0, 800, 1280), rect(800, 0, 1280, 800)];
    rehome_displays(&mut portrait);
    refresh_scene(&mut portrait);
    let pending = shell_ui_inventory(&portrait);
    assert!(pending.nodes_complete,
        "the two-output portrait confirmation returned partial inventory from {} painted primitives",
        portrait.scene.len());
    assert_eq!(pending.nodes_total, Some(pending.nodes.len()));
    validate_widget_inventory_payload(&pending).unwrap();
    for display in &portrait.displays {
        let identity = format!("output:{}", display.name);
        let output = pending
            .nodes
            .iter()
            .find(|node| node.control_id.as_deref() == Some(identity.as_str()))
            .unwrap();
        let Some(WidgetValue::Scope {
            complete: true,
            modal: Some(modal),
            work: Some(work),
        }) = &output.value
        else {
            panic!("portrait output lost its complete pending confirmation: {output:?}");
        };
        assert_eq!(modal.title, "Display confirmation");
        assert_eq!(work.identity, "7");
        assert_eq!(work.state, WidgetWorkState::Pending);
    }
    let mut state = mirrored_display_trial();
    let source = format!("output:{}", state.displays[0].name);
    let inventory = shell_ui_inventory(&state);
    assert!(inventory.nodes_complete);
    assert_eq!(inventory.nodes_total, Some(inventory.nodes.len()));
    validate_widget_inventory_payload(&inventory).unwrap();
    let outputs = inventory
        .nodes
        .iter()
        .filter(|node| node.role == "output")
        .collect::<Vec<_>>();
    assert_eq!(outputs.len(), 1, "the shared logical picture has one scope");
    assert_eq!(outputs[0].control_id.as_deref(), Some(source.as_str()));
    let Some(WidgetValue::Scope {
        complete: true,
        modal: Some(modal),
        work: Some(work),
    }) = &outputs[0].value
    else {
        panic!("the mirror's pending work has no exact owner");
    };
    assert_eq!(work.identity, "7");
    assert_eq!(work.state, WidgetWorkState::Pending);
    let dialogs = inventory
        .nodes
        .iter()
        .filter(|node| node.role == "dialog" && node.label == "Display confirmation")
        .collect::<Vec<_>>();
    assert_eq!(dialogs.len(), 1);
    assert_eq!(
        dialogs[0].control_id,
        Some(format!("{}:{source}", modal.identity))
    );
    state.display_change = DisplayChange::Finished {
        id: 7,
        outcome: DisplayChangeOutcome::Kept,
    };
    settle_display_confirmation(&mut state);
    refresh_scene(&mut state);
    let kept = shell_ui_inventory(&state);
    let scope = kept
        .nodes
        .iter()
        .find(|node| node.control_id.as_deref() == Some(source.as_str()))
        .unwrap();
    let Some(WidgetValue::Scope {
        complete: true,
        modal: None,
        work: Some(work),
    }) = &scope.value
    else {
        panic!("the kept mirror lost its exact completed work");
    };
    assert_eq!(work.identity, "7");
    assert_eq!(work.state, WidgetWorkState::Succeeded);
}

#[test]
fn display_configuration_ambiguous_coincident_outputs_never_invent_a_work_owner() {
    for invalid in 0..4 {
        let mut state = mirrored_display_trial();
        match invalid {
            0 => state.displays[1].mirror_of = None,
            1 => state.displays[1].mirror_of = Some("missing-source".to_owned()),
            2 => state.displays[0].mirror_of = Some(state.displays[1].name.clone()),
            3 => {
                state.displays.pop();
            }
            _ => unreachable!(),
        }
        refresh_scene(&mut state);
        let inventory = shell_ui_inventory(&state);
        for node in inventory
            .nodes
            .iter()
            .filter(|node| node.role == "output" || node.role == "dialog")
        {
            assert!(
                node.control_id.is_none(),
                "ambiguous output received an identity: {node:?}"
            );
            assert!(
                node.value.is_none(),
                "ambiguous output received accepted work: {node:?}"
            );
        }
    }
}

#[test]
fn display_configuration_shared_view_owner_follows_the_source_not_connector_order() {
    let mut state = mirrored_display_trial();
    state.displays[1].mirror_of = None;
    state.displays[0].mirror_of = Some(state.displays[1].name.clone());
    state.displays[0].primary = false;
    state.displays[1].primary = true;
    refresh_scene(&mut state);
    let inventory = shell_ui_inventory(&state);
    let scope = inventory
        .nodes
        .iter()
        .find(|node| node.role == "output")
        .unwrap();
    assert_eq!(
        scope.control_id,
        Some(format!("output:{}", state.displays[1].name))
    );
}

#[test]
fn display_settings_inventory_is_complete_after_mirrored_apply_failure_and_reopen() {
    fn inventory(state: &DesktopState) -> WidgetInventoryPayload {
        // Follow the generation's actual semantic inventory exchange. The
        // canonical window has no application provider in this native fixture;
        // its reply cannot supply or repair any shell nodes.
        let mut snapshot = state.clone();
        let mut action = begin_ui_inventory(&mut snapshot, 701);
        let queries = generation_state(&snapshot)
            .ui_inventory
            .as_ref()
            .map(|pending| {
                pending
                    .windows
                    .iter()
                    .map(|window| (window.query.unwrap(), window.window))
                    .collect::<Vec<_>>()
            })
            .unwrap_or_default();
        for (query, window) in queries {
            action = accept_ui_inventory(
                &mut snapshot,
                701,
                query,
                window,
                WidgetInventoryProviderReply::Unsupported,
            );
        }
        let DesktopAction::CompleteUiInventory {
            request: 701,
            desktop,
            ..
        } = action
        else {
            panic!("the real generation must complete the shell inventory: {action:?}");
        };
        validate_widget_inventory_payload(&desktop).unwrap();
        desktop
    }

    fn click(state: DesktopState, label: &str) -> (DesktopState, DesktopAction) {
        let payload = inventory(&state);
        // Match the VM's desktop_label_matches: status buttons append their
        // current reading after a colon; other control labels remain exact.
        let reading_prefix = format!("{label}: ");
        let nodes = payload
            .nodes
            .iter()
            .filter(|node| {
                (node.label == label || node.label.starts_with(&reading_prefix))
                    && node.interaction.enabled
                    && node.interaction.supports_press
            })
            .collect::<Vec<_>>();
        assert_eq!(
            nodes.len(),
            1,
            "the actual inventory must locate {label}: {payload:?}"
        );
        // The VM uses the first reported span's centre, rounded to a logical
        // pixel, and sends one primary press/release pair there.
        let rectangle = nodes[0].region.spans[0].rectangle;
        let x = (rectangle.x + rectangle.width / 2) / SCENE_UNITS_PER_PIXEL;
        let y = (rectangle.y + rectangle.height / 2) / SCENE_UNITS_PER_PIXEL;
        press_button_at(state, f64::from(x), f64::from(y), PRIMARY_POINTER_BUTTON)
    }

    fn record(stage: &str, state: &mut DesktopState) -> WidgetInventoryPayload {
        use std::io::Write as _;
        refresh_scene(state);
        let mut centres = BTreeSet::new();
        for output in &state.outputs {
            let units = i64::from(SCENE_UNITS_PER_PIXEL);
            centres.insert((
                i64::from(output.x) * units + i64::from(output.width) * units / 2,
                i64::from(output.y) * units + i64::from(output.height) * units / 2,
            ));
        }
        for rectangle in state
            .scene
            .iter()
            .map(|element| element.rectangle)
            .chain(state.scene_rasters.iter().map(|element| element.rectangle))
            .chain(state.background.iter().map(|element| element.rectangle))
            .chain(
                state
                    .background_rasters
                    .iter()
                    .map(|element| element.rectangle),
            )
        {
            centres.insert((
                i64::from(rectangle.x) + i64::from(rectangle.width) / 2,
                i64::from(rectangle.y) + i64::from(rectangle.height) / 2,
            ));
        }
        let payload = inventory(state);
        let point_path = settings_output(state)
            .and_then(|(_, output)| settings_layout(output))
            .map(|layout| {
                let mut at = state.clone();
                at.pointer = centre_of(layout.close);
                pointer_widget_context(&at).0
            });
        // Direct stderr retains these operands in the normal job log even
        // when this diagnostic does not reproduce a failure.
        writeln!(
            std::io::stderr().lock(),
            "DISPLAY_SETTINGS_INVENTORY {}",
            serde_json::json!({
                "stage": stage,
                "outputs": state.outputs,
                "displays": state.displays,
                "settings": settings_state(state),
                "display_change": state.display_change,
                "display_notice_visible": display_confirmation_visible(state),
                "painted_primitives": state.scene.len() + state.scene_rasters.len()
                    + state.background.len() + state.background_rasters.len(),
                "unique_painted_centres_and_output_centres": centres.len(),
                "point_picker_at_settings_close": point_path,
                "shell_payload": payload,
            })
        )
        .unwrap();
        payload
    }

    fix_keyboard_clock(seeddesk_core::clock::behaviour());
    let mut state = desk_state();
    // Retained guest geometry and restored native modes. The extra lower
    // mirror mode is a native fixture choice; no DRM fault is executed here.
    let shared = rect(0, 0, 1280, 800);
    state.outputs = vec![shared, shared];
    state.displays = vec![
        DesktopDisplay {
            adaptive_sync: Default::default(),
            adaptive_sync_state: Default::default(),
            physical: None,
            output_color: None,
            name: "card0-Virtual-1".into(),
            modes: vec![mode(1280, 800, 74_994), mode(1280, 768, 59_870)],
            mode: mode(1280, 800, 74_994),
            scale_percent: 100,
            primary: true,
            orientation: DisplayOrientation::Landscape,
            mirror_of: None,
        },
        DesktopDisplay {
            adaptive_sync: Default::default(),
            adaptive_sync_state: Default::default(),
            physical: None,
            output_color: None,
            name: "card1-Virtual-2".into(),
            modes: vec![mode(1280, 768, 59_870), mode(1280, 720, 60_000)],
            mode: mode(1280, 768, 59_870),
            scale_percent: 105,
            primary: false,
            orientation: DisplayOrientation::Landscape,
            mirror_of: Some("card0-Virtual-1".into()),
        },
    ];
    state.windows.truncate(1);
    state.windows[0].application_id = Some("seedterm".into());
    state.windows[0].rectangle = rect(170, 90, 940, 620);
    state.persistent_state = serde_json::to_value(PersistentState::default())
        .unwrap()
        .into();
    state = migrate_state(state);
    let restored_outputs = state.outputs.clone();
    let restored_displays = state.displays.clone();
    let original_preferences = state.persistent_state.encode();
    record("before_first_open", &mut state);

    let (mut state, action) = click(state, "Display settings");
    assert_eq!(action, DesktopAction::None);
    assert!(settings_state(&state).is_some());
    let first = record("first_open", &mut state);
    assert!(first.nodes.iter().any(|node| node.label == "Resolution"));

    // The one-click VM opener really is a toggle if called while already open.
    // Keep this branch separate; the Apply path below receives the open state.
    let (mut toggled, action) = click(state.clone(), "Display settings");
    assert_eq!(action, DesktopAction::None);
    assert!(settings_state(&toggled).is_none());
    let closed = record("already_open_one_click_toggle", &mut toggled);
    assert!(!closed.nodes.iter().any(|node| node.label == "Resolution"));

    for label in [
        "Previous: Resolution",
        "Next: Selected display",
        "Previous: Resolution",
    ] {
        let (next, action) = click(state, label);
        assert_eq!(action, DesktopAction::None);
        state = next;
    }
    let (mut state, action) = click(state, "Apply");
    let displays = expect_configure_displays(&action).displays;
    assert_eq!(displays.len(), 2);
    assert!(displays
        .iter()
        .zip(&restored_displays)
        .all(|(requested, old)| requested.mode != old.mode));
    assert!(
        settings_state(&state).is_none(),
        "Apply retires the original panel"
    );

    // Supply the real broker-visible outcome retained from the failed guest.
    // This tests generation migration/reopening, not kernel rollback itself.
    state.display_change = DisplayChange::Finished {
        id: 701,
        outcome: DisplayChangeOutcome::ApplyFailed,
    };
    state = migrate_state(state);
    assert_eq!(state.outputs, restored_outputs);
    assert_eq!(state.displays, restored_displays);
    assert_eq!(state.persistent_state, original_preferences);
    state = wake(state, 500_000);
    assert_eq!(generation_state(&state).display_controls_wait_micros, 0);
    let (mut state, action) = click(state, "Close");
    assert_eq!(action, DesktopAction::None);
    assert!(!display_confirmation_visible(&state));
    assert!(settings_state(&state).is_none());
    record("restored_notice_dismissed_before_reopen", &mut state);

    let (mut state, action) = click(state, "Display settings");
    assert_eq!(action, DesktopAction::None);
    assert!(settings_state(&state).is_some());
    let reopened = record("rollback_reopened", &mut state);
    assert!(
        reopened.nodes.iter().any(|node| node.label == "Resolution"),
        "the VM opener's positive Resolution lookup must have succeeded"
    );

    // These are the generation-owned operands consumed by SettingsPanel.
    // The broker's session/source envelope is outside this native fixture.
    assert!(reopened.nodes_complete,
        "SettingsPanel.observe refuses nodes_complete=false before looking for its panel; see the retained real producer operands above");
    let outputs = reopened
        .nodes
        .iter()
        .filter(|node| node.role == "output")
        .collect::<Vec<_>>();
    assert_eq!(outputs.len(), 1);
    assert_eq!(
        outputs[0].control_id.as_deref(),
        Some("output:card0-Virtual-1")
    );
    let panels = reopened
        .nodes
        .iter()
        .filter(|node| node.role == "panel" && node.label == "Displays & Power")
        .collect::<Vec<_>>();
    assert_eq!(panels.len(), 1);
    let identity = panels[0]
        .control_id
        .as_deref()
        .filter(|value| !value.is_empty())
        .unwrap();
    let Some(WidgetValue::Scope {
        complete: true,
        modal: Some(modal),
        ..
    }) = &outputs[0].value
    else {
        panic!(
            "SettingsPanel.observe needs a complete output scope: {:?}",
            outputs[0]
        );
    };
    assert_eq!(modal.title, "Displays & Power");
    assert_eq!(modal.identity, identity);
}

fn display_settings_inventory_state() -> DesktopState {
    fix_keyboard_clock(seeddesk_core::clock::behaviour());
    let mut state = framed_state();
    state.outputs = vec![rect(0, 0, 1280, 800)];
    rehome_displays(&mut state);
    open_settings_panel(migrate_state(state))
}

fn assert_settings_inventory_path(
    state: &DesktopState,
    inventory: &WidgetInventoryPayload,
    at: Point,
) {
    let mut pointing = state.clone();
    pointing.pointer = at;
    let actual = pointer_widget_context(&pointing).0;
    let mut parent = None;
    for expected in &actual.nodes {
        let (index, _) = inventory
            .nodes
            .iter()
            .enumerate()
            .find(|(_, node)| {
                node.parent == parent
                    && node.label == expected.label
                    && node.role == expected.role
                    && node.region == expected.region
                    && node.sources == expected.sources
                    && node.interaction.enabled == expected.interactive
            })
            .unwrap_or_else(|| {
                panic!("inventory lost actual point-provider path at {at:?}: {actual:?}")
            });
        parent = Some(index);
    }
}

#[test]
fn display_settings_inventory_covers_real_targets_and_half_open_boundaries_on_both_pages() {
    let mut state = display_settings_inventory_state();
    for page in [false, true] {
        assert_eq!(generation_state(&state).power.settings_page, page);
        let (_, output) = settings_output(&state).unwrap();
        let layout = settings_layout(output).unwrap();
        refresh_scene(&mut state);
        let inventory = shell_ui_inventory(&state);
        validate_widget_inventory_payload(&inventory).unwrap();
        assert!(
            inventory.nodes_complete,
            "Settings page power={page} is incomplete"
        );
        assert_eq!(inventory.nodes_total, Some(inventory.nodes.len()));
        let mut rectangles = vec![layout.panel];
        for (rectangle, _, role, _) in power_settings_targets(&state, &layout) {
            rectangles.push(rectangle);
            if role == "stepper" {
                let (previous, value, next) = stepper_boxes(rectangle);
                rectangles.extend([previous, value, next]);
            }
        }
        // Include interior, exact half-open edges, and the adjacent scene unit.
        // This also crosses Power/Settings-title and stepper/arrow overlaps.
        let unit = 1.0 / f64::from(SCENE_UNITS_PER_PIXEL);
        for rectangle in rectangles {
            let centre = centre_of(rectangle);
            for x in [
                f64::from(rectangle.x) - unit,
                f64::from(rectangle.x),
                centre.x,
                f64::from(rectangle.right()) - unit,
                f64::from(rectangle.right()),
            ] {
                assert_settings_inventory_path(&state, &inventory, Point { x, y: centre.y });
            }
            for y in [
                f64::from(rectangle.y) - unit,
                f64::from(rectangle.y),
                centre.y,
                f64::from(rectangle.bottom()) - unit,
                f64::from(rectangle.bottom()),
            ] {
                assert_settings_inventory_path(&state, &inventory, Point { x: centre.x, y });
            }
        }
        if !page {
            let at = centre_of(power_tab(&layout));
            let (next, action) = press_button_at(state, at.x, at.y, PRIMARY_POINTER_BUTTON);
            assert_eq!(action, DesktopAction::None);
            state = next;
        }
    }
}

#[test]
fn display_settings_inventory_preserves_visible_outside_and_covered_window_chrome() {
    let mut state = display_settings_inventory_state();
    let layout = settings_layout(settings_output(&state).unwrap().1).unwrap();
    state.windows[0].title = "Visible title".into();
    let mut covered = state.windows[0].clone();
    covered.id = 2;
    covered.application_id = Some("covered-window".into());
    covered.title = "Covered title".into();
    covered.rectangle = rect(layout.panel.x + 30, layout.panel.y + 30, 300, 160);
    state.windows.push(covered);
    refresh_scene(&mut state);
    let visible_bar = window_title_bar(&state.windows[0]).unwrap();
    let covered_bar = window_title_bar(&state.windows[1]).unwrap();
    let inventory = shell_ui_inventory(&state);
    validate_widget_inventory_payload(&inventory).unwrap();
    assert!(inventory.nodes_complete);
    for role in ["bar", "window_button", "background"] {
        assert!(
            inventory.nodes.iter().any(|node| node.role == role),
            "lost outside {role}"
        );
    }
    assert!(inventory
        .nodes
        .iter()
        .any(|node| node.role == "title_bar" && node.region == WidgetRegion::logical(visible_bar)));
    assert!(inventory
        .nodes
        .iter()
        .any(|node| node.role == "label" && node.label == "Visible title"));
    assert!(!inventory
        .nodes
        .iter()
        .any(|node| node.role == "title_bar" && node.region == WidgetRegion::logical(covered_bar)));
    assert!(!inventory
        .nodes
        .iter()
        .any(|node| node.role == "label" && node.label == "Covered title"));
    for at in [
        centre_of(visible_bar),
        centre_of(covered_bar),
        centre_of(layout.close),
    ] {
        assert_settings_inventory_path(&state, &inventory, at);
    }
    let mut at = state.clone();
    at.pointer = centre_of(covered_bar);
    let actual = pointer_widget_context(&at).0;
    assert!(actual
        .nodes
        .iter()
        .any(|node| node.role == "panel" && node.label == "Displays & Power"));
    assert!(!actual.nodes.iter().any(|node| node.role == "title_bar"));
}

#[test]
fn display_settings_inventory_does_not_claim_earlier_owner_or_malformed_coverage() {
    let mut state = display_settings_inventory_state();
    state.display_change = DisplayChange::Pending {
        id: 91,
        remaining_millis: 15_000,
    };
    assert!(settings_state(&state).is_some());
    assert!(settings_inventory_regions(&state).is_none());
    settle_display_confirmation(&mut state);
    refresh_scene(&mut state);
    let inventory = shell_ui_inventory(&state);
    assert!(inventory.nodes_complete);
    assert!(inventory
        .nodes
        .iter()
        .any(|node| node.label == "Display confirmation"));
    assert!(!inventory
        .nodes
        .iter()
        .any(|node| node.role == "panel" && node.label == "Displays & Power"));

    let mut state = display_settings_inventory_state();
    let carried = settings_state(&state).unwrap();
    open_bar_menu_at(&mut state, 0);
    // A carried lower-priority owner cannot supply the menu's point coverage.
    update_generation_state(&mut state, |generation| generation.settings = Some(carried));
    assert!(open_bar_menu(&state).is_some());
    assert!(settings_inventory_regions(&state).is_none());
    refresh_scene(&mut state);
    let inventory = shell_ui_inventory(&state);
    assert!(inventory
        .nodes
        .iter()
        .any(|node| node.label == "Menu bar settings"));
    assert!(!inventory
        .nodes
        .iter()
        .any(|node| node.role == "panel" && node.label == "Displays & Power"));

    let mut malformed = display_settings_inventory_state();
    malformed.outputs.push(rect(2000, 0, 0, 800));
    let inventory = shell_ui_inventory(&malformed);
    assert!(!inventory.nodes_complete);
    assert_eq!(inventory.nodes_total, None);

    let mut overlap = display_settings_inventory_state();
    let button = settings_layout(settings_output(&overlap).unwrap().1)
        .unwrap()
        .close;
    overlap
        .outputs
        .insert(0, rect(button.x, button.y, button.width / 2, button.height));
    update_generation_state(&mut overlap, |generation| {
        generation.settings.as_mut().unwrap().output = 1
    });
    rehome_displays(&mut overlap);
    // Independent overlapping outputs are not an admitted display layout.
    // Preserve the ordinary refusal rather than inventing one panel owner.
    assert!(settings_inventory_regions(&overlap).is_none());
    refresh_scene(&mut overlap);
    let inventory = shell_ui_inventory(&overlap);
    assert!(!inventory.nodes_complete);
    assert_eq!(inventory.nodes_total, None);
}

#[test]
fn display_settings_inventory_preserves_mirror_owner_and_settling_bar_boundary() {
    fix_keyboard_clock(seeddesk_core::clock::behaviour());
    let mut state = framed_state();
    let shared = rect(0, 0, 1280, 800);
    state.outputs = vec![shared, shared];
    rehome_displays(&mut state);
    state.displays[1].mirror_of = Some(state.displays[0].name.clone());
    state.displays[1].scale_percent = 105;
    let configuration = state
        .displays
        .iter()
        .map(|display| DisplayConfiguration {
            adaptive_sync: Default::default(),
            enabled: true,
            name: display.name.clone(),
            x: shared.x,
            y: shared.y,
            mode: display.mode,
            scale_percent: display.scale_percent,
            primary: display.primary,
            orientation: display.orientation,
            mirror_of: display.mirror_of.clone(),
        })
        .collect::<Vec<_>>();
    assert_eq!(
        validate_display_configuration(&state.displays, &configuration).unwrap(),
        state.outputs
    );
    // Outside the panel, discovery still follows actual painted candidates.
    // Deliver civil time so the Clock path at the panel/bar edge is painted.
    let (state, _) = expect_updated(answered_event(
        migrate_state(state),
        DesktopEvent::Clock {
            time: evening_time(),
        },
    ));
    let mut state = open_settings_panel(state);
    ordinary_status(&state);
    let layout = settings_layout(settings_output(&state).unwrap().1).unwrap();
    state.power.battery_percent = Some(64);
    state.power.on_battery = Some(true);
    ordinary_status(&state);
    assert!(bar_targets_settling());
    assert_eq!(
        settings_layout(settings_output(&state).unwrap().1)
            .unwrap()
            .panel,
        layout.panel
    );
    let bar = bar_rect(shell(shared));
    assert_eq!(layout.panel.bottom(), bar.y);
    assert!(settings_inventory_regions(&state).is_some());
    refresh_scene(&mut state);
    let inventory = shell_ui_inventory(&state);
    validate_widget_inventory_payload(&inventory).unwrap();
    assert!(inventory.nodes_complete);
    let outputs = inventory
        .nodes
        .iter()
        .filter(|node| node.role == "output")
        .collect::<Vec<_>>();
    assert_eq!(outputs.len(), 1);
    assert_eq!(
        outputs[0].control_id,
        Some(format!("output:{}", state.displays[0].name))
    );
    assert!(inventory
        .nodes
        .iter()
        .any(|node| node.label == "Clock" && !node.interaction.enabled));
    let display_button = button_rect(&state, SystemButton::Displays);
    let unit = 1.0 / f64::from(SCENE_UNITS_PER_PIXEL);
    for (at, panel, blocked) in [
        (centre_of(layout.close), true, false),
        (
            pt(centre_of(layout.close).x, f64::from(bar.y) - unit),
            true,
            false,
        ),
        (pt(centre_of(layout.close).x, f64::from(bar.y)), false, true),
        (centre_of(display_button), false, true),
    ] {
        let mut pointing = state.clone();
        pointing.pointer = at;
        let actual = pointer_widget_context(&pointing).0;
        assert_eq!(
            actual
                .nodes
                .iter()
                .any(|node| node.role == "panel" && node.label == "Displays & Power"),
            panel
        );
        assert_eq!(bar_blocked_at(&pointing), blocked);
        if blocked {
            assert!(actual.nodes.iter().all(|node| !node.interactive));
        }
        assert_settings_inventory_path(&state, &inventory, at);
    }
}

fn display_page_with_disabled_connector() -> DesktopState {
    let mut state = desk_state();
    state.outputs[0] = rect(0, 0, 1280, 800);
    rehome_displays(&mut state);
    let mut disabled = state.displays[0].clone();
    disabled.name.push_str("-off");
    disabled.primary = false;
    disabled.mode = DisplayMode {
        width: 1024,
        height: 768,
        ..disabled.mode
    };
    disabled.modes = vec![disabled.mode];
    state.disabled_displays.push(disabled);
    open_settings_panel(migrate_state(state))
}

#[test]
fn display_page_selects_and_enables_connected_off_displays_without_touching_live_state() {
    let state = display_page_with_disabled_connector();
    let live = (
        state.displays.clone(),
        state.disabled_displays.clone(),
        state.outputs.clone(),
    );
    let saved = state.persistent_state.encode();
    let layout = settings_layout(settings_output(&state).unwrap().1).unwrap();
    let click = |state, rectangle| {
        let at = centre_of(rectangle);
        press_button_at(state, at.x, at.y, PRIMARY_POINTER_BUTTON)
    };
    let (state, action) = click(state, stepper_boxes(layout.selected).2);
    assert_eq!(action, DesktopAction::None);
    let settings = settings_state(&state).unwrap();
    assert_eq!(settings.selected, 1);
    assert_eq!(
        settings_display(&state, &settings, settings.selected)
            .unwrap()
            .name,
        live.1[0].name
    );
    assert_eq!(display_selection_label(&settings), "2 of 2 (Off)");
    let inventory = shell_ui_inventory(&state);
    validate_widget_inventory_payload(&inventory).unwrap();
    assert!(inventory.nodes_complete);
    let enabled = inventory
        .nodes
        .iter()
        .find(|node| node.label == "Enabled")
        .unwrap();
    assert_eq!(enabled.interaction.checked, Some(false));
    assert!(enabled.interaction.supports_press);
    assert!(ring_stops(&state)
        .iter()
        .any(|node| node.label == "Enabled"));
    let (state, _) = click(state, layout.enabled);
    assert!(settings_state(&state).unwrap().displays[1].enabled);
    let (state, _) = click(state, stepper_boxes(layout.selected).0);
    let (state, _) = click(state, layout.enabled);
    let (state, _) = click(state, stepper_boxes(layout.selected).2);
    let settings = settings_state(&state).unwrap();
    assert!(!settings.displays[0].enabled);
    assert!(settings.displays[1].enabled && settings.displays[1].primary);
    let inventory = shell_ui_inventory(&state);
    assert!(inventory.nodes_complete);
    let enabled = inventory
        .nodes
        .iter()
        .find(|node| node.label == "Enabled")
        .unwrap();
    assert_eq!(enabled.interaction.checked, Some(true));
    assert!(!enabled.interaction.supports_press);
    assert!(inventory
        .nodes
        .iter()
        .any(|node| node.label == "Keep at least one display on."));
    let (state, action) = click(state, layout.enabled);
    assert_eq!(action, DesktopAction::None);
    assert_eq!(settings_state(&state).unwrap().displays, settings.displays);
    assert_eq!(
        (
            state.displays.clone(),
            state.disabled_displays.clone(),
            state.outputs.clone()
        ),
        live
    );
    assert_eq!(state.persistent_state, saved);
    let (cancelled, action) = click(state.clone(), layout.close);
    assert_eq!(action, DesktopAction::None);
    assert!(settings_state(&cancelled).is_none());
    assert_eq!(cancelled.persistent_state, saved);
    assert_eq!(
        (
            cancelled.displays.clone(),
            cancelled.disabled_displays.clone(),
            cancelled.outputs.clone()
        ),
        live
    );
    let (_, action) = click(state, layout.apply);
    let displays = expect_configure_displays(&action).displays;
    assert_eq!(displays.len(), 2);
    assert_eq!(displays[0].name, live.0[0].name);
    assert!(!displays[0].enabled);
    assert_eq!(displays[1].name, live.1[0].name);
    assert!(displays[1].enabled && displays[1].primary);
}

#[test]
fn display_page_preview_paints_only_enabled_tiles_with_complete_draft_selection() {
    let mut state = display_page_with_disabled_connector();
    let first = state.displays[0].name.clone();
    let second = state.disabled_displays[0].name.clone();
    assert!(set_display_enabled(&mut state, &second, true));
    assert!(set_display_enabled(&mut state, &first, false));
    update_settings(&mut state, |settings| settings.selected = 1);
    let layout = settings_layout(settings_output(&state).unwrap().1).unwrap();
    let settings = settings_state(&state).unwrap();
    let mut expected = settings.clone();
    expected.connectors.remove(0);
    expected.displays.remove(0);
    expected.selected = 0;
    let grid = OutputGrid::of(&state, 0);
    let mut actual_scene = Vec::new();
    let mut expected_scene = Vec::new();
    push_settings_preview(&mut actual_scene, grid, &layout, &settings, false);
    push_settings_preview(&mut expected_scene, grid, &layout, &expected, false);
    assert!(!actual_scene.is_empty());
    assert_eq!(
        actual_scene, expected_scene,
        "an off draft was painted or selection used a filtered index"
    );
    let (mut state, _) = press_button_at(
        state,
        centre_of(layout.preview).x,
        centre_of(layout.preview).y,
        PRIMARY_POINTER_BUTTON,
    );
    assert_eq!(settings_state(&state).unwrap().selected, 1);
    update_settings(&mut state, |settings| settings.selected = 0);
    refresh_scene(&mut state);
    assert_eq!(
        settings_state(&state).unwrap().selected,
        0,
        "an off selection must survive without a tile"
    );
}

#[test]
fn display_page_enable_press_cannot_retarget_a_changed_connector_or_intent() {
    for mutation in 0..5 {
        let mut state = display_page_with_disabled_connector();
        let first = state.displays[0].name.clone();
        let second = state.disabled_displays[0].name.clone();
        assert!(set_display_enabled(&mut state, &second, true));
        let layout = settings_layout(settings_output(&state).unwrap().1).unwrap();
        let at = centre_of(layout.enabled);
        let (mut state, action) = pointer_down_button_at(state, at.x, at.y, PRIMARY_POINTER_BUTTON);
        assert_eq!(action, DesktopAction::None);
        match mutation {
            0 => update_settings(&mut state, |settings| settings.selected = 1),
            1 => {
                assert!(set_display_enabled(&mut state, &first, false));
            }
            2 => {
                update_settings(&mut state, |settings| {
                    settings.connectors.swap(0, 1);
                    settings.displays.swap(0, 1);
                });
            }
            3 => {
                let settings = open_settings(&state, 0).unwrap();
                update_generation_state(&mut state, |generation| {
                    generation.settings = Some(settings)
                });
            }
            _ => {
                state.disabled_displays[0].name.push_str("-replacement");
            }
        }
        let expected = settings_state(&state).unwrap().displays;
        refresh_scene(&mut state);
        let (state, action) = prompt_release_at(state, at);
        assert_eq!(action, DesktopAction::None);
        if let Some(settings) = settings_state(&state) {
            assert_eq!(
                settings.displays, expected,
                "a stale press edited a different connector or action"
            );
        }
    }
}

#[test]
fn display_page_saving_status_is_nonmodal_and_close_leaves_the_save_pending() {
    let mut state = display_page_with_disabled_connector();
    state.display_change = DisplayChange::Saving { id: 73 };
    let focused = state.focused_window;
    refresh_scene(&mut state);
    assert_eq!(state.focused_window, focused);
    assert!(!display_confirmation_visible(&state));
    let inventory = shell_ui_inventory(&state);
    validate_widget_inventory_payload(&inventory).unwrap();
    assert!(inventory.nodes_complete);
    let saving = inventory
        .nodes
        .iter()
        .find(|node| node.label == "Saving display settings…")
        .unwrap();
    assert!(!saving.interaction.interactive);
    for label in ["Apply", "Enabled"] {
        assert!(
            !inventory
                .nodes
                .iter()
                .find(|node| node.label == label)
                .unwrap()
                .interaction
                .supports_press
        );
    }
    assert!(!inventory
        .nodes
        .iter()
        .any(|node| node.label == "Keep" || node.label == "Revert"));
    let layout = settings_layout(settings_output(&state).unwrap().1).unwrap();
    let at = centre_of(layout.close);
    let (state, action) = press_button_at(state, at.x, at.y, PRIMARY_POINTER_BUTTON);
    assert_eq!(action, DesktopAction::None);
    assert!(settings_state(&state).is_none());
    assert_eq!(state.display_change, DisplayChange::Saving { id: 73 });
}
