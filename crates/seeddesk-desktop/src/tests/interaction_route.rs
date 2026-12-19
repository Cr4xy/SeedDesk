/// The process inspector over empty space keeps the whole veil intact,
/// with the framed window and bar underneath for the blur to sample.
fn process_picker_over_desktop() -> DesktopState {
    let mut state = framed_state();
    state.pointer = Point {
        x: 1020.0,
        y: 600.0,
    };
    let (state, _) = pointer_event(
        state,
        DesktopEvent::WindowProcessPickRequested {
            picker: 302,
            purpose: WindowPickPurpose::FindProcess,
        },
    );
    assert!(generation_state(&state)
        .widget_picker
        .as_ref()
        .is_some_and(
            |picker| picker.purpose == DesktopPickerPurpose::WindowProcess
                && picker.window.is_none()
        ));
    state
}

pub(crate) fn interaction_underlay(kind: &str) -> DesktopState {
    let mut state = ticked_desk_state();
    let output_bounds = state.outputs[0];
    match kind {
        "clock" => open_time_settings(&mut state, 0, false),
        "calendar settings" => open_time_settings(&mut state, 0, true),
        "calendar" => state = open_calendar_panel(state),
        "menu" => open_start_menu(&mut state, 0),
        "print" => {
            printing_begin(&mut state, printing_request());
        }
        "shortcut" => update_generation_state(&mut state, |g| {
            g.application_shortcuts.prompt = Some(ShortcutPrompt {
                application: "fixture".into(),
                output: 0,
                output_bounds,
                session: None,
                assignments: vec![crate::global_shortcuts::Assignment {
                    application: "fixture".into(),
                    id: "action".into(),
                    description: "Action".into(),
                    trigger: None,
                    enabled: true,
                    revoked: false,
                }],
                displaced: Vec::new(),
                selected: 0,
                capture: false,
                message: String::new(),
                candidate: None,
                ready_micros: 0,
                pressed: None,
                desktop: None,
                desktop_displaced: None,
            });
        }),
        "display" => state = display_trial_state(),
        "shutdown" => state = shutdown_confirmation(click_focus_state()),
        "consent" => update_generation_state(&mut state, |g| {
            g.portal_picker = Some(PortalPicker {
                remember: Default::default(),
                additional_selected: Vec::new(),
                broker_request: 41,
                request_handle: "/org/freedesktop/portal/desktop/request/1_2/screenshot".into(),
                application_id: "trusted-browser".into(),
                application_instance: DesktopApplicationInstance::Launch { serial: 7 },
                origin: Some(asking_program("/usr/bin/example", 4242)),
                purpose: PortalPickerPurpose::Screenshot,
                allowed_types: portal::SOURCE_MONITOR | portal::SOURCE_WINDOW,
                cursor_mode: portal::CURSOR_HIDDEN,
                first_source: 0,
                selected: None,
            });
        }),
        _ => panic!("unknown underlay {kind}"),
    }
    refresh_scene(&mut state);
    // A question shown directly settles before it takes a local key or press.
    settle_portal_question_for_test(&state);
    state
}

fn interaction_underlay_value(state: &DesktopState, kind: &str) -> serde_json::Value {
    let g = owned_generation_state(state);
    match kind {
        "clock" | "calendar settings" => serde_json::to_value(g.time_settings).unwrap(),
        "calendar" => serde_json::to_value(g.calendar).unwrap(),
        "menu" => serde_json::Value::String(format!("{:?}", menu_session())),
        "print" => serde_json::to_value(g.portal_print).unwrap(),
        "shortcut" => serde_json::to_value(g.application_shortcuts.prompt).unwrap(),
        "display" => serde_json::to_value(&state.display_change).unwrap(),
        "shutdown" => serde_json::to_value(g.shutdown).unwrap(),
        "consent" => serde_json::to_value(g.portal_picker).unwrap(),
        _ => unreachable!(),
    }
}

