struct StableTargetClock(Option<Instant>);

impl StableTargetClock {
    fn new() -> Self {
        let previous = FIXED_KEYBOARD_CLOCK.with(Cell::get);
        fix_keyboard_clock(keyboard_now());
        Self(previous)
    }
}

impl Drop for StableTargetClock {
    fn drop(&mut self) {
        FIXED_KEYBOARD_CLOCK.with(|clock| clock.set(self.0));
    }
}

fn stable_target_point(rectangle: Rect) -> Point {
    pt(
        f64::from(rectangle.x + rectangle.width / 2),
        f64::from(rectangle.y + rectangle.height / 2),
    )
}

fn published_notification(
    id: u32,
    summary: &str,
    actions: &[(&str, &str)],
) -> notifications::PublishedNotification {
    notifications::PublishedNotification {
        key: notifications::NotificationKey {
            instance: "0123456789abcdef0123456789abcdef".to_owned(),
            id,
        },
        app_name: "Example application".to_owned(),
        desktop_entry: Some("example".to_owned()),
        summary: summary.to_owned(),
        body: "A useful body for the notification center.".to_owned(),
        urgency: 1,
        icon: None,
        actions: actions
            .iter()
            .map(|(key, label)| notifications::NotificationAction {
                key: (*key).to_owned(),
                label: (*label).to_owned(),
            })
            .collect(),
    }
}

fn accept_notification_event(
    model: &mut NotificationState,
    event: notifications::NotificationEvent,
) -> Vec<notifications::NotificationKey> {
    model.accept(event, 0, None, false, false, false)
}

fn accept_notify(
    model: &mut NotificationState,
    notification: notifications::PublishedNotification,
    fresh: bool,
) -> Vec<notifications::NotificationKey> {
    accept_notification_event(
        model,
        notifications::NotificationEvent::Notify {
            notification,
            fresh,
        },
    )
}

fn open_center_with(count: u32, summary: &str, actions: &[(&str, &str)]) -> DesktopState {
    let mut state = desk_state();
    for id in 1..=count {
        add_notification(
            &mut state,
            published_notification(id, summary, actions),
            true,
        );
    }
    open_notification_center(&mut state, 0);
    state
}

fn notification_ids(notifications: &NotificationState) -> Vec<u32> {
    notifications
        .items
        .iter()
        .map(|record| record.notification.key.id)
        .collect()
}

fn add_notification(
    state: &mut DesktopState,
    notification: notifications::PublishedNotification,
    fresh: bool,
) {
    let output = notification_output(state);
    let generation = generation_state(state);
    let arrived = generation.clock;
    let popup_suppressed =
        generation.locked() || generation.snip.is_some() || generation.widget_picker.is_some();
    let center_open = generation.notification_center.is_some();
    let dnd = persistent_state(state).do_not_disturb;
    update_generation_state(state, |generation| {
        let retired = generation.notifications.accept(
            notifications::NotificationEvent::Notify {
                notification,
                fresh,
            },
            output,
            arrived,
            popup_suppressed,
            dnd,
            center_open,
        );
        assert!(retired.is_empty());
    });
}

/// Guards against pointer-refresh lag by asserting a work-count invariant (immune to machine speed)
/// that reloadable state is decoded once across layout, hit-test, and multi-output composition.
#[test]
fn visible_notifications_are_decoded_once_during_a_pointer_refresh() {
    let outputs = vec![
        rect(0, 0, 3840, 2160),
        rect(3840, 0, 2560, 1440),
        rect(6400, 0, 1920, 1080),
    ];
    let mut state = screen_state(pt(1200.0, 700.0), &outputs);
    for display in &mut state.displays {
        display.scale_percent = MAX_DISPLAY_SCALE_PERCENT;
    }
    state = migrate_state(state);

    let bounded = |id, colour: [u8; 4]| {
        let mut notification = published_notification(id, "summary", &[]);
        notification.app_name = "a".repeat(notifications::MAX_APP_NAME_CHARS);
        notification.summary = "s".repeat(notifications::MAX_SUMMARY_CHARS);
        notification.body = "b".repeat(notifications::MAX_BODY_CHARS);
        notification.actions = (0..notifications::MAX_ACTIONS)
            .map(|index| notifications::NotificationAction {
                key: format!("action-{index}"),
                label: "l".repeat(notifications::MAX_ACTION_LABEL_CHARS),
            })
            .collect();
        notification.icon = Some(notifications::NotificationIcon {
            width: u32::try_from(NOTIFICATION_ICON_SIZE).unwrap(),
            height: u32::try_from(NOTIFICATION_ICON_SIZE).unwrap(),
            pixels: vec![
                colour;
                usize::try_from(NOTIFICATION_ICON_SIZE * NOTIFICATION_ICON_SIZE).unwrap()
            ],
        });
        assert!(
            notification.is_valid(),
            "the fixture must meet every content bound"
        );
        notification
    };
    add_notification(&mut state, bounded(1, [80, 140, 90, 255]), true);
    add_notification(&mut state, bounded(2, [90, 120, 180, 255]), true);
    refresh_scene(&mut state);
    assert_eq!(
        notification_popup_layouts(&state).len(),
        2,
        "both representative notifications must be visible"
    );

    let _ = take_private_transfers::<GenerationState>();
    let response = handle_request(
        BrokerRequest::Event {
            state,
            event: pointer_motion(1201.0, 701.0),
        },
        &DesktopPolicy::default(),
    );
    let transfers = take_private_transfers::<GenerationState>();
    let (state, _) = expect_updated(response);
    assert_eq!(notification_popup_layouts(&state).len(), 2);
    assert_eq!(
        transfers,
        PrivateTransfers::default(),
        "a pointer request neither decodes nor encodes its generation state"
    );
}

#[test]
fn replacement_close_and_reload_restatement_have_one_deterministic_record() {
    let mut model = NotificationState::default();
    let first = published_notification(1, "First", &[("default", "Open")]);
    accept_notify(&mut model, first.clone(), true);
    let replacement = published_notification(1, "Replacement", &[("default", "Open")]);
    model.accept(
        notifications::NotificationEvent::Notify {
            notification: replacement.clone(),
            fresh: true,
        },
        1,
        None,
        false,
        false,
        false,
    );
    assert_eq!(model.items.len(), 1);
    assert_eq!(model.items[0].notification.summary, "Replacement");
    assert_eq!(model.items[0].output, 1);
    assert_eq!(model.popups.first(), Some(&replacement.key));

    model.mark_read();
    accept_notification_event(
        &mut model,
        notifications::NotificationEvent::Closed {
            key: replacement.key.clone(),
            reason: 1,
        },
    );
    assert!(!model.items[0].active);
    assert!(model.popups.is_empty());
    accept_notify(&mut model, replacement, false);
    assert!(model.items[0].active);
    assert!(!model.items[0].unread);
    assert!(model.popups.is_empty(), "a reload must not replay a popup");
}

#[test]
fn a_notification_first_seen_in_a_reload_snapshot_is_unread_but_not_replayed() {
    let mut model = NotificationState::default();
    accept_notify(
        &mut model,
        published_notification(1, "During handoff", &[]),
        false,
    );
    assert_eq!(model.unread(), 1);
    assert!(model.popups.is_empty());
}

#[test]
fn history_and_popup_counts_remain_bounded_under_a_noisy_application() {
    let mut model = NotificationState::default();
    let mut retired = Vec::new();
    for id in 1..=u32::try_from(MAX_NOTIFICATION_HISTORY + 9).unwrap() {
        retired.extend(accept_notify(
            &mut model,
            published_notification(id, "Message", &[]),
            true,
        ));
    }
    assert_eq!(model.items.len(), MAX_NOTIFICATION_HISTORY);
    assert_eq!(model.popups.len(), MAX_NOTIFICATION_POPUPS);
    assert_eq!(retired.len(), 9);
    assert!(model.valid());
    assert!(serde_json::to_vec(&model).unwrap().len() < MAX_PROTOCOL_MESSAGE_BYTES);
}

#[test]
fn lock_dnd_and_an_open_center_collect_without_raising_popups() {
    for (locked, dnd, center_open, unread) in [
        (true, false, false, true),
        (false, true, false, true),
        (false, false, true, false),
    ] {
        let mut model = NotificationState::default();
        model.accept(
            notifications::NotificationEvent::Notify {
                notification: published_notification(1, "Quiet", &[]),
                fresh: true,
            },
            0,
            None,
            locked,
            dnd,
            center_open,
        );
        assert!(model.popups.is_empty());
        assert_eq!(model.items[0].unread, unread);
    }
}

