fn display_trial_state() -> DesktopState {
    fix_keyboard_clock(seeddesk_core::clock::behaviour());
    let mut state = two_desk_state();
    state.display_change = DisplayChange::Pending {
        id: 7,
        remaining_millis: 15_000,
    };
    migrate_state(state)
}

fn display_key(state: DesktopState, evdev_code: u32) -> (DesktopState, DesktopAction, bool) {
    key_event(state, key_press(evdev_code))
}

#[test]
fn display_settings_inventory_exposes_the_trial_controls() {
    let mut state = open_settings_panel(two_desk_state());
    refresh_scene(&mut state);
    let inventory = shell_ui_inventory(&state);
    for label in ["Render scale", "Apply", "Close"] {
        assert!(
            inventory
                .nodes
                .iter()
                .any(|node| node.label == label && node.interaction.enabled),
            "missing {label}: {:?}",
            inventory
                .nodes
                .iter()
                .map(|node| (&node.label, &node.interaction))
                .collect::<Vec<_>>()
        );
    }
}

#[test]
fn display_apply_stages_bars_without_persisting_them() {
    let state = select_display(open_settings_panel(two_desk_state()), 1);
    let original = state.persistent_state.encode();
    let layout = settings_layout(desk_shell()).unwrap();
    let (state, _) = press_in(state, layout.display_bar);
    let (mut state, action) = press_in(state, layout.apply);
    let configured = expect_configure_displays(&action);
    assert_eq!(configured.timeout_seconds, 15);
    assert_eq!(state.persistent_state, original);
    assert_ne!(*configured.persistent_state, original);
    state.display_change = DisplayChange::Pending {
        id: 7,
        remaining_millis: 14_000,
    };
    state = migrate_state(state);
    assert!(!shell_outputs(&state)[1].bar);
    state.display_change = DisplayChange::Finished {
        id: 7,
        outcome: DisplayChangeOutcome::Reverted,
    };
    state = migrate_state(state);
    assert!(shell_outputs(&state)[1].bar);
    assert_eq!(state.persistent_state, original);
}

#[test]
fn display_confirmation_defaults_to_revert_and_requires_a_keep_choice() {
    let state = wake(display_trial_state(), 500_000);
    let (_, action, consumed) = display_key(state.clone(), 28);
    assert!(consumed);
    assert_eq!(
        action,
        DesktopAction::ResolveDisplayConfiguration { id: 7, keep: false }
    );
    let (state, action, _) = display_key(state, 15);
    assert_eq!(action, DesktopAction::None);
    let (_, action, consumed) = display_key(state, 28);
    assert!(consumed);
    assert_eq!(
        action,
        DesktopAction::ResolveDisplayConfiguration { id: 7, keep: true }
    );
    let (_, action, _) = display_key(display_trial_state(), ESCAPE_EVDEV_CODE);
    assert_eq!(
        action,
        DesktopAction::ResolveDisplayConfiguration { id: 7, keep: false }
    );
}

#[test]
fn display_confirmation_does_not_turn_an_apply_click_into_keep() {
    let state = display_trial_state();
    let keep = display_confirmation_layout(state.outputs[0]).2;
    let (_, action) = press_in(state, keep);
    assert_eq!(action, DesktopAction::None);
}

#[test]
fn display_confirmation_is_operable_on_each_output_including_a_hidden_bar() {
    let mut state = display_trial_state();
    let second = state.displays[1].name.clone();
    update_generation_state(&mut state, |generation| {
        generation.display_trial_bars = Some(BTreeSet::from([second]))
    });
    let state = wake(state, 500_000);
    assert_eq!(state.appearance.scene_plane, ScenePlane::Modal);
    assert!(!shell_outputs(&state)[1].bar);
    let inventory = shell_ui_inventory(&state);
    for label in ["Keep", "Revert"] {
        assert_eq!(
            inventory
                .nodes
                .iter()
                .filter(|node| node.label == label && node.interaction.enabled)
                .count(),
            state.outputs.len(),
            "each output exposes {label} to the diagnostic provider"
        );
    }
    for output in state.outputs.clone() {
        let (panel, revert, keep) = display_confirmation_layout(output);
        assert!(panel.x >= output.x && panel.right() <= output.right());
        assert!(panel.y >= output.y && panel.bottom() <= output.bottom());
        let (_, action) = press_in(state.clone(), keep);
        assert_eq!(
            action,
            DesktopAction::ResolveDisplayConfiguration { id: 7, keep: true }
        );
        let (_, action) = press_in(state.clone(), revert);
        assert_eq!(
            action,
            DesktopAction::ResolveDisplayConfiguration { id: 7, keep: false }
        );
    }
}