#[test]
fn interaction_route_picker_owns_confirmation_over_every_admitted_panel() {
    for kind in [
        "clock",
        "calendar settings",
        "calendar",
        "menu",
        "print",
        "shortcut",
        "display",
        "shutdown",
        "consent",
    ] {
        for key in [RETURN_EVDEV_CODE, ESCAPE_EVDEV_CODE] {
            let state = interaction_underlay(kind);
            let before = interaction_underlay_value(&state, kind);
            let preferences = state.persistent_state.encode();
            let (state, _) =
                pointer_event(state, DesktopEvent::WidgetPickRequested { picker: 301 });
            assert_eq!(
                InteractionRoute::of(&state).keyboard(),
                InteractionOwner::WidgetPicker,
                "{kind}"
            );
            assert_eq!(
                InteractionRoute::of(&state).pointer(),
                InteractionOwner::WidgetPicker,
                "{kind}"
            );
            assert_eq!(state.appearance.cursor, widget_crosshair_cursor(), "{kind}");
            assert_eq!(
                state.appearance.scene_plane,
                if kind == "consent" {
                    ScenePlane::Exclusive
                } else {
                    ScenePlane::Inspection
                }
            );
            let (state, action, consumed) = press_key(state, MOD_NONE, key);
            assert!(consumed, "{kind}");
            match action {
                DesktopAction::CompleteWidgetPick {
                    picker: 301,
                    selection,
                } => {
                    assert_eq!(selection.is_some(), key == RETURN_EVDEV_CODE, "{kind}");
                }
                other => panic!("{kind}: the underlying panel answered inspection: {other:?}"),
            }
            assert!(generation_state(&state).widget_picker.is_none());
            assert_eq!(interaction_underlay_value(&state, kind), before, "{kind}");
            assert_eq!(state.persistent_state, preferences, "{kind}");
        }
    }
}

#[test]
fn interaction_route_retiring_inspection_cannot_complete_an_underlying_press() {
    let mut state = interaction_underlay("clock");
    let (_, _, rows) = time_settings_layout(&state).unwrap();
    let row = rows[1];
    state.pointer = pt(
        f64::from(row.x + row.width / 2),
        f64::from(row.y + row.height / 2),
    );
    let preferences = state.persistent_state.encode();
    let position = state.pointer;
    let (state, _) = pointer_event(state, pointer_down_event(PRIMARY_POINTER_BUTTON, position));
    assert!(SHELL_BUTTONS.with(|buttons| buttons.borrow().armed().is_some()));
    let (state, _) = pointer_event(state, DesktopEvent::WidgetPickRequested { picker: 302 });
    assert!(SHELL_BUTTONS.with(|buttons| buttons.borrow().armed().is_none()));
    let (state, _) = pointer_event(state, DesktopEvent::WidgetPickCancelled { picker: 302 });
    let (state, action) = pointer_event(state, pointer_up_event(PRIMARY_POINTER_BUTTON, position));
    assert_eq!(action, DesktopAction::None);
    assert_eq!(state.persistent_state, preferences);
}

#[test]
fn interaction_route_a_covered_menu_loses_repeat_without_losing_its_query() {
    let state = hold(interaction_underlay("menu"), 30, Some('a'));
    assert!(held_key().is_some());
    let query = menu_session().query().to_owned();
    let (state, _) = pointer_event(state, DesktopEvent::WidgetPickRequested { picker: 303 });
    assert!(held_key().is_none());
    let state = wake(state, repeat_delay_micros());
    assert_eq!(menu_session().query(), query);
    let (state, _) = pointer_event(state, DesktopEvent::WidgetPickCancelled { picker: 303 });
    let _state = wake(state, repeat_interval_micros());
    assert!(held_key().is_none());
    assert_eq!(menu_session().query(), query);
}

#[test]
fn interaction_route_reopening_a_menu_does_not_resurrect_a_held_key() {
    let mut state = hold(interaction_underlay("menu"), 30, Some('a'));
    open_start_menu(&mut state, 0);
    assert!(held_key().is_none());
    let _state = wake(state, repeat_delay_micros());
    assert!(menu_session().query().is_empty());
}