#[test]
fn session_suspension_revokes_capture_before_the_vt_is_released() {
    let mut state = desk_state();
    let instance = DesktopApplicationInstance::Launch { serial: 7 };
    let source = DesktopCaptureSource::Monitor {
        display: state.displays[0].name.clone(),
        region: state.outputs[0],
    };
    state
        .captures
        .push(seeddesk_core::desktop_protocol::DesktopCapture {
            capture: 94,
            width: 1920,
            height: 1080,
            frames_per_second: portal::PORTAL_FRAME_RATE,
            source: source.identity(),
            cursor_mode: DesktopCaptureCursorMode::Hidden,
            scale_percent: 100,
            application_instance: Some(instance),
            frames: 2,
        });
    update_generation_state(&mut state, |generation| {
        generation.portal_sessions.push(PortalSession {
            persistence: Default::default(),
            additional_approvals: Vec::new(),
            additional_captures: BTreeSet::new(),
            remote: None,
            handle: "/org/freedesktop/portal/desktop/session/1_2/vt".to_owned(),
            application_id: "trusted-browser".to_owned(),
            application_instance: instance,
            selection: Some(PortalSelection {
                multiple: false,
                source_types: portal::SOURCE_MONITOR,
                cursor_mode: portal::CURSOR_HIDDEN,
            }),
            start_attempted: true,
            approved: Some(PortalApproval {
                capture: 94,
                source,
                cursor_mode: DesktopCaptureCursorMode::Hidden,
                scale_percent: 100,
            }),
            capture: Some(94),
        });
    });
    let (state, action) = pointer_event(state, DesktopEvent::SessionSuspending);
    assert!(owned_generation_state(&state).portal_sessions.is_empty());
    assert_eq!(action, DesktopAction::StopDesktopCapture { capture: 94 });
}

#[test]
fn closing_an_in_flight_screenshot_revokes_its_destination() {
    let mut state = desk_state();
    let instance = DesktopApplicationInstance::Launch { serial: 7 };
    let request_handle = "/org/freedesktop/portal/desktop/request/1_2/still";
    let source = DesktopCaptureSource::Monitor {
        display: state.displays[0].name.clone(),
        region: state.outputs[0],
    };
    update_generation_state(&mut state, |generation| {
        generation
            .portal_screenshots
            .push(PortalScreenshotApproval {
                request_handle: request_handle.to_owned(),
                application_id: "trusted-browser".to_owned(),
                application_instance: instance,
                approval: PortalApproval {
                    capture: 95,
                    source,
                    cursor_mode: DesktopCaptureCursorMode::Hidden,
                    scale_percent: 100,
                },
            });
        generation.portal_pending.push(PortalPending {
            broker_request: 52,
            request_handle: request_handle.to_owned(),
            application_id: "trusted-browser".to_owned(),
            application_instance: instance,
            kind: PortalPendingKind::WriteScreenshot { capture: 95 },
        });
    });
    let body = portal::encode_policy_call(portal::PolicyCall::CancelRequest {
        request_handle: request_handle.to_owned(),
    })
    .unwrap();
    let action = portal_service_call(
        &mut state,
        53,
        "trusted-browser",
        instance,
        asking_program("/usr/bin/example", 4242),
        body,
    );
    let actions = expect_batch_ref(&action);
    assert!(actions.contains(&DesktopAction::StopDesktopCapture { capture: 95 }));
    assert!(actions.iter().any(|action| matches!(
        action,
        DesktopAction::AnswerDesktopServiceRequest { request: 52, .. }
    )));
    assert!(actions.iter().any(|action| matches!(
        action,
        DesktopAction::AnswerDesktopServiceRequest { request: 53, .. }
    )));
    let generation = owned_generation_state(&state);
    assert!(generation.portal_pending.is_empty());
    assert!(generation.portal_screenshots.is_empty());
}

#[test]
fn an_approved_screenshot_can_enter_its_bounded_write() {
    let mut state = desk_state();
    let instance = DesktopApplicationInstance::Launch { serial: 7 };
    let request_handle = "/org/freedesktop/portal/desktop/request/1_2/still";
    let source = DesktopCaptureSource::Monitor {
        display: state.displays[0].name.clone(),
        region: state.outputs[0],
    };
    update_generation_state(&mut state, |generation| {
        generation
            .portal_screenshots
            .push(PortalScreenshotApproval {
                request_handle: request_handle.to_owned(),
                application_id: "trusted-browser".to_owned(),
                application_instance: instance,
                approval: PortalApproval {
                    capture: 96,
                    source: source.clone(),
                    cursor_mode: DesktopCaptureCursorMode::Hidden,
                    scale_percent: 100,
                },
            });
    });
    let body = portal::encode_policy_call(portal::PolicyCall::WriteScreenshot {
        request_handle: request_handle.to_owned(),
        capture: 96,
    })
    .unwrap();

    let action = handle_portal_service_request(
        &mut state,
        54,
        "trusted-browser".to_owned(),
        instance,
        asking_program("/usr/bin/example", 4242),
        body,
        true,
    );

    assert!(matches!(
        action,
        DesktopAction::CaptureImage {
            capture: 96,
            request: 54,
            ..
        }
    ));
    let generation = owned_generation_state(&state);
    assert_eq!(generation.portal_screenshots.len(), 1);
    assert!(matches!(
        generation.portal_pending.as_slice(),
        [PortalPending {
            broker_request: 54,
            request_handle: pending_handle,
            kind: PortalPendingKind::WriteScreenshot { capture: 96 },
            ..
        }] if pending_handle == request_handle
    ));
    validate_private_state(&state)
        .expect("an approved screenshot stays attached while its PNG is written");
}

#[test]
fn a_popup_uses_the_focused_window_screen_then_the_pointer_screen() {
    let mut state = two_desk_state();
    state.pointer = pt(2400.0, 400.0);
    assert_eq!(
        notification_output(&state),
        0,
        "focus wins over the pointer"
    );
    add_notification(&mut state, published_notification(1, "Focused", &[]), true);
    state.focused_window = None;
    assert_eq!(notification_output(&state), 1);
    add_notification(&mut state, published_notification(2, "Pointed", &[]), true);
    let layouts = notification_popup_layouts(&state);
    assert_eq!(
        layouts
            .iter()
            .map(|layout| layout.output)
            .collect::<Vec<_>>(),
        [1, 0]
    );
    for popup in layouts {
        assert!(rectangle_fits(
            popup.card.panel,
            work_area(shell_outputs(&state)[popup.output])
        ));
    }
}

#[test]
fn popup_actions_and_deletion_never_move_application_focus() {
    let _clock = StableTargetClock::new();
    let mut state = desk_state();
    let focused = state.focused_window;
    add_notification(
        &mut state,
        published_notification(1, "Actionable", &[("default", "Open"), ("later", "Later")]),
        true,
    );
    refresh_scene(&mut state);
    let action = notification_popup_layouts(&state)[0].card.actions[1];
    fix_keyboard_clock(keyboard_now() + BAR_SETTLE);
    let (mut state, result) = press_in(state, action);
    assert_eq!(result, DesktopAction::None);
    assert_eq!(state.focused_window, focused);
    assert!(owned_generation_state(&state)
        .notifications
        .popups
        .is_empty());
    assert!(owned_generation_state(&state).notifications.items[0].active);

    add_notification(
        &mut state,
        published_notification(2, "Dismissible", &[]),
        true,
    );
    refresh_scene(&mut state);
    let close = notification_popup_layouts(&state)[0].card.close;
    fix_keyboard_clock(keyboard_now() + BAR_SETTLE);
    let (still_open, result) = press_button_at(
        state,
        f64::from(close.x + close.width / 2),
        f64::from(close.y + close.height / 2),
        CONTEXT_MENU_BUTTON,
    );
    assert_eq!(result, DesktopAction::None);
    assert_eq!(
        owned_generation_state(&still_open)
            .notifications
            .popups
            .len(),
        1,
        "a non-primary press must not dismiss or invoke a notification"
    );
    let state = still_open;
    let (state, result) = press_in(state, close);
    assert_eq!(result, DesktopAction::None);
    assert_eq!(state.focused_window, focused);
    let generation = owned_generation_state(&state);
    assert!(generation.notifications.popups.is_empty());
    assert!(generation
        .notifications
        .items
        .iter()
        .all(|record| record.notification.key.id != 2));
}