#[test]
fn display_confirmation_restores_without_extending_the_broker_deadline() {
    let mut state = display_trial_state();
    state.display_change = DisplayChange::Pending {
        id: 7,
        remaining_millis: 3_210,
    };
    let before = state.clone();
    let state = expect_restored(handle_request(
        BrokerRequest::Restore {
            state,
            repository_catalog: None,
        },
        &desktop_policy(),
    ));
    assert_eq!(state.display_change, before.display_change);
    assert!(display_confirmation_visible(&state));
    validate_migration(&before, &state).unwrap();
}

#[test]
fn display_expiry_asks_for_recovery_and_recovery_controls_wait() {
    let mut state = display_trial_state();
    state.display_change = DisplayChange::Pending {
        id: 7,
        remaining_millis: 0,
    };
    let (mut state, action) = expect_updated(handle_request(
        BrokerRequest::Event {
            state,
            event: DesktopEvent::Wake {
                elapsed_micros: 100_000,
            },
        },
        &desktop_policy(),
    ));
    assert_eq!(
        action,
        DesktopAction::ResolveDisplayConfiguration { id: 7, keep: false }
    );
    state.display_change = DisplayChange::Finished {
        id: 7,
        outcome: DisplayChangeOutcome::Recovered,
    };
    state = migrate_state(state);
    let (state, _, _) = display_key(state, 28);
    assert!(display_confirmation_visible(&state));
    let (state, _, _) = display_key(wake(state, 500_000), 28);
    assert!(!display_confirmation_visible(&state));
}

#[test]
fn a_display_trial_never_covers_the_lock_screen() {
    let mut state = display_trial_state();
    lock_desktop(&mut state);
    state = migrate_state(state);
    assert!(!display_confirmation_visible(&state));
    assert_eq!(state.appearance.scene_plane, ScenePlane::Exclusive);
    assert!(
        matches!(state.display_change, DisplayChange::Pending { .. }),
        "the broker retains recovery authority until it sees the exclusive state"
    );
}

#[test]
fn display_confirmation_fits_small_native_outputs() {
    let mut state = desk_state();
    state.outputs = vec![rect(0, 0, 480, 320)];
    rehome_displays(&mut state);
    state.display_change = DisplayChange::Pending {
        id: 7,
        remaining_millis: 15_000,
    };
    let before = state.clone();
    let state = migrate_state(state);
    validate_migration(&before, &state).unwrap();
    let (_, revert, keep) = display_confirmation_layout(state.outputs[0]);
    assert!(keep.right() <= 480 && revert.bottom() <= 320);
}

#[test]
fn display_confirmation_releases_client_focus_and_keep_restores_it() {
    let mut state = two_desk_state();
    let focused = state.focused_window;
    assert!(focused.is_some());
    state.display_change = DisplayChange::Pending {
        id: 7,
        remaining_millis: 15_000,
    };
    let mut state = migrate_state(state);
    assert_eq!(state.focused_window, None);
    state.display_change = DisplayChange::Finished {
        id: 7,
        outcome: DisplayChangeOutcome::Kept,
    };
    let state = migrate_state(state);
    assert_eq!(state.focused_window, focused);
}