#[test]
fn interaction_route_inspection_preserves_hard_shutdown_and_broker_owned_keys() {
    for kind in ["clock", "print", "display", "shutdown", "consent"] {
        let (state, _) = pointer_event(
            interaction_underlay(kind),
            DesktopEvent::WidgetPickRequested { picker: 304 },
        );
        let (state, action, consumed) =
            key_event(state, key_press(RETURN_EVDEV_CODE).broker_owned());
        assert_eq!(action, DesktopAction::None);
        assert!(!consumed);
        assert!(generation_state(&state).widget_picker.is_some());
        let (_, action, consumed) =
            shutdown_chord(with_shutdown_shortcut(state, ShutdownShortcut::Immediate));
        assert!(consumed);
        assert_eq!(
            action,
            DesktopAction::SessionDirective {
                directive: SessionDirective::PowerOff
            }
        );
    }
}

#[test]
fn interaction_route_inspection_preserves_consent_and_authentication_capture_boundaries() {
    let (state, _) = pointer_event(
        interaction_underlay("consent"),
        DesktopEvent::WidgetPickRequested { picker: 305 },
    );
    assert_eq!(state.appearance.scene_plane, ScenePlane::Exclusive);
    assert_eq!(state.capture_scene_plane, ScenePlane::Modal);
    assert!(state
        .scene
        .iter()
        .any(|element| element.rgba == portal_veil_rgba()));
    assert!(state
        .capture_scene
        .iter()
        .all(|element| element.rgba != portal_veil_rgba()));

    let mut state = desk_state();
    open_polkit_prompt(&mut state, 801, 91);
    refresh_scene(&mut state);
    let (state, action) = pointer_event(state, DesktopEvent::WidgetPickRequested { picker: 306 });
    assert_eq!(
        action,
        DesktopAction::CompleteWidgetPick {
            picker: 306,
            selection: None
        }
    );
    assert_eq!(
        InteractionRoute::of(&state).keyboard(),
        InteractionOwner::Authentication
    );
    assert_eq!(state.appearance.scene_plane, ScenePlane::Modal);
    assert_eq!(state.capture_scene_plane, ScenePlane::Chrome);
    assert!(state
        .capture_scene
        .iter()
        .all(|element| element.rgba != panel_rgba()));
}

#[test]
fn interaction_route_picker_owns_motion_wheel_and_both_button_halves() {
    for kind in [
        "clock", "calendar", "menu", "print", "shortcut", "display", "shutdown", "consent",
    ] {
        for button in [PRIMARY_POINTER_BUTTON, SECONDARY_POINTER_BUTTON] {
            let state = interaction_underlay(kind);
            let before = interaction_underlay_value(&state, kind);
            let preferences = state.persistent_state.encode();
            let (state, _) =
                pointer_event(state, DesktopEvent::WidgetPickRequested { picker: 307 });
            let position = state.pointer;
            let (state, _) = pointer_event(state, DesktopEvent::PointerMotion { position });
            let (state, action) =
                pointer_event(state, DesktopEvent::PointerAxis { vertical: -1.0 });
            assert_eq!(action, DesktopAction::None, "{kind}");
            assert_eq!(interaction_underlay_value(&state, kind), before, "{kind}");
            let (state, down) = pointer_event(state, pointer_down_event(button, position));
            let (state, up) = pointer_event(state, pointer_up_event(button, position));
            if button == PRIMARY_POINTER_BUTTON {
                assert_eq!(down, DesktopAction::None, "{kind}");
                assert!(
                    matches!(
                        up,
                        DesktopAction::CompleteWidgetPick {
                            picker: 307,
                            selection: Some(_)
                        }
                    ),
                    "{kind}: {up:?}"
                );
            } else {
                assert_eq!(
                    down,
                    DesktopAction::CompleteWidgetPick {
                        picker: 307,
                        selection: None
                    },
                    "{kind}"
                );
                assert_eq!(up, DesktopAction::None, "{kind}");
            }
            assert_eq!(interaction_underlay_value(&state, kind), before, "{kind}");
            assert_eq!(state.persistent_state, preferences, "{kind}");
        }
    }
}