#[test]
fn the_bar_opens_newest_first_history_and_exposes_dnd_and_clear() {
    let _clock = StableTargetClock::new();
    let mut state = desk_state();
    let focused = state.focused_window;
    add_notification(&mut state, published_notification(1, "Older", &[]), true);
    add_notification(&mut state, published_notification(2, "Newer", &[]), true);
    refresh_scene(&mut state);
    let tray = bar_status(shell_outputs(&state)[0]).tray.unwrap();
    let (state, _) = press_in(state, tray_item_rect(BarEdge::Bottom, tray, 0));
    assert_eq!(state.focused_window, focused);
    let generation = owned_generation_state(&state);
    assert!(generation.notification_center.is_some());
    assert_eq!(generation.notifications.items[0].notification.key.id, 2);
    assert_eq!(generation.notifications.unread(), 1);
    assert!(!generation.notifications.items[0].unread);
    assert!(generation.notifications.items[1].unread);
    assert!(generation.notifications.popups.is_empty());

    let layout = notification_center_layout(&state).unwrap();
    fix_keyboard_clock(keyboard_now() + BAR_SETTLE);
    let (state, _) = press_in(state, layout.rows[0].card.close);
    let generation = owned_generation_state(&state);
    assert_eq!(generation.notifications.items.len(), 1);
    assert_eq!(generation.notifications.items[0].notification.key.id, 1);
    assert!(generation.notification_center.is_some());
    assert_eq!(state.focused_window, focused);

    let layout = notification_center_layout(&state).unwrap();
    let (state, _) = press_in(state, layout.do_not_disturb);
    assert!(owned_persistent_state(&state).do_not_disturb);
    let layout = notification_center_layout(&state).unwrap();
    let (state, _) = press_in(state, layout.clear);
    assert!(owned_generation_state(&state)
        .notifications
        .items
        .is_empty());
    assert!(owned_generation_state(&state).notification_center.is_some());
    assert_eq!(state.focused_window, focused);
}

#[test]
fn center_keyboard_navigation_deletes_rows_and_escape_closes_it() {
    let _clock = StableTargetClock::new();
    let state = open_center_with(5, "Keyboard", &[("default", "Open")]);
    let (state, _, consumed) = press_key(state, MOD_NONE, DOWN_EVDEV_CODE);
    assert!(consumed);
    assert_eq!(
        owned_generation_state(&state)
            .notification_center
            .unwrap()
            .selected,
        1
    );
    fix_keyboard_clock(keyboard_now() + BAR_SETTLE);
    let (state, _, consumed) = press_key(state, MOD_NONE, DELETE_EVDEV_CODE);
    assert!(consumed);
    assert_eq!(owned_generation_state(&state).notifications.items.len(), 4);
    let (state, _, consumed) = press_key(state, MOD_NONE, ESCAPE_EVDEV_CODE);
    assert!(consumed);
    assert!(owned_generation_state(&state).notification_center.is_none());
}

#[test]
fn two_immediate_deletes_in_notification_history_remove_two_rows() {
    let _clock = StableTargetClock::new();
    let mut state = open_center_with(3, "Delete", &[]);
    for remaining in [2, 1] {
        let (next, _, consumed) = press_key(state, MOD_NONE, DELETE_EVDEV_CODE);
        state = next;
        assert!(consumed);
        assert_eq!(
            generation_state(&state).notifications.items.len(),
            remaining
        );
        assert!(notification_clear_ready());
        let row = notification_center_layout(&state).unwrap().rows[0].clone();
        state.pointer = stable_target_point(row.card.close);
        assert_eq!(
            notification_hit_at(&state),
            Some(NotificationHit::CenterDismiss(0))
        );
    }
    assert_eq!(
        generation_state(&state).notifications.items[0]
            .notification
            .key
            .id,
        1
    );
}

#[test]
fn notification_history_navigation_keeps_rows_ready_for_immediate_enter() {
    let _clock = StableTargetClock::new();
    let mut state = open_center_with(9, "Navigate", &[("default", "Open")]);
    for key in [
        END_EVDEV_CODE,
        HOME_EVDEV_CODE,
        PAGE_DOWN_EVDEV_CODE,
        DOWN_EVDEV_CODE,
        UP_EVDEV_CODE,
        PAGE_UP_EVDEV_CODE,
    ] {
        let (next, _, consumed) = press_key(state, MOD_NONE, key);
        state = next;
        assert!(consumed);
        assert_notification_history_ready_and_enter_acts(&mut state);
    }
    // A wheel step crosses the visible edge and replaces the shown rows.
    let shown = notification_center_layout(&state).unwrap().shown;
    for _ in 0..=shown {
        state.pointer = stable_target_point(notification_center_layout(&state).unwrap().list);
        state = pointer_event(state, DesktopEvent::PointerAxis { vertical: 1.0 }).0;
        assert_notification_history_ready_and_enter_acts(&mut state);
    }
    assert!(notification_center_layout(&state).unwrap().first > 0);
}

fn assert_notification_history_ready_and_enter_acts(state: &mut DesktopState) {
    let layout = notification_center_layout(state).unwrap();
    let generation = generation_state(state);
    for row in &layout.rows {
        assert!(notification_target_ready(
            true,
            &generation.notifications.items[row.record].notification.key
        ));
    }
    // Reading the selected row happens during navigation. Mark it unread
    // again to observe that Enter reaches the actual invocation path.
    update_generation_state(state, |generation| {
        generation.notifications.items[layout.selected].unread = true;
    });
    let (next, _, consumed) = press_key(state.clone(), MOD_NONE, RETURN_EVDEV_CODE);
    *state = next;
    assert!(consumed);
    assert!(!generation_state(state).notifications.items[layout.selected].unread);
}

#[test]
fn notification_center_navigation_does_not_ready_an_arrival_or_displaced_rows() {
    let _clock = StableTargetClock::new();
    let at = fixed_keyboard_clock();
    let mut state = open_center_with(2, "Existing", &[("default", "Open")]);
    let old_top = notification_center_layout(&state).unwrap().rows[0]
        .card
        .summary;
    add_notification(
        &mut state,
        published_notification(3, "Arrival", &[("default", "Open")]),
        true,
    );
    refresh_scene(&mut state);
    let arrived = notification_center_layout(&state).unwrap();
    assert_eq!(arrived.first, 0);
    assert_eq!(arrived.rows[0].card.summary, old_top);

    fix_keyboard_clock(at + Duration::from_millis(100));
    // Down selects a displaced row without scrolling. Home then selects X.
    for key in [DOWN_EVDEV_CODE, HOME_EVDEV_CODE] {
        let (next, _, consumed) = press_key(state, MOD_NONE, key);
        state = next;
        assert!(consumed);
        assert_eq!(notification_center_layout(&state).unwrap().first, 0);
    }
    update_generation_state(&mut state, |generation| {
        for record in &mut generation.notifications.items {
            record.unread = true;
        }
    });
    for millis in [150, 499] {
        fix_keyboard_clock(at + Duration::from_millis(millis));
        for row in &arrived.rows {
            let key = generation_state(&state).notifications.items[row.record]
                .notification
                .key
                .clone();
            assert!(!notification_target_ready(true, &key));
            state.pointer = stable_target_point(row.card.summary);
            assert_eq!(
                notification_hit_at(&state),
                Some(NotificationHit::CenterPlate)
            );
            state = press_in(state, row.card.summary).0;
            assert!(
                generation_state(&state).notifications.items[row.record].unread,
                "the click must be swallowed"
            );
        }
        for key in [
            RETURN_EVDEV_CODE,
            KEYPAD_ENTER_EVDEV_CODE,
            DELETE_EVDEV_CODE,
        ] {
            let (next, _, consumed) = press_key(state, MOD_NONE, key);
            state = next;
            assert!(consumed);
            assert_eq!(generation_state(&state).notifications.items.len(), 3);
            assert!(
                generation_state(&state).notifications.items[0].unread,
                "Enter must not invoke X"
            );
        }
    }
    fix_keyboard_clock(at + BAR_SETTLE);
    for row in &arrived.rows {
        assert!(notification_target_ready(
            true,
            &generation_state(&state).notifications.items[row.record]
                .notification
                .key
        ));
    }
    state = press_in(state, old_top).0;
    assert!(!generation_state(&state).notifications.items[0].unread);
    update_generation_state(&mut state, |generation| {
        generation.notifications.items[0].unread = true
    });
    state = press_key(state, MOD_NONE, RETURN_EVDEV_CODE).0;
    assert!(!generation_state(&state).notifications.items[0].unread);
}