#[test]
fn saving_display_configuration_releases_input_but_retains_pending_work() {
    let mut state = two_desk_state();
    let focused = state.focused_window;
    state.display_change = DisplayChange::Pending {
        id: 7,
        remaining_millis: 15_000,
    };
    let mut state = migrate_state(state);
    assert_eq!(state.focused_window, None);
    state.display_change = DisplayChange::Saving { id: 7 };
    let state = migrate_state(state);
    assert_eq!(state.focused_window, focused);
    assert!(!display_confirmation_visible(&state));
    let route = InteractionRoute::of(&state);
    assert_eq!(route.keyboard(), InteractionOwner::Shell);
    assert_eq!(route.pointer(), InteractionOwner::Shell);
    assert_eq!(display_expiry_action(&state), DesktopAction::None);
    let (_, action, consumed) = display_key(state.clone(), 47);
    assert_eq!(action, DesktopAction::None);
    assert!(!consumed, "saving consumed ordinary application typing");
    let inventory = shell_ui_inventory(&state);
    assert!(!inventory
        .nodes
        .iter()
        .any(|node| { node.role == "dialog" && node.label == "Display confirmation" }));
    for scope in inventory.nodes.iter().filter(|node| node.role == "output") {
        let Some(WidgetValue::Scope {
            work: Some(work),
            modal,
            ..
        }) = &scope.value
        else {
            panic!("a complete output must retain its pending save work");
        };
        assert!(modal.is_none());
        assert_eq!(work.identity, "7");
        assert_eq!(
            work.state,
            seeddesk_core::widget_inspection::WidgetWorkState::Pending
        );
    }
    let mut failed = state;
    failed.display_change = DisplayChange::Finished {
        id: 7,
        outcome: DisplayChangeOutcome::SaveFailed,
    };
    let failed = migrate_state(failed);
    assert!(display_confirmation_visible(&failed));
}

/// Turns one connector on or off in the open panel, as its own row does.
fn set_display_enabled(state: &mut DesktopState, connector: &str, enabled: bool) -> bool {
    let index = settings_state(state)
        .unwrap()
        .connectors
        .iter()
        .position(|name| name == connector)
        .unwrap();
    edit_open_settings(state, index, DisplayEdit::Enabled(enabled))
}

#[test]
fn connected_display_enable_drafts_keep_identity_and_one_usable_output() {
    let mut state = open_settings_panel(two_desk_state());
    let original = state.persistent_state.encode();
    let first = state.displays[0].name.clone();
    let second = state.displays[1].name.clone();
    assert!(set_display_enabled(&mut state, &first, false));
    assert!(!set_display_enabled(&mut state, &second, false));
    let settings = settings_state(&state).unwrap();
    let preview = enabled_pending_rectangles(&settings.displays);
    assert_eq!(preview.len(), 1);
    assert_eq!(
        preview[0].0, 1,
        "preview lost the complete connector draft index"
    );
    let requested = applicable_configuration(&state, &settings).unwrap();
    assert!(
        !requested
            .iter()
            .find(|slot| slot.name == first)
            .unwrap()
            .enabled
    );
    assert!(
        requested
            .iter()
            .find(|slot| slot.name == second)
            .unwrap()
            .primary
    );
    assert_eq!(
        state.persistent_state, original,
        "editing wrote preferences"
    );
    // Simulate the canonical active/disabled inventory after Keep. The active
    // output list remains aligned while the editor can select the other one.
    let mut disabled = state.displays.remove(0);
    disabled.primary = false;
    state.displays[0].primary = true;
    state.disabled_displays.push(disabled);
    state.outputs.remove(0);
    state.outputs[0].x = 0;
    update_generation_state(&mut state, |generation| generation.settings = None);
    let settings = open_settings(&state, 0).unwrap();
    assert_eq!(settings.connectors, [second.clone(), first.clone()]);
    assert_eq!(settings_display(&state, &settings, 1).unwrap().name, first);
    update_generation_state(&mut state, |generation| {
        generation.settings = Some(settings)
    });
    assert!(set_display_enabled(&mut state, &first, true));
    assert!(set_display_enabled(&mut state, &second, false));
    let requested = applicable_configuration(&state, &settings_state(&state).unwrap()).unwrap();
    assert!(
        requested
            .iter()
            .find(|slot| slot.name == first)
            .unwrap()
            .enabled
    );
    assert!(
        !requested
            .iter()
            .find(|slot| slot.name == second)
            .unwrap()
            .enabled
    );
    state.display_change = DisplayChange::Saving { id: 8 };
    assert!(applicable_configuration(&state, &settings_state(&state).unwrap()).is_none());
    assert!(!set_display_enabled(&mut state, &second, true));
}