#[test]
fn interaction_route_nonmodal_print_keeps_regional_pointer_and_separate_keyboard_claims() {
    let mut state = desk_state();
    let mut request = printing_request();
    request.modal = false;
    printing_begin(&mut state, request);
    settle_portal_question_for_test(&state);
    let panel = print_pointer_region(&state).unwrap();
    state.pointer = center_of(panel);
    assert_eq!(
        InteractionRoute::of(&state).pointer(),
        InteractionOwner::Print
    );
    assert_eq!(
        InteractionRoute::of(&state).keyboard(),
        InteractionOwner::Print
    );
    let position = Point { x: 5.0, y: 5.0 };
    let (state, _) = pointer_event(state, pointer_down_event(PRIMARY_POINTER_BUTTON, position));
    assert!(generation_state(&state).portal_print.is_some());
    assert!(
        !generation_state(&state)
            .portal_print
            .as_ref()
            .unwrap()
            .keyboard_active
    );
    assert_eq!(
        InteractionRoute::of(&state).pointer(),
        InteractionOwner::Shell
    );
    assert_eq!(
        InteractionRoute::of(&state).keyboard(),
        InteractionOwner::Shell
    );
}

#[test]
fn interaction_route_volume_repeat_remains_global_across_inspection() {
    machine_at(50, false);
    let (state, _, consumed) = press_key(
        interaction_underlay("clock"),
        MOD_NONE,
        VOLUME_UP_EVDEV_CODE,
    );
    assert!(consumed);
    assert_eq!(held_key().unwrap().place, RepeatPlace::Volume);
    let (state, _) = pointer_event(state, DesktopEvent::WidgetPickRequested { picker: 308 });
    assert_eq!(held_key().unwrap().place, RepeatPlace::Volume);
    let state = wake(state, repeat_delay_micros());
    assert!(generation_state(&state).widget_picker.is_some());
    let _state = let_go(state, VOLUME_UP_EVDEV_CODE);
    assert!(held_key().is_none());
}

#[test]
fn interaction_route_shortcut_prompts_keep_machine_keys_and_lock_available() {
    struct ClearSettling;
    impl Drop for ClearSettling {
        fn drop(&mut self) {
            seeddesk_ui::appearance::settle_targets(None);
        }
    }
    let _clear = ClearSettling;
    for capture in [false, true] {
        for settling in [false, true] {
            let mut state = interaction_underlay("shortcut");
            update_generation_state(&mut state, |g| {
                g.application_shortcuts.prompt.as_mut().unwrap().capture = capture;
            });
            let prompt = generation_state(&state)
                .application_shortcuts
                .prompt
                .clone();
            seeddesk_ui::appearance::settle_targets(
                settling.then(|| {
                    seeddesk_core::clock::behaviour() + std::time::Duration::from_secs(30)
                }),
            );
            machine_at(50, false);
            let (state, _, consumed) = press_key(state, MOD_NONE, VOLUME_UP_EVDEV_CODE);
            assert!(consumed);
            assert!(
                sound::reading().unwrap().percent > 50,
                "capture={capture}, settling={settling}"
            );
            assert!(generation_state(&state)
                .application_shortcuts
                .held
                .contains(&VOLUME_UP_EVDEV_CODE));
            let (state, _, consumed) = key_event(state, key_press(VOLUME_UP_EVDEV_CODE).released());
            assert!(
                !consumed,
                "a release remains available for a prior client press"
            );
            assert!(!generation_state(&state)
                .application_shortcuts
                .held
                .contains(&VOLUME_UP_EVDEV_CODE));
            let (state, _, consumed) = press_media_key(state, PLAY_PAUSE_EVDEV_CODE);
            assert!(consumed);
            assert_eq!(media::asked_for(), vec![media::Transport::PlayPause]);
            assert_eq!(
                generation_state(&state).application_shortcuts.prompt,
                prompt
            );
            let (_, action, consumed) = shutdown_chord(with_shutdown_shortcut(
                state.clone(),
                ShutdownShortcut::Immediate,
            ));
            assert!(consumed);
            assert_eq!(
                action,
                DesktopAction::SessionDirective {
                    directive: SessionDirective::PowerOff
                }
            );
            let (state, _, consumed) = press_key(state, MOD_SUPER, LOCK_EVDEV_CODE);
            assert!(consumed);
            assert!(generation_state(&state).locked());
            seeddesk_ui::appearance::settle_targets(None);
        }
    }
}