#[test]
fn notification_center_keys_and_dnd_do_not_ready_clear_after_the_first_arrival() {
    let _clock = StableTargetClock::new();
    let at = fixed_keyboard_clock();
    let mut state = desk_state();
    open_notification_center(&mut state, 0);
    add_notification(
        &mut state,
        published_notification(1, "First arrival", &[("default", "Open")]),
        true,
    );
    refresh_scene(&mut state);
    let layout = notification_center_layout(&state).unwrap();
    fix_keyboard_clock(at + Duration::from_millis(100));
    for key in [
        UP_EVDEV_CODE,
        DOWN_EVDEV_CODE,
        HOME_EVDEV_CODE,
        END_EVDEV_CODE,
        PAGE_UP_EVDEV_CODE,
        PAGE_DOWN_EVDEV_CODE,
        RETURN_EVDEV_CODE,
        KEYPAD_ENTER_EVDEV_CODE,
        DELETE_EVDEV_CODE,
        SELECT_ALL_EVDEV_CODE,
    ] {
        state = press_key(state, MOD_NONE, key).0;
        assert!(
            !notification_clear_ready(),
            "key {key} must not shorten Clear all's deadline"
        );
    }
    state = press_in(state, layout.do_not_disturb).0;
    assert!(persistent_state(&state).do_not_disturb);
    assert!(!notification_clear_ready());
    for millis in [150, 499] {
        fix_keyboard_clock(at + Duration::from_millis(millis));
        state.pointer = stable_target_point(layout.clear);
        assert_eq!(
            notification_hit_at(&state),
            Some(NotificationHit::CenterPlate)
        );
        state = press_in(state, layout.clear).0;
        assert_eq!(generation_state(&state).notifications.items.len(), 1);
    }
    fix_keyboard_clock(at + BAR_SETTLE);
    assert!(notification_clear_ready());
    state = press_in(state, layout.clear).0;
    assert!(generation_state(&state).notifications.items.is_empty());
}

#[test]
fn notification_center_scroll_preserves_an_outstanding_automatic_deadline() {
    let _clock = StableTargetClock::new();
    let at = fixed_keyboard_clock();
    let mut state = open_center_with(5, "Existing", &[("default", "Open")]);
    add_notification(
        &mut state,
        published_notification(6, "Arrival", &[("default", "Open")]),
        true,
    );
    refresh_scene(&mut state);
    let before = notification_center_layout(&state).unwrap();
    fix_keyboard_clock(at + Duration::from_millis(100));
    state = press_key(state, MOD_NONE, PAGE_DOWN_EVDEV_CODE).0;
    let after = notification_center_layout(&state).unwrap();
    assert!(after.first > before.first);
    for row in &after.rows {
        let key = &generation_state(&state).notifications.items[row.record]
            .notification
            .key;
        if let Some(old) = before.rows.iter().find(|old| old.record == row.record) {
            assert_ne!(old.card, row.card);
            assert!(
                !notification_target_ready(true, key),
                "scrolling must retain the stricter automatic deadline"
            );
        } else {
            assert!(
                !notification_target_ready(true, key),
                "the arrival displaced this row off screen; revealing it must retain its deadline"
            );
        }
    }
    fix_keyboard_clock(at + Duration::from_millis(499));
    assert!(!notification_target_ready(
        true,
        &generation_state(&state).notifications.items[after.rows[0].record]
            .notification
            .key
    ));
    fix_keyboard_clock(at + BAR_SETTLE);
    assert_notification_history_ready_and_enter_acts(&mut state);
}

fn notification_center_with_offscreen_arrival() -> DesktopState {
    let mut state = open_center_with(5, "Existing", &[("default", "Open")]);
    state = press_key(state, MOD_NONE, END_EVDEV_CODE).0;
    assert!(notification_center_layout(&state).unwrap().first > 0);
    add_notification(
        &mut state,
        published_notification(6, "Offscreen arrival", &[("default", "Open")]),
        true,
    );
    refresh_scene(&mut state);
    let layout = notification_center_layout(&state).unwrap();
    assert!(layout.first > 0);
    assert!(layout.rows.iter().all(
        |row| generation_state(&state).notifications.items[row.record]
            .notification
            .key
            .id
            != 6
    ));
    state
}

fn reveal_notification_center_arrival(state: DesktopState, at: Instant) -> DesktopState {
    fix_keyboard_clock(at + Duration::from_millis(100));
    let mut state = press_key(state, MOD_NONE, HOME_EVDEV_CODE).0;
    assert_eq!(notification_center_layout(&state).unwrap().first, 0);
    // Home marks its selection read. Make invocation observable again.
    update_generation_state(&mut state, |generation| {
        generation.notifications.items[0].unread = true
    });
    state
}

#[test]
fn notification_center_offscreen_arrival_swallows_enter_until_its_deadline() {
    let _clock = StableTargetClock::new();
    let at = fixed_keyboard_clock();
    let mut state =
        reveal_notification_center_arrival(notification_center_with_offscreen_arrival(), at);
    for millis in [150, 499] {
        fix_keyboard_clock(at + Duration::from_millis(millis));
        for key in [RETURN_EVDEV_CODE, KEYPAD_ENTER_EVDEV_CODE] {
            let (next, _, consumed) = press_key(state, MOD_NONE, key);
            state = next;
            assert!(consumed);
            assert!(
                generation_state(&state).notifications.items[0].unread,
                "Enter must not invoke the offscreen arrival early"
            );
        }
    }
    fix_keyboard_clock(at + BAR_SETTLE);
    state = press_key(state, MOD_NONE, RETURN_EVDEV_CODE).0;
    assert!(!generation_state(&state).notifications.items[0].unread);
}

#[test]
fn notification_center_offscreen_arrival_swallows_click_until_its_deadline() {
    let _clock = StableTargetClock::new();
    let at = fixed_keyboard_clock();
    let mut state =
        reveal_notification_center_arrival(notification_center_with_offscreen_arrival(), at);
    let card = notification_center_layout(&state).unwrap().rows[0]
        .card
        .clone();
    for millis in [150, 499] {
        fix_keyboard_clock(at + Duration::from_millis(millis));
        for target in [card.summary, card.actions[0]] {
            state.pointer = stable_target_point(target);
            assert_eq!(
                notification_hit_at(&state),
                Some(NotificationHit::CenterPlate)
            );
            state = press_in(state, target).0;
            assert!(
                generation_state(&state).notifications.items[0].unread,
                "the click must be swallowed"
            );
        }
    }
    fix_keyboard_clock(at + BAR_SETTLE);
    state = press_in(state, card.actions[0]).0;
    assert!(!generation_state(&state).notifications.items[0].unread);
}

#[test]
fn notification_center_revealed_history_without_recent_arrivals_is_immediate() {
    let _clock = StableTargetClock::new();
    let at = fixed_keyboard_clock();
    let mut state = open_center_with(5, "History", &[("default", "Open")]);
    fix_keyboard_clock(at + BAR_SETTLE);
    state = press_key(state, MOD_NONE, END_EVDEV_CODE).0;
    assert!(notification_center_layout(&state).unwrap().first > 0);
    fix_keyboard_clock(at + BAR_SETTLE + Duration::from_millis(100));
    state = press_key(state, MOD_NONE, HOME_EVDEV_CODE).0;
    assert_notification_history_ready_and_enter_acts(&mut state);
}

#[test]
fn notification_center_offscreen_action_change_keeps_its_deadline_when_revealed() {
    let _clock = StableTargetClock::new();
    let at = fixed_keyboard_clock();
    let mut state = open_center_with(5, "History", &[("default", "Open")]);
    state = press_key(state, MOD_NONE, END_EVDEV_CODE).0;
    add_notification(
        &mut state,
        published_notification(5, "Changed offscreen", &[("default", "Changed")]),
        false,
    );
    refresh_scene(&mut state);
    state = reveal_notification_center_arrival(state, at);
    for millis in [150, 499] {
        fix_keyboard_clock(at + Duration::from_millis(millis));
        assert!(!notification_target_ready(
            true,
            &published_notification(5, "", &[]).key
        ));
        state = press_key(state, MOD_NONE, RETURN_EVDEV_CODE).0;
        assert!(generation_state(&state).notifications.items[0].unread);
    }
    fix_keyboard_clock(at + BAR_SETTLE);
    assert_notification_history_ready_and_enter_acts(&mut state);
}

#[test]
fn notification_center_dismiss_readies_only_neighbours_without_an_automatic_deadline() {
    let _clock = StableTargetClock::new();
    let at = fixed_keyboard_clock();
    let mut state = open_center_with(3, "Existing", &[("default", "Open")]);
    // Changing one row's action automatically leaves the other rows ready.
    add_notification(
        &mut state,
        published_notification(2, "Replacement", &[("default", "Changed")]),
        false,
    );
    refresh_scene(&mut state);
    fix_keyboard_clock(at + Duration::from_millis(100));
    state = press_key(state, MOD_NONE, DELETE_EVDEV_CODE).0;
    assert_eq!(generation_state(&state).notifications.items.len(), 2);
    assert!(!notification_target_ready(
        true,
        &published_notification(2, "", &[]).key
    ));
    assert!(notification_target_ready(
        true,
        &published_notification(1, "", &[]).key
    ));
    assert!(notification_clear_ready());
    state = press_key(state, MOD_NONE, DELETE_EVDEV_CODE).0;
    assert_eq!(generation_state(&state).notifications.items.len(), 2);
    fix_keyboard_clock(at + BAR_SETTLE);
    state = press_key(state, MOD_NONE, DELETE_EVDEV_CODE).0;
    assert_eq!(generation_state(&state).notifications.items.len(), 1);
}