#[test]
fn display_controls_do_not_count_elapsed_time_before_they_appeared() {
    let state = display_trial_state();
    let (state, _) = expect_updated(handle_request(
        BrokerRequest::Event {
            state,
            event: DesktopEvent::Wake {
                elapsed_micros: 10_000_000,
            },
        },
        &desktop_policy(),
    ));
    let keep = display_confirmation_layout(state.outputs[0]).2;
    let (_, action) = press_in(state, keep);
    assert_eq!(
        action,
        DesktopAction::None,
        "a delayed old wake cannot authorize a new control"
    );
}

#[test]
fn display_inventory_follows_the_actual_keyboard_receiver_on_every_output() {
    let state = display_trial_state();
    let check = |state: &DesktopState, keep: bool, enabled: bool| {
        let inventory = shell_ui_inventory(state);
        validate_widget_inventory_payload(&inventory).unwrap();
        for (label, focused) in [("Revert", !keep), ("Keep", keep)] {
            let controls = inventory
                .nodes
                .iter()
                .filter(|node| node.role == "button" && node.label == label)
                .collect::<Vec<_>>();
            assert_eq!(controls.len(), state.outputs.len());
            for control in controls {
                assert_eq!(control.interaction.focused, Some(focused));
                assert_eq!(control.interaction.enabled, enabled);
            }
        }
    };
    check(&state, false, false);
    let state = wake(state, 500_000);
    check(&state, false, true);
    let (state, action, consumed) = display_key(state, 15);
    assert!(consumed);
    assert_eq!(action, DesktopAction::None);
    check(&state, true, true);
    let (_, action, consumed) = display_key(state, 28);
    assert!(consumed);
    assert_eq!(
        action,
        DesktopAction::ResolveDisplayConfiguration { id: 7, keep: true }
    );
}

#[test]
fn a_finished_display_notice_exposes_only_its_close_keyboard_receiver() {
    let mut state = display_trial_state();
    state.display_change = DisplayChange::Finished {
        id: 7,
        outcome: DisplayChangeOutcome::Reverted,
    };
    let state = wake(migrate_state(state), 500_000);
    let inventory = shell_ui_inventory(&state);
    let close = inventory
        .nodes
        .iter()
        .filter(|node| node.role == "button" && node.label == "Close")
        .collect::<Vec<_>>();
    assert_eq!(close.len(), state.outputs.len());
    assert!(close
        .iter()
        .all(|node| { node.interaction.focused == Some(true) && node.interaction.enabled }));
    assert!(!inventory.nodes.iter().any(|node| node.label == "Keep"));
    let (state, action, consumed) = display_key(state, 28);
    assert!(consumed);
    assert_eq!(action, DesktopAction::None);
    assert!(!display_confirmation_visible(&state));
    assert!(!shell_ui_inventory(&state)
        .nodes
        .iter()
        .any(|node| node.label == "Display confirmation"));
}

#[test]
fn display_focus_cannot_be_borrowed_by_a_foreign_control_or_hidden_prompt() {
    let mut state = wake(display_trial_state(), 500_000);
    let (_, revert, keep) = display_confirmation_layout(state.outputs[0]);
    let node = widget_node(
        "Keep",
        "button",
        true,
        keep,
        vec![DISPLAY_CONFIRMATION_DRAW.source()],
    );
    assert_eq!(
        display_confirmation_control_focus(&state, &node),
        Some(false)
    );
    let mut foreign = node.clone();
    foreign.sources.clear();
    assert_eq!(display_confirmation_control_focus(&state, &foreign), None);
    foreign = node.clone();
    foreign.region = WidgetRegion::logical(revert);
    assert_eq!(display_confirmation_control_focus(&state, &foreign), None);
    foreign = node.clone();
    foreign.label = "Close".into();
    assert_eq!(display_confirmation_control_focus(&state, &foreign), None);
    lock_desktop(&mut state);
    assert_eq!(display_confirmation_control_focus(&state, &node), None);
}