#[test]
fn interaction_route_portal_release_retires_the_owner_that_closed_on_press() {
    let mut state = interaction_underlay("consent");
    let cancel = portal_picker_layout(
        &state,
        generation_state(&state).portal_picker.as_ref().unwrap(),
    )
    .unwrap()
    .cancel;
    state.pointer = center_of(cancel);
    let position = state.pointer;
    let (state, _) = pointer_event(state, pointer_down_event(PRIMARY_POINTER_BUTTON, position));
    assert!(generation_state(&state).portal_picker.is_none());
    assert!(generation_state(&state)
        .portal_pointer_buttons
        .contains(&PRIMARY_POINTER_BUTTON));
    let (state, action) = pointer_event(
        state,
        pointer_up_event(PRIMARY_POINTER_BUTTON, Point { x: 5.0, y: 5.0 }),
    );
    assert_eq!(action, DesktopAction::None);
    assert!(generation_state(&state).portal_pointer_buttons.is_empty());
}

#[test]
fn interaction_route_running_shutdown_leaves_client_keys_with_a_retained_shortcut_prompt() {
    let mut state = interaction_underlay("shortcut");
    let prompt = generation_state(&state)
        .application_shortcuts
        .prompt
        .clone();
    let output = shell(state.outputs[0]);
    begin_shutdown_confirmation(&mut state, output, SessionDirective::PowerOff);
    confirm_shutdown(&mut state);
    refresh_scene(&mut state);
    assert!(matches!(
        generation_state(&state).shutdown,
        Some(ShutdownState::Running(_))
    ));
    assert_eq!(
        generation_state(&state).application_shortcuts.prompt,
        prompt
    );
    assert!(shortcut_prompt_layout(&state).is_none());
    assert_eq!(
        InteractionRoute::of(&state).keyboard(),
        InteractionOwner::Shell
    );
    assert_eq!(
        InteractionRoute::of(&state).pointer(),
        InteractionOwner::Shell
    );
    assert_eq!(state.appearance.scene_plane, ScenePlane::Chrome);
    let (action, consumed) = handle_key(&mut state, key_press(RETURN_EVDEV_CODE), None);
    assert!(
        !consumed,
        "the focused client's save dialog owns ordinary keys"
    );
    assert_eq!(action, DesktopAction::None);
    assert_eq!(
        generation_state(&state).application_shortcuts.prompt,
        prompt
    );
    let (state, action, consumed) = press_key(state, MOD_NONE, RETURN_EVDEV_CODE);
    assert!(!consumed);
    assert_eq!(
        action,
        DesktopAction::SetEndSessionPhase {
            transaction: 1,
            phase: EndSessionPhase::Query,
        }
    );
    assert!(
        generation_state(&state)
            .application_shortcuts
            .prompt
            .is_none(),
        "normal request settlement retires a prompt blocked by shutdown"
    );
}