#[test]
fn notification_content_never_draws_on_the_lock_screen_or_replays_after_unlock() {
    let mut state = desk_state();
    add_notification(
        &mut state,
        published_notification(1, "Private", &[("default", "Reveal")]),
        true,
    );
    refresh_scene(&mut state);
    assert!(state
        .scene
        .iter()
        .any(|element| element.rgba == notification_rgba()));
    update_generation_state(&mut state, |generation| {
        generation.notifications.mark_read();
    });
    lock_desktop(&mut state);
    add_notification(
        &mut state,
        published_notification(2, "Arrived while locked", &[]),
        true,
    );
    refresh_scene(&mut state);
    assert!(notification_popup_layouts(&state).is_empty());
    assert!(owned_generation_state(&state).notification_center.is_none());
    assert!(!state
        .scene
        .iter()
        .any(|element| element.rgba == notification_rgba()));
    assert_eq!(owned_generation_state(&state).notifications.unread(), 1);

    update_generation_state(&mut state, |generation| generation.lock = None);
    refresh_scene(&mut state);
    assert!(
        owned_generation_state(&state)
            .notifications
            .popups
            .is_empty(),
        "unlock must not replay a popup that arrived behind the curtain"
    );
}

#[test]
fn snipping_hides_notification_ui_but_keeps_its_history() {
    let mut state = desk_state();
    add_notification(
        &mut state,
        published_notification(1, "Do not capture", &[]),
        true,
    );
    open_notification_center(&mut state, 0);
    open_snip(&mut state);
    add_notification(
        &mut state,
        published_notification(2, "Arrived during capture", &[]),
        true,
    );
    let generation = owned_generation_state(&state);
    assert!(generation.snip.is_some());
    assert!(generation.notification_center.is_none());
    assert!(generation.notifications.popups.is_empty());
    assert_eq!(generation.notifications.items.len(), 2);
    close_snip(&mut state);
    assert!(
        owned_generation_state(&state)
            .notifications
            .popups
            .is_empty(),
        "closing the tool must not reveal or capture an arrival it suppressed"
    );
}

#[test]
fn dnd_is_durable_while_history_is_reloadable_session_state() {
    let mut state = desk_state();
    update_persistent_state(&mut state, |persistent| persistent.do_not_disturb = true);
    add_notification(&mut state, published_notification(1, "Migrated", &[]), true);
    let migrated = migrate_state(state.clone());
    assert!(owned_persistent_state(&migrated).do_not_disturb);
    assert_eq!(
        owned_generation_state(&migrated).notifications.items.len(),
        1
    );

    let mut restarted = desk_state();
    restarted.persistent_state = state.persistent_state;
    assert!(owned_persistent_state(&restarted).do_not_disturb);
    assert!(owned_generation_state(&restarted)
        .notifications
        .items
        .is_empty());
}

#[test]
fn notification_panels_fit_a_constrained_supported_display() {
    let output = rect(0, 0, 640, 360);
    let mut state = screen_state(Point { x: 100.0, y: 100.0 }, &[output]);
    add_notification(
        &mut state,
        published_notification(1, "Fits", &[("default", "Open")]),
        true,
    );
    let popup = &notification_popup_layouts(&state)[0];
    assert!(rectangle_fits(popup.card.panel, work_area(shell(output))));
    open_notification_center(&mut state, 0);
    let center = notification_center_layout(&state).expect("the center fits");
    assert!(rectangle_fits(center.panel, work_area(shell(output))));
    assert!(center
        .rows
        .iter()
        .all(|row| rectangle_fits(row.card.panel, center.panel)));
}

#[test]
fn notification_targets_absorb_input_until_their_latest_placement_settles() {
    let _clock = StableTargetClock::new();
    let at = fixed_keyboard_clock();
    let mut state = desk_state();
    let focused = state.focused_window;
    add_notification(
        &mut state,
        published_notification(71, "First", &[("default", "Open"), ("later", "Later")]),
        true,
    );
    refresh_scene(&mut state);
    let first = notification_popup_layouts(&state)[0].clone();
    for rectangle in [first.card.close, first.card.actions[1], first.card.summary] {
        state.pointer = stable_target_point(rectangle);
        assert_eq!(
            notification_hit_at(&state),
            Some(NotificationHit::PopupPlate)
        );
        assert!(
            !shell_widget_inspection(&state)
                .unwrap()
                .nodes
                .last()
                .unwrap()
                .interactive
        );
        let (next, action) = press_in(state, rectangle);
        state = next;
        assert_eq!(action, DesktopAction::None);
        assert_eq!(generation_state(&state).notifications.popups.len(), 1);
        assert_eq!(state.focused_window, focused);
    }
    assert!(state.wake_after_micros.is_some_and(|wait| wait <= 500_000));
    assert!(state
        .scene
        .iter()
        .any(|element| element.rgba == notification_rgba() && element.pointer_opaque));
    fix_keyboard_clock(at + Duration::from_millis(499));
    assert_eq!(
        notification_hit_at(&state),
        Some(NotificationHit::PopupPlate)
    );
    fix_keyboard_clock(at + BAR_SETTLE);
    assert_eq!(
        notification_hit_at(&state),
        Some(NotificationHit::PopupDefault(first.key.clone()))
    );
    add_notification(&mut state, published_notification(72, "Second", &[]), true);
    refresh_scene(&mut state);
    let moved = notification_popup_layouts(&state)
        .into_iter()
        .find(|popup| popup.key == first.key)
        .unwrap();
    assert_ne!(moved.card.panel, first.card.panel);
    state.pointer = stable_target_point(moved.card.close);
    assert_eq!(
        notification_hit_at(&state),
        Some(NotificationHit::PopupPlate)
    );
    fix_keyboard_clock(at + BAR_SETTLE * 2);
    assert_eq!(
        notification_hit_at(&state),
        Some(NotificationHit::PopupDismiss(first.key))
    );
    open_notification_center(&mut state, 0);
    refresh_scene(&mut state);
    let row = notification_center_layout(&state).unwrap().rows[0].clone();
    state.pointer = stable_target_point(row.card.close);
    assert_eq!(
        notification_hit_at(&state),
        Some(NotificationHit::CenterDismiss(row.record)),
        "opening history is a direct human action"
    );
    add_notification(
        &mut state,
        published_notification(73, "Center arrival", &[]),
        true,
    );
    refresh_scene(&mut state);
    assert_eq!(
        notification_center_layout(&state).unwrap().rows[0].card,
        row.card
    );
    assert_eq!(
        notification_center_snapshot(&state).items[0]
            .notification
            .key
            .id,
        72
    );
    state = move_pointer(state, Point { x: 600.0, y: 400.0 });
    let shifted = notification_center_layout(&state).unwrap().rows[1].clone();
    state.pointer = stable_target_point(shifted.card.close);
    assert_eq!(
        notification_hit_at(&state),
        Some(NotificationHit::CenterPlate)
    );
    let count = generation_state(&state).notifications.items.len();
    let (next, _, consumed) = press_key(state, MOD_NONE, DELETE_EVDEV_CODE);
    state = next;
    assert!(consumed);
    assert_eq!(generation_state(&state).notifications.items.len(), count);
    fix_keyboard_clock(at + BAR_SETTLE * 3);
    assert_eq!(
        notification_hit_at(&state),
        Some(NotificationHit::CenterDismiss(shifted.record))
    );
    close_notification_center(&mut state);
    update_generation_state(&mut state, |generation| {
        generation.notifications = NotificationState::default()
    });
    open_notification_center(&mut state, 0);
    refresh_scene(&mut state);
    add_notification(
        &mut state,
        published_notification(74, "First history arrival", &[]),
        true,
    );
    refresh_scene(&mut state);
    let layout = notification_center_layout(&state).unwrap();
    state.pointer = stable_target_point(layout.clear);
    assert_eq!(
        notification_hit_at(&state),
        Some(NotificationHit::CenterPlate),
        "automatically enabling Clear all also settles"
    );
    assert!(
        !shell_widget_inspection(&state)
            .unwrap()
            .nodes
            .last()
            .unwrap()
            .interactive
    );
    fix_keyboard_clock(at + BAR_SETTLE * 4);
    assert_eq!(
        notification_hit_at(&state),
        Some(NotificationHit::CenterPlate),
        "an empty center in use still holds its empty contents"
    );
    state = move_pointer(state, Point { x: 40.0, y: 40.0 });
    let layout = notification_center_layout(&state).unwrap();
    assert_eq!(
        layout.rows.len(),
        1,
        "leaving publishes the pending arrival"
    );
    state.pointer = stable_target_point(layout.clear);
    fix_keyboard_clock(at + BAR_SETTLE * 5);
    assert_eq!(
        notification_hit_at(&state),
        Some(NotificationHit::CenterClear)
    );
}