#[test]
fn display_confirmation_focus_yields_to_inspection_and_returns_after_it() {
    let mut state = wake(display_trial_state(), 500_000);
    let focused_revert = |state: &DesktopState, focused| {
        let inventory = shell_ui_inventory(state);
        let controls = inventory
            .nodes
            .iter()
            .filter(|node| node.role == "button" && node.label == "Revert")
            .collect::<Vec<_>>();
        assert_eq!(controls.len(), state.outputs.len());
        assert!(controls
            .iter()
            .all(|node| node.interaction.focused == Some(focused)));
    };
    focused_revert(&state, true);
    begin_widget_picker(&mut state, 901);
    assert_eq!(
        InteractionRoute::of(&state).keyboard(),
        InteractionOwner::WidgetPicker
    );
    focused_revert(&state, false);
    let (state, action, consumed) = display_key(state, ESCAPE_EVDEV_CODE);
    assert!(consumed);
    assert!(!matches!(
        action,
        DesktopAction::ResolveDisplayConfiguration { .. }
    ));
    assert!(matches!(
        state.display_change,
        DisplayChange::Pending { id: 7, .. }
    ));
    focused_revert(&state, true);
}

fn prompt_release_at(state: DesktopState, at: Point) -> (DesktopState, DesktopAction) {
    pointer_event(state, pointer_up_event(PRIMARY_POINTER_BUTTON, at))
}

#[test]
fn display_confirmation_buttons_require_the_same_prompt_and_release_target() {
    for keep_chosen in [false, true] {
        for outside in [false, true] {
            let state = wake(display_trial_state(), 500_000);
            let (_, revert, keep) = display_confirmation_layout(state.outputs[0]);
            let start = center_of(if keep_chosen { keep } else { revert });
            let (state, action) =
                pointer_down_button_at(state, start.x, start.y, PRIMARY_POINTER_BUTTON);
            assert_eq!(action, DesktopAction::None);
            let end = if outside {
                Point { x: 1.0, y: 1.0 }
            } else {
                center_of(if keep_chosen { revert } else { keep })
            };
            let (state, action) = prompt_release_at(state, end);
            assert_eq!(action, DesktopAction::None);
            assert_eq!(prompt_release_at(state, start).1, DesktopAction::None);
        }
    }
    for mutation in 0..5 {
        let state = wake(display_trial_state(), 500_000);
        let start = center_of(display_confirmation_layout(state.outputs[0]).2);
        let (mut state, _) =
            pointer_down_button_at(state, start.x, start.y, PRIMARY_POINTER_BUTTON);
        match mutation {
            0 => {
                state.display_change = DisplayChange::Pending {
                    id: 8,
                    remaining_millis: 15_000,
                }
            }
            1 => {
                state.display_change = DisplayChange::Finished {
                    id: 7,
                    outcome: DisplayChangeOutcome::Reverted,
                }
            }
            2 => {
                state.displays.swap(0, 1);
                state.outputs.swap(0, 1);
            }
            3 => {
                lock_desktop(&mut state);
            }
            _ => state.display_change = DisplayChange::Idle,
        }
        refresh_scene(&mut state);
        assert_eq!(prompt_release_at(state, start).1, DesktopAction::None);
    }
    let state = display_trial_state();
    let start = center_of(display_confirmation_layout(state.outputs[0]).2);
    let (state, _) = pointer_down_button_at(state, start.x, start.y, PRIMARY_POINTER_BUTTON);
    let (state, action) = prompt_release_at(wake(state, 500_000), start);
    assert_eq!(
        action,
        DesktopAction::None,
        "a shield-time press never becomes Keep"
    );
    let (state, _) = pointer_down_button_at(state, start.x, start.y, PRIMARY_POINTER_BUTTON);
    let (state, action) = prompt_release_at(state, start);
    assert_eq!(
        action,
        DesktopAction::ResolveDisplayConfiguration { id: 7, keep: true }
    );
    assert_eq!(prompt_release_at(state, start).1, DesktopAction::None);
    let mut state = display_trial_state();
    state.display_change = DisplayChange::Finished {
        id: 7,
        outcome: DisplayChangeOutcome::Reverted,
    };
    refresh_scene(&mut state);
    let state = wake(state, 500_000);
    let close = center_of(display_confirmation_layout(state.outputs[0]).1);
    let (state, action) = pointer_down_button_at(state, close.x, close.y, PRIMARY_POINTER_BUTTON);
    assert_eq!(action, DesktopAction::None);
    assert!(display_confirmation_visible(&state));
    let (state, _) = prompt_release_at(state, close);
    assert!(!display_confirmation_visible(&state));
}