#[test]
fn interaction_route_modal_states_draw_the_keyboard_while_inspection_tools_put_it_away() {
    reset_onscreen_keyboard();

    let assert_modal_with_keyboard = |label: &str, mut state: DesktopState| {
        assert_eq!(
            InteractionRoute::of(&state).keyboard(),
            InteractionOwner::Shell,
            "{label}"
        );
        update_generation_state(&mut state, |g| g.onscreen_keyboard_visible = false);
        refresh_scene(&mut state);
        assert_eq!(state.appearance.scene_plane, ScenePlane::Modal, "{label}");
        assert!(keyboard_presentation(&state).panel.is_none(), "{label}");
        let without_keyboard = state.scene.clone();

        update_generation_state(&mut state, |g| g.onscreen_keyboard_visible = true);
        refresh_scene(&mut state);
        assert_eq!(state.appearance.scene_plane, ScenePlane::Modal, "{label}");
        assert_eq!(
            InteractionRoute::of(&state).keyboard(),
            InteractionOwner::Shell,
            "{label}"
        );
        let panel = keyboard_presentation(&state)
            .panel
            .expect("keyboard panel stands on Modal while the shell holds the keyboard");
        let panel_center = center_of(panel.panel);
        assert!(
            state
                .scene
                .iter()
                .any(|e| e.pointer_opaque && e.rectangle.contains(panel_center)),
            "{label}: the keyboard panel must draw pointer-opaque ground on Modal"
        );
        assert_ne!(
            state.scene, without_keyboard,
            "{label}: toggling the keyboard on must draw its panel"
        );
    };

    {
        let camera = crate::camera::stand_in(one_running_camera());
        reset_camera_awareness();
        reset_camera_awareness_view();
        let state = desk_state();
        assert_modal_with_keyboard("running camera", state);
        drop(camera);
        reset_camera_awareness();
        reset_camera_awareness_view();
    }

    {
        let mut state = click_focus_state();
        state.windows[0].client_connection = 1;
        let id = state.windows[0].id;
        state.focused_window = Some(id);
        state.keyboard_delivery_state = seeddesk_core::desktop_protocol::KeyboardDeliveryState {
            epoch: 1,
            requests: vec![seeddesk_core::desktop_protocol::KeyboardDeliveryRequest {
                id: 7,
                owner: seeddesk_core::desktop_protocol::KeyboardDeliveryOwner {
                    instance: state.windows[0].application_instance,
                    connection: 1,
                },
                window: id,
                protocol:
                    seeddesk_core::desktop_protocol::KeyboardDeliveryProtocol::ShortcutsInhibit,
                focused: true,
                available: true,
            }],
            ..Default::default()
        };
        settle_keyboard_capture(&mut state);
        assert_modal_with_keyboard("keyboard capture request", state);
    }

    {
        let mut state = color_fixture();
        update_generation_state(&mut state, |g| {
            g.portal_color.as_mut().unwrap().keyboard_active = false;
        });
        state.pointer = Point { x: 10.0, y: 900.0 };
        assert_modal_with_keyboard("unfocused color question", state);
    }

    {
        let mut state = desk_state();
        open_switcher(&mut state, false);
        assert!(switcher_panel(&state).is_some());
        assert_modal_with_keyboard("switcher", state);
    }

    {
        reset_portal_indicators();
        let mut state = desk_state();
        attach_portal_monitor_share(
            &mut state,
            "/org/freedesktop/portal/desktop/session/1_2/modal-keyboard",
            93,
            1,
        );
        synchronize_portal_indicators(&state);
        assert!(!portal_indicator_rows(&state).is_empty());
        assert_modal_with_keyboard("share indicator row", state);
        reset_portal_indicators();
    }

    let assert_inspection_hides_keyboard =
        |label: &str, mut state: DesktopState, expected_owner: InteractionOwner| {
            update_generation_state(&mut state, |g| g.onscreen_keyboard_visible = false);
            refresh_scene(&mut state);
            assert_eq!(
                state.appearance.scene_plane,
                ScenePlane::Inspection,
                "{label}"
            );
            assert_eq!(
                InteractionRoute::of(&state).keyboard(),
                expected_owner,
                "{label}"
            );
            let without_keyboard = state.scene.clone();

            update_generation_state(&mut state, |g| g.onscreen_keyboard_visible = true);
            refresh_scene(&mut state);
            assert_eq!(
                state.appearance.scene_plane,
                ScenePlane::Inspection,
                "{label}"
            );
            assert_eq!(
                InteractionRoute::of(&state).keyboard(),
                expected_owner,
                "{label}"
            );
            assert!(
                keyboard_presentation(&state).panel.is_none(),
                "{label}: no keyboard panel on Inspection"
            );
            assert!(
                onscreen_keyboard_widget_nodes(&state).is_none(),
                "{label}: no keyboard widget nodes on Inspection"
            );
            assert_eq!(
                state.scene, without_keyboard,
                "{label}: toggling the keyboard on must add no panel element on Inspection"
            );
        };

    {
        let (state, _) = pointer_event(
            desk_state(),
            DesktopEvent::WidgetPickRequested { picker: 308 },
        );
        assert_inspection_hides_keyboard("widget picker", state, InteractionOwner::WidgetPicker);
    }

    {
        let mut state = desk_state();
        open_snip(&mut state);
        assert_inspection_hides_keyboard("snipping tool", state, InteractionOwner::Snip);
    }

    reset_onscreen_keyboard();
}