#[test]
fn replacing_a_notification_action_restarts_settling_without_moving_the_card() {
    let _clock = StableTargetClock::new();
    let at = fixed_keyboard_clock();
    let mut state = desk_state();
    add_notification(
        &mut state,
        published_notification(81, "Action", &[("old", "Old")]),
        true,
    );
    refresh_scene(&mut state);
    let before = notification_popup_layouts(&state)[0].card.clone();
    fix_keyboard_clock(at + BAR_SETTLE);
    add_notification(
        &mut state,
        published_notification(81, "Replacement", &[("new", "New")]),
        true,
    );
    refresh_scene(&mut state);
    assert_eq!(notification_popup_layouts(&state)[0].card, before);
    state.pointer = stable_target_point(before.actions[0]);
    assert_eq!(
        notification_hit_at(&state),
        Some(NotificationHit::PopupPlate)
    );
    fix_keyboard_clock(at + BAR_SETTLE * 2);
    assert!(
        matches!(notification_hit_at(&state), Some(NotificationHit::PopupAction(_, action)) if action == "new")
    );
}

#[test]
fn text_only_notification_updates_do_not_restart_settling() {
    let _clock = StableTargetClock::new();
    let at = fixed_keyboard_clock();
    for center in [false, true] {
        let mut state = desk_state();
        if center {
            open_notification_center(&mut state, 0);
        }
        let key = published_notification(91, "Progress", &[("default", "Open")]).key;
        add_notification(
            &mut state,
            published_notification(91, "Progress", &[("default", "Open")]),
            true,
        );
        refresh_scene(&mut state);
        assert!(!notification_target_ready(center, &key));
        for millis in [100, 200, 300, 400, 500, 600] {
            fix_keyboard_clock(at + Duration::from_millis(millis));
            let mut notification =
                published_notification(91, &format!("Progress {millis}"), &[("default", "Open")]);
            notification.body = format!("Updated at {millis}");
            add_notification(&mut state, notification, false);
            refresh_scene(&mut state);
            assert_eq!(notification_target_ready(center, &key), millis >= 500);
        }
        fix_keyboard_clock(at);
    }
}

#[test]
fn notification_overflow_withdraws_closed_ids_without_replaying_or_touching_other_origins() {
    let mut model = NotificationState::default();
    let queue = notifications::TestEventQueue::new();
    let apply = |model: &mut NotificationState, events: Vec<notifications::NotificationEvent>| {
        for event in events {
            model.accept(event, 0, None, false, false, false);
        }
    };
    for id in 1..=32 {
        queue.push(notifications::NotificationEvent::Notify {
            notification: published_notification(id, "original", &[("open", "Open")]),
            fresh: true,
        });
    }
    apply(&mut model, queue.take(96));
    for id in 18..=32 {
        queue.push(notifications::NotificationEvent::Closed {
            key: published_notification(id, "", &[]).key,
            reason: 3,
        });
    }
    // A real service retires its oldest active ID before publishing its 33rd.
    for id in 33..=64 {
        if id >= 48 {
            queue.push(notifications::NotificationEvent::Closed {
                key: published_notification(id - 47, "", &[]).key,
                reason: 4,
            });
        }
        queue.push(notifications::NotificationEvent::Notify {
            notification: published_notification(id, "new", &[]),
            fresh: true,
        });
    }
    let mut partial = queue.take(4);
    assert_eq!(partial.len(), 4);
    let reconciliation = partial.pop().unwrap();
    assert!(matches!(
        reconciliation,
        notifications::NotificationEvent::ActiveKeys { .. }
    ));
    apply(&mut model, partial);
    let history = model
        .items
        .iter()
        .map(|record| (record.notification.clone(), record.unread))
        .collect::<Vec<_>>();
    let unread = model.unread();
    apply(&mut model, vec![reconciliation]);
    assert!(model
        .items
        .iter()
        .any(|record| record.notification.key.id <= 32));
    assert!(model
        .items
        .iter()
        .filter(|record| record.notification.key.id <= 32)
        .all(|record| !record.active));
    assert!(model.popups.iter().all(|key| key.id > 32));
    assert_eq!(model.unread(), unread);
    assert_eq!(
        model
            .items
            .iter()
            .map(|record| (record.notification.clone(), record.unread))
            .collect::<Vec<_>>(),
        history
    );
    loop {
        let batch = queue.take(4);
        if batch.is_empty() {
            break;
        }
        apply(&mut model, batch);
    }
    assert_eq!(model.items.len(), MAX_NOTIFICATION_HISTORY);
    assert!(model
        .items
        .iter()
        .all(|record| record.notification.key.id > 32 || !record.active));
    // A reconciliation never revives a read/inactive ID, and never affects a
    // service that has not reconnected to this generation.
    let mut untouched = published_notification(1, "untouched", &[]);
    untouched.key.instance = "fedcba9876543210fedcba9876543210".into();
    accept_notify(&mut model, untouched.clone(), true);
    let inactive = published_notification(9, "inactive", &[]);
    accept_notify(&mut model, inactive.clone(), false);
    accept_notification_event(
        &mut model,
        notifications::NotificationEvent::Closed {
            key: inactive.key.clone(),
            reason: 3,
        },
    );
    accept_notification_event(
        &mut model,
        notifications::NotificationEvent::ActiveKeys {
            instance: inactive.key.instance.clone(),
            ids: BTreeSet::from([9]),
        },
    );
    assert!(
        !model
            .items
            .iter()
            .find(|record| record.notification.key == inactive.key)
            .unwrap()
            .active
    );
    assert!(
        model
            .items
            .iter()
            .find(|record| record.notification.key == untouched.key)
            .unwrap()
            .active
    );
}

#[test]
fn active_key_reconciliation_never_retires_a_generation_owned_notification() {
    let mut model = NotificationState::default();
    let notification = published_notification(1, "generation message", &[]);
    let instance = notification.key.instance.clone();
    model.accept_owned(
        (
            notification,
            NotificationOrigin::RemovableMessage {
                creation: instance.clone(),
            },
        ),
        0,
        None,
        false,
        false,
        false,
    );
    assert_eq!(model.items.len(), 1);
    accept_notification_event(
        &mut model,
        notifications::NotificationEvent::ActiveKeys {
            instance,
            ids: BTreeSet::new(),
        },
    );
    assert!(model.items[0].active);
    assert_eq!(model.popups.len(), 1);
}

fn notification_slot_fixture() -> DesktopState {
    reset_notification_presentation();
    let mut state = desk_state();
    add_notification(&mut state, published_notification(1, "A", &[]), true);
    open_notification_center(&mut state, 0);
    refresh_scene(&mut state);
    state
}

fn notification_slot_button(
    state: DesktopState,
    button_state: DesktopPointerButtonState,
) -> DesktopState {
    let position = state.pointer;
    let (state, action) = send_answered_event(
        state,
        pointer_button_event(PRIMARY_POINTER_BUTTON, position, button_state),
    );
    assert_eq!(action, DesktopAction::None);
    state
}

#[test]
fn notification_center_slots_delete_only_the_key_pressed_before_an_arrival() {
    let _clock = StableTargetClock::new();
    let at = fixed_keyboard_clock();
    let mut state = notification_slot_fixture();
    let before = notification_center_layout(&state).unwrap();
    state = move_pointer(state, centre_of(before.rows[0].card.close));
    state = notification_slot_button(state, DesktopPointerButtonState::Pressed);
    assert!(
        matches!(SHELL_BUTTONS.with(|buttons| buttons.borrow().armed().cloned()), Some(ShellButtonTarget::Notification(press)) if press.key.id == 1)
    );
    add_notification(&mut state, published_notification(2, "B", &[]), true);
    refresh_scene(&mut state);
    assert_eq!(
        notification_center_layout(&state).unwrap().rows,
        before.rows
    );
    assert_eq!(
        notification_center_snapshot(&state).items[0]
            .notification
            .key
            .id,
        1
    );
    let _ = shell_ui_inventory_within(&state, 256, false);
    assert_eq!(
        notification_center_layout(&state).unwrap().rows,
        before.rows,
        "synthetic inventory leaves the pending update protected"
    );
    fix_keyboard_clock(at + BAR_SETTLE * 2);
    state = notification_slot_button(state, DesktopPointerButtonState::Released);
    assert_eq!(
        notification_ids(&generation_state(&state).notifications),
        [2]
    );
    assert!(
        notification_center_layout(&state).unwrap().rows.is_empty(),
        "deleting A does not reveal pending B"
    );
    assert!(notification_center_snapshot(&state).items.is_empty());
    state = move_pointer(state, Point { x: 600.0, y: 400.0 });
    assert_eq!(
        notification_center_snapshot(&state).items[0]
            .notification
            .key
            .id,
        2
    );
    let close = notification_center_layout(&state).unwrap().rows[0]
        .card
        .close;
    state = move_pointer(state, centre_of(close));
    state = notification_slot_button(state, DesktopPointerButtonState::Pressed);
    state = notification_slot_button(state, DesktopPointerButtonState::Released);
    assert!(generation_state(&state).notifications.items.is_empty());
    close_notification_center(&mut state);
}

#[test]
fn notification_center_clear_all_leaves_an_arrival_that_was_never_shown() {
    let _clock = StableTargetClock::new();
    let at = fixed_keyboard_clock();
    let mut state = notification_slot_fixture();
    let layout = notification_center_layout(&state).unwrap();
    state = move_pointer(state, centre_of(layout.clear));
    add_notification(&mut state, published_notification(2, "B", &[]), true);
    refresh_scene(&mut state);
    let shown = |state: &DesktopState| notification_ids(&notification_center_snapshot(state));
    assert_eq!(
        shown(&state),
        [1],
        "B waits while the pointer rests on the center"
    );
    fix_keyboard_clock(at + BAR_SETTLE * 2);
    assert!(notification_clear_ready());
    state = press_in(state, layout.clear).0;
    assert_eq!(
        notification_ids(&generation_state(&state).notifications),
        [2],
        "Clear all removes only what the center showed"
    );
    assert!(
        shown(&state).is_empty(),
        "clearing A does not reveal pending B"
    );
    state = move_pointer(state, Point { x: 600.0, y: 400.0 });
    assert_eq!(shown(&state), [2], "B appears once the pointer leaves");
    close_notification_center(&mut state);
}

#[test]
fn notification_center_slots_hold_after_departure_and_flush_only_the_newest_view() {
    let _clock = StableTargetClock::new();
    let mut state = notification_slot_fixture();
    let before = notification_center_layout(&state).unwrap();
    state = move_pointer(state, centre_of(before.rows[0].card.close));
    state = notification_slot_button(state, DesktopPointerButtonState::Pressed);
    state = move_pointer(state, Point { x: 600.0, y: 400.0 });
    add_notification(
        &mut state,
        published_notification(2, "Transient", &[]),
        true,
    );
    refresh_scene(&mut state);
    update_generation_state(&mut state, |generation| {
        generation.notifications.remove(0);
    });
    add_notification(&mut state, published_notification(3, "Newest", &[]), true);
    refresh_scene(&mut state);
    assert_eq!(notification_ids(&notification_center_snapshot(&state)), [1]);
    state = notification_slot_button(state, DesktopPointerButtonState::Released);
    assert_eq!(
        notification_ids(&generation_state(&state).notifications),
        [3, 1]
    );
    assert_eq!(
        notification_ids(&notification_center_snapshot(&state)),
        [3, 1]
    );
    close_notification_center(&mut state);
}

#[test]
fn notification_center_slots_permanently_revoke_changed_actions_origins_and_closed_records() {
    let _clock = StableTargetClock::new();
    for change in ["action", "origin", "closed", "active_keys", "instance"] {
        let mut state = notification_slot_fixture();
        let row = notification_center_layout(&state).unwrap().rows[0].clone();
        state = move_pointer(state, centre_of(row.card.close));
        state = notification_slot_button(state, DesktopPointerButtonState::Pressed);
        let key = generation_state(&state).notifications.items[0]
            .notification
            .key
            .clone();
        update_generation_state(&mut state, |generation| {
            match change {
                "action" => generation.notifications.items[0].notification.actions.push(
                    notifications::NotificationAction {
                        key: "new".into(),
                        label: "New action".into(),
                    },
                ),
                "origin" => {
                    generation.notifications.items[0].origin =
                        NotificationOrigin::RemovableMessage {
                            creation: key.instance.clone(),
                        }
                }
                _ => {
                    let event = match change {
                        "closed" => notifications::NotificationEvent::Closed {
                            key: key.clone(),
                            reason: 3,
                        },
                        "active_keys" => notifications::NotificationEvent::ActiveKeys {
                            instance: key.instance.clone(),
                            ids: BTreeSet::new(),
                        },
                        _ => notifications::NotificationEvent::InstanceGone {
                            instance: key.instance.clone(),
                        },
                    };
                    generation
                        .notifications
                        .accept(event, 0, None, false, false, true);
                }
            }
            invalidate_notification_authority(generation);
        });
        refresh_scene(&mut state);
        assert!(!notification_center_layout(&state).unwrap().rows[0].available);
        assert!(
            !shell_widget_inspection(&state)
                .unwrap()
                .nodes
                .last()
                .unwrap()
                .interactive
        );
        // Reverting the declaration never resurrects this press or slot.
        update_generation_state(&mut state, |generation| {
            generation.notifications.items[0]
                .notification
                .actions
                .clear();
            generation.notifications.items[0].origin = NotificationOrigin::External;
            generation.notifications.items[0].active = true;
        });
        refresh_scene(&mut state);
        assert!(!notification_center_layout(&state).unwrap().rows[0].available);
        state = notification_slot_button(state, DesktopPointerButtonState::Released);
        assert_eq!(
            generation_state(&state).notifications.items.len(),
            1,
            "{change} redirected a revoked press"
        );
        state = move_pointer(state, Point { x: 600.0, y: 400.0 });
        assert!(notification_center_layout(&state).unwrap().rows[0].available);
        close_notification_center(&mut state);
    }
}

#[test]
fn notification_center_slots_cancel_evicted_closed_and_displaced_presses() {
    let _clock = StableTargetClock::new();
    for cancelled in ["eviction", "close", "output", "takeover", "other_row"] {
        let mut state = notification_slot_fixture();
        add_notification(&mut state, published_notification(2, "Second", &[]), true);
        // This arrival is deliberately revealed by reopening.
        close_notification_center(&mut state);
        open_notification_center(&mut state, 0);
        let layout = notification_center_layout(&state).unwrap();
        let old = layout.rows[1].card.close;
        state = move_pointer(state, centre_of(old));
        state = notification_slot_button(state, DesktopPointerButtonState::Pressed);
        match cancelled {
            "eviction" => {
                for id in 3..=34 {
                    update_generation_state(&mut state, |generation| {
                        generation.notifications.accept(
                            notifications::NotificationEvent::Notify {
                                notification: published_notification(id, "Arrival", &[]),
                                fresh: true,
                            },
                            0,
                            None,
                            false,
                            false,
                            true,
                        );
                        invalidate_notification_authority(generation);
                    });
                }
            }
            "close" => close_notification_center(&mut state),
            "output" => {
                state.outputs.clear();
                state.displays.clear();
            }
            "takeover" => retire_interaction_input(&mut state),
            _ => {
                state = move_pointer(state, centre_of(layout.rows[0].card.close));
            }
        }
        refresh_scene(&mut state);
        let keys = generation_state(&state)
            .notifications
            .items
            .iter()
            .map(|record| record.notification.key.clone())
            .collect::<Vec<_>>();
        state = notification_slot_button(state, DesktopPointerButtonState::Released);
        assert_eq!(
            generation_state(&state)
                .notifications
                .items
                .iter()
                .map(|record| record.notification.key.clone())
                .collect::<Vec<_>>(),
            keys,
            "{cancelled} allowed a mismatched release"
        );
        close_notification_center(&mut state);
    }
}

#[test]
fn notification_center_slots_keep_keyboard_selection_and_existing_arrival_readiness() {
    let _clock = StableTargetClock::new();
    let at = fixed_keyboard_clock();
    let mut state = notification_slot_fixture();
    let row = notification_center_layout(&state).unwrap().rows[0].clone();
    state = move_pointer(state, centre_of(row.card.close));
    add_notification(&mut state, published_notification(2, "B", &[]), true);
    refresh_scene(&mut state);
    assert_eq!(
        notification_center_snapshot(&state).items
            [notification_center_layout(&state).unwrap().selected]
            .notification
            .key
            .id,
        1
    );
    step_notification_center(&mut state, 0);
    handle_notification_hit(&mut state, NotificationHit::CenterSelect(0));
    handle_notification_hit(&mut state, NotificationHit::CenterDoNotDisturb);
    assert_eq!(
        notification_ids(&notification_center_snapshot(&state)),
        [1],
        "selection, navigation and DND cannot admit the pending arrival"
    );
    // A keyboard delete resolves the displayed selection to its key too.
    state = press_key(state, MOD_NONE, DELETE_EVDEV_CODE).0;
    assert_eq!(
        notification_ids(&generation_state(&state).notifications),
        [2]
    );
    assert!(!notification_target_ready(
        true,
        &generation_state(&state).notifications.items[0]
            .notification
            .key
    ));
    fix_keyboard_clock(at + BAR_SETTLE);
    assert!(notification_target_ready(
        true,
        &generation_state(&state).notifications.items[0]
            .notification
            .key
    ));
    close_notification_center(&mut state);
}

#[test]
fn notification_copy_keeps_every_accepted_word_and_the_chosen_record_identity() {
    let mut state = desk_state();
    // The provider has normalized line breaks and trimmed the accepted text.
    let mut original = published_notification(1, "Complete summary", &[]);
    original.body = "First instruction. Second instruction with a final recovery address.".into();
    assert!(original.body.chars().count() <= notifications::MAX_BODY_CHARS);
    assert!(
        original.is_valid(),
        "Copy starts from a provider-accepted snapshot"
    );
    add_notification(&mut state, original.clone(), true);
    open_notification_center(&mut state, 0);
    let content = notification_content(&state, &original.key).unwrap();
    assert_eq!(content.notification, original);
    assert_eq!(
        content.text(),
        format!(
            "{}\n{}\n{}",
            original.app_name, original.summary, original.body
        )
    );
    let (mut state, action, consumed) = press_key(state, MOD_CTRL, COPY_EVDEV_CODE);
    assert!(consumed);
    assert_eq!(action, content.copy());
    let mut replacement = original.clone();
    replacement.body = "Replacement that must not be copied by an old press".into();
    add_notification(&mut state, replacement, true);
    assert_eq!(
        content.copy(),
        copy_text_action(format!(
            "{}\n{}\n{}",
            original.app_name, original.summary, original.body
        ))
    );
    let lock = owned_generation_state(&locked_state()).lock;
    update_generation_state(&mut state, |generation| generation.lock = lock);
    assert!(notification_content(&state, &original.key).is_none());
}

#[test]
fn scoped_low_space_inspect_opens_the_exact_examined_directory() {
    let catalog = desktop_file_explorer_catalog();
    let mut state = desk_state();
    state.repository_catalog_id = catalog.identity.clone();
    state = migrate_state(state);
    let directory = Path::new(OsStr::from_bytes(b"/home/test/examined-\xff"));
    assert!(report_low_space(
        &mut state,
        LowSpaceNoticeScope::State,
        directory,
        71,
        4096,
        8192,
        true
    ));
    let record = owned_generation_state(&state).notifications.items[0].clone();
    assert!(
        matches!(&record.origin, NotificationOrigin::LowSpace { scope: LowSpaceNoticeScope::State, directory: bytes, device: 71, .. } if bytes == directory.as_os_str().as_bytes())
    );
    assert!(record.origin.valid_for(&record.notification));
    let serialized = serde_json::to_value(owned_generation_state(&state)).unwrap();
    let restored: GenerationState = serde_json::from_value(serialized).unwrap();
    assert_eq!(
        restored.notifications.items[0].origin, record.origin,
        "raw non-UTF-8 directory identity survives migration"
    );
    let mut foreign = record.notification.clone();
    foreign.summary = "A different producer cannot claim this storage action".into();
    update_generation_state(&mut state, |generation| {
        accept_notify(&mut generation.notifications, foreign, true);
    });
    assert_eq!(
        owned_generation_state(&state).notifications.items[0].origin,
        record.origin
    );
    let action = invoke_notification(&mut state, &record.notification.key, "inspect");
    let launch = expect_launch(&action);
    assert_eq!(launch.application_id, FILE_EXPLORER_APPLICATION_ID);
    assert_eq!(
        launch
            .parameters
            .get(REPOSITORY_APP_OPEN_PATH_PARAMETER)
            .unwrap(),
        directory.as_os_str().as_bytes()
    );
    assert!(!report_low_space(
        &mut state,
        LowSpaceNoticeScope::Home,
        Path::new("relative"),
        71,
        1,
        2,
        false
    ));
}

fn fingerprint_invitations_shown(state: &DesktopState) -> usize {
    owned_generation_state(state)
        .notifications
        .items
        .iter()
        .filter(|record| {
            matches!(
                record.origin,
                NotificationOrigin::FingerprintInvitation { .. }
            )
        })
        .count()
}

#[test]
fn fprintd_answering_that_there_is_no_reader_ends_the_fingerprint_invitation_silently() {
    let _clock = StableTargetClock::new();
    let mut state = migrate_state(desk_state());
    settle_fingerprint_reading(&mut state, crate::fingerprint_reader::Reading::NoDevice);
    assert!(persistent_state(&state).fingerprint_invitation_done);
    assert_eq!(fingerprint_invitations_shown(&state), 0);
}

#[test]
fn no_answer_from_fprintd_leaves_the_fingerprint_invitation_for_the_next_start() {
    let _clock = StableTargetClock::new();
    let mut state = migrate_state(desk_state());
    settle_fingerprint_reading(&mut state, crate::fingerprint_reader::Reading::NoReader);
    assert!(!persistent_state(&state).fingerprint_invitation_done);
    assert_eq!(fingerprint_invitations_shown(&state), 0);
}

#[test]
fn a_reader_without_the_accounts_fingers_is_invited_once() {
    let _clock = StableTargetClock::new();
    let mut state = migrate_state(desk_state());
    settle_fingerprint_reading(
        &mut state,
        crate::fingerprint_reader::Reading::NothingEnrolled,
    );
    assert!(persistent_state(&state).fingerprint_invitation_done);
    assert_eq!(fingerprint_invitations_shown(&state), 1);
}

#[test]
fn a_reader_with_the_accounts_fingers_ends_the_fingerprint_invitation_silently() {
    let _clock = StableTargetClock::new();
    let mut state = migrate_state(desk_state());
    settle_fingerprint_reading(&mut state, crate::fingerprint_reader::Reading::Enrolled);
    assert!(persistent_state(&state).fingerprint_invitation_done);
    assert_eq!(fingerprint_invitations_shown(&state), 0);
}

#[test]
fn a_print_notice_names_hidden_characters_in_the_job_name() {
    let _clock = StableTargetClock::new();
    let mut state = migrate_state(desk_state());
    assert!(report_print_job_attention(
        &mut state,
        "office",
        17,
        "Report\u{202E}fdp.exe",
        "Stopped"
    ));
    let record = &owned_generation_state(&state).notifications.items[0];
    assert!(
        record
            .notification
            .body
            .starts_with("Report\\u{202e}fdp.exe on office: Stopped."),
        "{}",
        record.notification.body
    );
}

#[test]
fn print_notice_actions_keep_the_exact_print_job_they_were_shown_for() {
    let _clock = StableTargetClock::new();
    let catalog = hold_catalog(vec![catalog_app(SETTINGS_APPLICATION_ID, 900, 700)]);
    let mut state = desk_state();
    state.repository_catalog_id = catalog.identity.clone();
    state = migrate_state(state);
    assert!(report_print_job_attention(
        &mut state,
        "office",
        17,
        "Same job name",
        "Stopped"
    ));
    let record = owned_generation_state(&state).notifications.items[0].clone();
    assert!(
        matches!(&record.origin, NotificationOrigin::PrintJob { destination, job: 17, .. } if destination == "office")
    );
    open_notification_center(&mut state, 0);
    let content = notification_content(&state, &record.notification.key).unwrap();
    let row = notification_center_layout(&state).unwrap().rows[0].clone();
    state.pointer = stable_target_point(row.card.actions[0]);
    let press = notification_button_at(&state).unwrap();
    update_generation_state(&mut state, |generation| {
        if let NotificationOrigin::PrintJob { job, .. } =
            &mut generation.notifications.items[0].origin
        {
            *job = 18;
        }
    });
    assert_eq!(
        content.invoke(&mut state, "inspect"),
        DesktopAction::None,
        "a disclosure cannot invoke a replacement job with the same words"
    );
    assert_eq!(
        dispatch_notification_press(&mut state, press),
        DesktopAction::None,
        "a held action keeps the original job identity"
    );
    close_notification_center(&mut state);
    let action = invoke_notification(&mut state, &record.notification.key, "inspect");
    assert!(
        matches!(action, DesktopAction::LaunchApplication { ref application_id, .. } if application_id == SETTINGS_APPLICATION_ID)
    );
    assert_eq!(
        owned_generation_state(&state).activation.pending[0].section,
        "printers"
    );
    assert!(
        owned_generation_state(&state).activation.pending[0]
            .device
            .is_none(),
        "no unsupported job preselection is claimed"
    );
    assert!(!report_print_job_attention(
        &mut state,
        "not/a/queue",
        0,
        "Same job name",
        "Stopped"
    ));
}
