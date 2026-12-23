fn power_test_state() -> DesktopState {
    let mut state = click_focus_state();
    state.power = seeddesk_core::desktop_protocol::PowerState {
        connected: true,
        suspend_available: true,
        sleep_delay: true,
        session_active: true,
        lid_owned: true,
        lid_closed: Some(false),
        docked: Some(false),
        on_battery: Some(true),
        ..Default::default()
    };
    state.displays[0].name = "card0-eDP-1".into();
    state = migrate_state(state);
    let _ = settle_power(&mut state);
    state
}

fn power_operations(action: DesktopAction) -> Vec<seeddesk_core::desktop_protocol::PowerOperation> {
    flatten_actions(action)
        .into_iter()
        .filter_map(|action| match action {
            DesktopAction::Power { operation } => Some(operation),
            _ => None,
        })
        .collect()
}

fn power_result(
    request: u64,
    outcome: seeddesk_core::desktop_protocol::PowerOutcome,
) -> seeddesk_core::desktop_protocol::PowerResult {
    seeddesk_core::desktop_protocol::PowerResult { request, outcome }
}

fn settle_power_result(
    state: &mut DesktopState,
    request: u64,
    outcome: seeddesk_core::desktop_protocol::PowerOutcome,
) -> Vec<seeddesk_core::desktop_protocol::PowerOperation> {
    state.power.last_result = Some(power_result(request, outcome));
    power_operations(settle_power(state))
}

fn raw_panel_backlight(percent: u8) -> seeddesk_core::desktop_protocol::Backlight {
    seeddesk_core::desktop_protocol::Backlight {
        id: "panel:1".into(),
        name: "panel".into(),
        kind: seeddesk_core::desktop_protocol::BacklightKind::Raw,
        percent,
    }
}

#[test]
fn power_manual_suspend_locks_before_the_operation_and_preserves_canonical_windows() {
    use seeddesk_core::desktop_protocol::PowerOperation;
    let mut state = power_test_state();
    let windows = state.windows.clone();
    let action = request_suspend(&mut state);
    refresh_scene(&mut state);
    assert!(owned_generation_state(&state).locked());
    assert_eq!(state.focused_window, None);
    assert_eq!(state.appearance.scene_plane, ScenePlane::Exclusive);
    assert_eq!(state.windows, windows);
    assert!(power_operations(action)
        .iter()
        .any(|a| matches!(a, PowerOperation::Suspend { .. })));
    assert!(power_operations(request_suspend(&mut state)).is_empty());
}

#[test]
fn power_suspend_ends_an_unlock_conversation_standing_at_an_already_locked_screen() {
    use seeddesk_core::desktop_protocol::PowerOperation;
    // Closing the lid on an already-locked screen raises no new curtain, so without explicit
    // cleanup the old PAM helper outlives suspend and causes the next unlock attempt to be refused
    // as too soon until it expires.
    let mut state = power_test_state();
    let _ = lock_desktop(&mut state);
    assert!(owned_generation_state(&state).locked());
    let mut state = password_prompt_state(state);
    assert_eq!(lock_of(&state).checking, Some(0));
    assert!(with_lock_conversation(|conversation| conversation
        .prompt
        .is_some()));
    let windows = state.windows.clone();

    let action = request_suspend(&mut state);
    let cancelled: Vec<u64> = flatten_actions(action.clone())
        .into_iter()
        .filter_map(|action| match action {
            DesktopAction::CancelSessionAuthentication { attempt } => Some(attempt),
            _ => None,
        })
        .collect();
    assert_eq!(
        cancelled,
        vec![0],
        "the broker is told which transaction ends"
    );
    assert!(power_operations(action)
        .iter()
        .any(|operation| matches!(operation, PowerOperation::Suspend { .. })));

    // And this side of it forgot the conversation with it, so the screen the
    // machine comes back to is asking nothing and holding nothing.
    assert_eq!(lock_of(&state).checking, None);
    assert_eq!(lock_secret_length(), 0);
    assert!(with_lock_conversation(|conversation| conversation
        .prompt
        .is_none()));
    assert!(owned_generation_state(&state).locked());
    assert_eq!(state.windows, windows);
}

#[test]
fn power_lid_suspend_supersedes_brightness_and_ignores_its_late_reply() {
    use seeddesk_core::desktop_protocol::{PowerOperation, PowerOutcome};
    let mut state = power_test_state();
    state.power.backlights = vec![raw_panel_backlight(50)];
    let _ = change_brightness(&mut state, true);
    let brightness = owned_generation_state(&state).power.pending.unwrap();
    state.power.lid_closed = Some(true);
    let actions = power_operations(settle_power(&mut state));
    let suspend = owned_generation_state(&state).power.pending.unwrap();
    assert!(suspend > brightness);
    assert!(actions.contains(&PowerOperation::Suspend { request: suspend }));
    assert!(owned_generation_state(&state).locked());
    assert!(owned_generation_state(&state)
        .power
        .brightness_target
        .is_none());
    settle_power_result(&mut state, brightness, PowerOutcome::Accepted);
    assert_eq!(owned_generation_state(&state).power.pending, Some(suspend));
}

#[test]
fn power_suspend_inhibitors_have_their_own_purpose_and_manual_lock_still_works() {
    let mut state = power_test_state();
    state.idle_inhibitors.push(inhibitor("seedterm", 1));
    assert!(
        !power_operations(request_suspend(&mut state)).is_empty(),
        "idle does not inhibit manual sleep"
    );
    let mut state = power_test_state();
    state
        .application_session_control
        .inhibitors
        .push(ApplicationInhibitor {
            application_id: "seedterm".into(),
            flags: 4,
            count: 1,
        });
    assert!(power_operations(request_suspend(&mut state)).is_empty());
    assert!(!owned_generation_state(&state).locked());
    let _ = lock_desktop(&mut state);
    assert!(owned_generation_state(&state).locked());
    state.application_session_control.inhibitors.clear();
    assert!(
        !power_operations(request_suspend(&mut state)).is_empty(),
        "dead client no longer blocks"
    );
}

#[test]
fn power_unavailable_capabilities_and_refused_suspend_are_honest() {
    use seeddesk_core::desktop_protocol::PowerOutcome;
    for change in [0, 1, 2, 3] {
        let mut state = power_test_state();
        match change {
            0 => state.power.connected = false,
            1 => state.power.suspend_available = false,
            2 => state.power.sleep_delay = false,
            _ => state.power.session_active = false,
        }
        assert!(power_operations(request_suspend(&mut state)).is_empty());
        assert_eq!(
            owned_generation_state(&state).power.notice,
            Some(PowerNotice::Unavailable)
        );
    }
    let mut state = power_test_state();
    let _ = request_suspend(&mut state);
    let request = owned_generation_state(&state).power.pending.unwrap();
    settle_power_result(&mut state, request, PowerOutcome::Failed);
    assert!(owned_generation_state(&state).locked());
    assert_eq!(owned_generation_state(&state).power.pending, None);
    assert_eq!(
        owned_generation_state(&state).power.notice,
        Some(PowerNotice::Failed)
    );
}

#[test]
fn power_external_sleep_recovery_and_reload_require_the_lock() {
    let mut state = power_test_state();
    let windows = state.windows.clone();
    state.power.lock_required = true;
    state.power.preparing = true;
    state.power.sleep_epoch = 1;
    state = migrate_state(state);
    assert!(owned_generation_state(&state).locked());
    state.power.lock_required = false;
    state.power.preparing = false;
    state.power.resume_serial = 1;
    let serialized = serde_json::to_vec(&state).unwrap();
    let restored = migrate_state(serde_json::from_slice(&serialized).unwrap());
    assert!(owned_generation_state(&restored).locked());
    assert_eq!(restored.focused_window, None);
    assert_eq!(restored.windows, windows);
}

#[test]
fn power_pending_suspend_is_not_replayed_by_reload_or_stale_results() {
    use seeddesk_core::desktop_protocol::PowerOutcome;
    let mut state = power_test_state();
    let _ = request_suspend(&mut state);
    let request = owned_generation_state(&state).power.pending.unwrap();
    let mut state =
        migrate_state(serde_json::from_value(serde_json::to_value(state).unwrap()).unwrap());
    assert!(settle_power_result(&mut state, request + 1, PowerOutcome::Accepted).is_empty());
    assert_eq!(owned_generation_state(&state).power.pending, Some(request));
    advance_power(&mut state, 60 * MICROS_PER_SECOND);
    assert_eq!(
        owned_generation_state(&state).power.pending_elapsed,
        0,
        "a shared wake cannot charge a new request for an older timer's lifetime"
    );
    advance_power(&mut state, 15 * MICROS_PER_SECOND);
    assert!(power_operations(settle_power(&mut state)).is_empty());
    assert_eq!(
        owned_generation_state(&state).power.notice,
        Some(PowerNotice::TimedOut)
    );
    assert!(owned_generation_state(&state).locked());
}

#[test]
fn power_sleep_preparation_keeps_the_late_reply_without_timing_out_or_unlocking() {
    use seeddesk_core::desktop_protocol::PowerOutcome;
    let mut state = power_test_state();
    let _ = request_suspend(&mut state);
    let request = owned_generation_state(&state).power.pending.unwrap();
    state.power.preparing = true;
    advance_power(&mut state, 60 * MICROS_PER_SECOND);
    let _ = settle_power(&mut state);
    assert_eq!(owned_generation_state(&state).power.pending, Some(request));
    assert!(owned_generation_state(&state).power.notice.is_none());
    state.power.preparing = false;
    settle_power_result(&mut state, request, PowerOutcome::Failed);
    assert_eq!(owned_generation_state(&state).power.pending, None);
    assert_eq!(
        owned_generation_state(&state).power.notice,
        Some(PowerNotice::Failed)
    );
    assert!(owned_generation_state(&state).locked());
}

#[test]
fn power_lid_policy_respects_ac_docking_other_owners_and_unplug() {
    use seeddesk_core::desktop_protocol::PowerOperation;
    for (battery, external, other_owner, expected, locked) in [
        (true, false, false, true, true),
        (false, false, false, true, true),
        (true, true, false, false, false),
        (false, true, false, false, false),
        (true, false, true, false, true),
    ] {
        let mut state = power_test_state();
        state.power.on_battery = Some(battery);
        state.power.lid_owned = !other_owner;
        state.power.other_lid_owner = other_owner;
        if external {
            state.displays[0].name = "card0-DP-1".into();
        }
        let _ = settle_power(&mut state);
        state.power.lid_closed = Some(true);
        let operations = power_operations(settle_power(&mut state));
        assert_eq!(
            operations
                .iter()
                .any(|a| matches!(a, PowerOperation::Suspend { .. })),
            expected
        );
        assert_eq!(owned_generation_state(&state).locked(), locked);
        assert!(
            power_operations(settle_power(&mut state)).is_empty(),
            "repeated closed lid does not request again"
        );
    }
    let mut state = power_test_state();
    state.power.docked = Some(true);
    state.power.lid_closed = Some(true);
    let _ = settle_power(&mut state);
    state.power.docked = Some(false);
    assert!(power_operations(settle_power(&mut state))
        .iter()
        .any(|a| matches!(a, PowerOperation::Suspend { .. })));

    // A lock raised for a lid suspend plays no lock scene: the sleep is
    // already pending when it goes up.
    forget_session_scenes();
    let _theme = AppearanceGuard::theme("sci-fi", |snapshot| {
        snapshot.preferences.reduced_motion = false;
    })
    .with_cleanup(forget_session_scenes);
    let mut state = power_test_state();
    state.power.lid_closed = Some(true);
    let operations = power_operations(settle_power(&mut state));
    assert!(operations
        .iter()
        .any(|a| matches!(a, PowerOperation::Suspend { .. })));
    assert!(owned_generation_state(&state).locked());
    assert_eq!(session_scene_running(&state), None);
}

/// Closing the lid with Suspend or Lock chosen locks at once, also when the
/// suspend that should follow cannot be sent.
#[test]
fn power_lid_close_locks_when_its_suspend_does_not_go_ahead() {
    use seeddesk_core::desktop_protocol::PowerOperation;
    type Condition = fn(&mut DesktopState);
    let cases: [(&str, Condition, Option<PowerNotice>); 8] = [
        (
            "sleep held off by another program",
            |state| state.power.sleep_inhibited = true,
            Some(PowerNotice::Inhibited),
        ),
        (
            "sleep held off by an application",
            |state| {
                state
                    .application_session_control
                    .inhibitors
                    .push(ApplicationInhibitor {
                        application_id: "seedterm".into(),
                        flags: seeddesk_core::session_control::INHIBIT_SUSPEND,
                        count: 1,
                    });
            },
            Some(PowerNotice::Inhibited),
        ),
        (
            "no room left to track application blockers",
            |state| state.application_session_control.capacity_exhausted = true,
            Some(PowerNotice::Inhibited),
        ),
        (
            "a sleep already under way",
            |state| state.power.preparing = true,
            Some(PowerNotice::Busy),
        ),
        (
            "no sleep delay, so no lid claim",
            |state| state.power.sleep_delay = false,
            None,
        ),
        (
            "no suspend, so no lid claim",
            |state| state.power.suspend_available = false,
            None,
        ),
        (
            "another program owns the lid",
            |state| {
                state.power.lid_owned = false;
                state.power.other_lid_owner = true;
            },
            None,
        ),
        (
            "Lock chosen while another program owns the lid",
            |state| {
                update_persistent_state(state, |p| p.power.lid_battery = LidAction::Lock);
                state.power.lid_owned = false;
                state.power.other_lid_owner = true;
            },
            None,
        ),
    ];
    for (case, condition, notice) in cases {
        let mut state = power_test_state();
        condition(&mut state);
        let _ = settle_power(&mut state);
        assert!(!owned_generation_state(&state).locked(), "{case}");
        state.power.lid_closed = Some(true);
        let operations = power_operations(settle_power(&mut state));
        assert!(owned_generation_state(&state).locked(), "{case}");
        assert!(
            !operations
                .iter()
                .any(|a| matches!(a, PowerOperation::Suspend { .. })),
            "{case}"
        );
        assert_eq!(
            owned_generation_state(&state).power.notice,
            notice,
            "{case}"
        );
    }

    let unlocked: [(&str, Condition); 3] = [
        ("lid handling switched off", |state| {
            update_persistent_state(state, |p| p.power.manage_lid = false);
        }),
        ("Keep running chosen", |state| {
            update_persistent_state(state, |p| p.power.lid_battery = LidAction::Nothing);
        }),
        ("an inactive session", |state| {
            state.power.session_active = false
        }),
    ];
    for (case, condition) in unlocked {
        let mut state = power_test_state();
        condition(&mut state);
        let _ = settle_power(&mut state);
        state.power.lid_closed = Some(true);
        let operations = power_operations(settle_power(&mut state));
        assert!(!owned_generation_state(&state).locked(), "{case}");
        assert!(
            !operations
                .iter()
                .any(|a| matches!(a, PowerOperation::Suspend { .. })),
            "{case}"
        );
    }
}

/// A lid suspend held off by a blocker follows once the last blocker ends,
/// while the lid stays shut, and never once the lid has opened.
#[test]
fn power_a_lid_suspend_held_off_follows_once_its_last_blocker_ends() {
    use seeddesk_core::desktop_protocol::PowerOperation;
    let suspends = |operations: &[PowerOperation]| {
        operations
            .iter()
            .filter(|a| matches!(a, PowerOperation::Suspend { .. }))
            .count()
    };

    let mut state = power_test_state();
    state.power.sleep_inhibited = true;
    let _ = settle_power(&mut state);
    state.power.lid_closed = Some(true);
    assert_eq!(suspends(&power_operations(settle_power(&mut state))), 0);
    assert!(owned_generation_state(&state).power.lid_suspend_held);
    assert_eq!(
        suspends(&power_operations(settle_power(&mut state))),
        0,
        "nothing follows while the blocker stands"
    );
    state.power.sleep_inhibited = false;
    assert_eq!(suspends(&power_operations(settle_power(&mut state))), 1);
    assert!(!owned_generation_state(&state).power.lid_suspend_held);
    assert_eq!(
        suspends(&power_operations(settle_power(&mut state))),
        0,
        "the held suspend is sent once"
    );

    let mut state = power_test_state();
    state.power.sleep_inhibited = true;
    let _ = settle_power(&mut state);
    state.power.lid_closed = Some(true);
    let _ = settle_power(&mut state);
    assert!(owned_generation_state(&state).power.lid_suspend_held);
    state.power.lid_closed = Some(false);
    let _ = settle_power(&mut state);
    assert!(!owned_generation_state(&state).power.lid_suspend_held);
    state.power.sleep_inhibited = false;
    assert_eq!(suspends(&power_operations(settle_power(&mut state))), 0);
}

#[test]
fn power_lid_preferences_apply_when_the_power_source_changes() {
    let mut state = power_test_state();
    update_persistent_state(&mut state, |p| {
        p.power.lid_battery = LidAction::Nothing;
        p.power.lid_ac = LidAction::Lock;
    });
    state.power.lid_closed = Some(true);
    let _ = settle_power(&mut state);
    assert!(!owned_generation_state(&state).locked());
    state.power.on_battery = Some(false);
    let _ = settle_power(&mut state);
    assert!(owned_generation_state(&state).locked());
}

#[test]
fn power_idle_blank_off_and_wake_use_actual_input_and_keep_the_lock() {
    use seeddesk_core::desktop_protocol::{DisplayPower, PowerOperation, PowerOutcome};
    let mut state = power_test_state();
    update_persistent_state(&mut state, |p| {
        p.power.blank_battery_seconds = 2;
        p.power.off_battery_seconds = 4;
    });
    state.activity.idle_micros = 2 * MICROS_PER_SECOND;
    let operations = power_operations(settle_power(&mut state));
    let request = operations
        .iter()
        .find_map(|a| match a {
            PowerOperation::Display {
                request,
                power: DisplayPower::Blank,
            } => Some(*request),
            _ => None,
        })
        .unwrap();
    assert!(owned_generation_state(&state).locked());
    state.power.display_power = DisplayPower::Blank;
    settle_power_result(&mut state, request, PowerOutcome::Accepted);
    let origin = owned_generation_state(&state).power.idle_origin;
    state = migrate_state(serde_json::from_value(serde_json::to_value(state).unwrap()).unwrap());
    assert_eq!(
        owned_generation_state(&state).power.idle_origin,
        origin,
        "reload preserves the remaining idle interval"
    );
    state.activity.idle_micros = 4 * MICROS_PER_SECOND;
    assert!(power_operations(settle_power(&mut state))
        .iter()
        .any(|a| matches!(
            a,
            PowerOperation::Display {
                power: DisplayPower::Off,
                ..
            }
        )));
    update_generation_state(&mut state, |g| g.power.last_display_result = None);
    state.power.display_power = DisplayPower::On;
    state.activity.serial += 1;
    state.activity.idle_micros = 0;
    assert!(power_operations(settle_power(&mut state)).is_empty());
    assert!(owned_generation_state(&state).locked());
}

#[test]
fn power_inhibitor_release_gets_full_idle_grace_and_no_background_reset() {
    let mut state = power_test_state();
    state.idle_inhibitors.push(inhibitor("seedterm", 1));
    state.activity.idle_micros = 10_000 * MICROS_PER_SECOND;
    assert!(power_operations(settle_power(&mut state)).is_empty());
    state.idle_inhibitors.clear();
    assert!(power_operations(settle_power(&mut state)).is_empty());
    state.activity.idle_micros += 299 * MICROS_PER_SECOND;
    assert!(power_operations(settle_power(&mut state)).is_empty());
    state.activity.idle_micros += MICROS_PER_SECOND;
    assert!(!power_operations(settle_power(&mut state)).is_empty());
}

#[test]
fn power_battery_warnings_have_hysteresis_and_never_invent_a_shutdown() {
    use seeddesk_core::desktop_protocol::CriticalPowerAction;
    let mut state = power_test_state();
    for (percent, level) in [
        (20, 1),
        (21, 1),
        (24, 1),
        (25, 0),
        (5, 2),
        (6, 2),
        (7, 2),
        (8, 1),
        (5, 2),
    ] {
        state.power.battery_percent = Some(percent);
        assert!(power_operations(settle_power(&mut state)).is_empty());
        assert_eq!(owned_generation_state(&state).power.battery_level, level);
    }
    state.power.critical_action = CriticalPowerAction::Ignore;
    assert!(power_notice(&state)
        .unwrap()
        .contains("save and connect power"));
    state.power.on_battery = Some(false);
    let _ = settle_power(&mut state);
    assert_eq!(owned_generation_state(&state).power.battery_level, 0);
    state.power.on_battery = None;
    state.power.battery_percent = None;
    let _ = settle_power(&mut state);
    assert!(power_notice(&state).is_none());
    state.power.battery_warning = 4;
    let _ = settle_power(&mut state);
    assert_eq!(
        owned_generation_state(&state).power.battery_level,
        2,
        "a host critical warning remains meaningful when the AC reading is unavailable"
    );
}

#[test]
fn power_backlights_are_selected_by_live_identity_and_never_substitute_a_missing_choice() {
    use seeddesk_core::desktop_protocol::{PowerOperation, PowerOutcome};
    let mut state = power_test_state();
    state.power.backlights = vec![raw_panel_backlight(2)];
    assert!(matches!(
        power_operations(change_brightness(&mut state, false)).as_slice(),
        [PowerOperation::Brightness { percent: 1, .. }]
    ));
    let request = owned_generation_state(&state).power.pending.unwrap();
    settle_power_result(&mut state, request, PowerOutcome::Failed);
    assert_eq!(
        owned_generation_state(&state).power.notice,
        Some(PowerNotice::BrightnessFailed)
    );
    assert!(power_notice(&state)
        .unwrap()
        .contains("Brightness could not be changed"));
    update_persistent_state(&mut state, |p| p.power.backlight = Some("gone:1".into()));
    assert!(power_operations(change_brightness(&mut state, true)).is_empty());
    assert_eq!(
        owned_generation_state(&state).power.notice,
        Some(PowerNotice::DeviceChanged)
    );
}

#[test]
fn power_boundary_discards_display_edits_and_old_unlock_answers_but_restores_focus() {
    let mut state = power_test_state();
    let settings = open_settings(&state, 0);
    update_generation_state(&mut state, |g| g.settings = settings);
    let focused = state.focused_window;
    let _ = lock_desktop(&mut state);
    let _ = offer_lock_passphrase(&mut state);
    let old = owned_generation_state(&state).lock.unwrap();
    state.power.lock_required = true;
    state = migrate_state(state);
    assert!(owned_generation_state(&state).settings.is_none());
    assert_eq!(owned_generation_state(&state).lock.unwrap().checking, None);
    assert_eq!(
        owned_generation_state(&state).lock.unwrap().restore_focus,
        focused
    );
    resolve_lock_attempt(
        &mut state,
        old.checking.unwrap(),
        AuthenticationOutcome::Accepted,
    );
    assert!(
        owned_generation_state(&state).locked(),
        "pre-sleep authentication cannot unlock after sleep"
    );
    state.power.lock_required = false;
    let _ = settle_power(&mut state);
    let _ = offer_lock_passphrase(&mut state);
    let current = owned_generation_state(&state)
        .lock
        .unwrap()
        .checking
        .unwrap();
    assert!(current > old.checking.unwrap());
    resolve_lock_attempt(&mut state, current, AuthenticationOutcome::Accepted);
    assert_eq!(state.focused_window, focused);
}

#[test]
fn power_settings_are_reachable_through_the_rendered_inventory_and_pointer_route() {
    let mut state = power_test_state();
    for label in ["Display settings", "Power"] {
        refresh_scene(&mut state);
        let inventory = shell_ui_inventory(&state);
        let node = inventory
            .nodes
            .iter()
            // A status button is named for what it opens and carries what it
            // currently reads after that, so the route is found by its name.
            .find(|node| node.label.starts_with(label) && node.role == "button")
            .unwrap_or_else(|| panic!("missing {label}: {inventory:?}"));
        let rectangle = node.region.spans[0].rectangle;
        let x = (f64::from(rectangle.x) + f64::from(rectangle.width) / 2.0)
            / f64::from(SCENE_UNITS_PER_PIXEL);
        let y = (f64::from(rectangle.y) + f64::from(rectangle.height) / 2.0)
            / f64::from(SCENE_UNITS_PER_PIXEL);
        (state, _) = press_button_at(state, x, y, 272);
    }
    assert!(owned_generation_state(&state).settings.is_some());
    assert!(owned_generation_state(&state).power.settings_page);
    assert!(state
        .wake_after_micros
        .is_some_and(|micros| micros <= 500_000));
    let (ready, _) = send_event(
        state,
        DesktopEvent::Wake {
            elapsed_micros: 500_000,
        },
    );
    state = ready;
    assert!(!power_controls_ready(&state));
    let (ready, _) = send_event(
        state,
        DesktopEvent::Wake {
            elapsed_micros: 500_000,
        },
    );
    state = ready;
    assert!(power_controls_ready(&state));
    open_power_page(&mut state, PowerPage::Panel);
    refresh_scene(&mut state);
    assert!(shell_ui_inventory(&state)
        .nodes
        .iter()
        .any(|node| node.label == "Brightness less"));
}

#[test]
fn power_settings_wait_for_stable_hardware_and_persist_only_explicit_choices() {
    let mut state = power_test_state();
    let settings = open_settings(&state, 0);
    update_generation_state(&mut state, |g| g.settings = settings);
    update_generation_state(&mut state, |g| g.power.settings_page = true);
    let _ = settle_power(&mut state);
    let layout = settings_layout(shell_outputs(&state)[0]).unwrap();
    open_power_page(&mut state, PowerPage::Idle);
    let row = power_row(&layout, 0);
    state.pointer = pt(
        f64::from(row.right() - 10),
        f64::from(row.y + row.height / 2),
    );
    let before = owned_persistent_state(&state).power;
    let _ = handle_power_settings(&mut state, &layout);
    assert_eq!(
        owned_persistent_state(&state).power,
        before,
        "newly changed controls remain disabled"
    );
    advance_power(&mut state, 60 * MICROS_PER_SECOND);
    assert!(
        !power_controls_ready(&state),
        "the first wake only establishes this control's clock"
    );
    advance_power(&mut state, 500_000);
    let targets = power_settings_targets(&state, &layout);
    assert!(targets
        .iter()
        .any(|(r, label, role, enabled)| r.contains(state.pointer)
            && label == "Blank on battery more"
            && *role == "button"
            && *enabled));
    let _ = handle_power_settings(&mut state, &layout);
    assert_eq!(
        owned_persistent_state(&state).power.blank_battery_seconds,
        600
    );
    let restored = migrate_state(
        serde_json::from_value(serde_json::to_value(state.clone()).unwrap()).unwrap(),
    );
    assert_eq!(
        owned_persistent_state(&restored).power,
        owned_persistent_state(&state).power
    );
    state.power.suspend_available = false;
    let _ = settle_power(&mut state);
    assert!(!power_settings_targets(&state, &layout)
        .iter()
        .any(|(_, label, _, enabled)| label == "Suspend" && *enabled));
}

#[test]
fn power_brightness_presses_accumulate_and_old_replies_cannot_replace_the_latest_target() {
    use seeddesk_core::desktop_protocol::{PowerOperation, PowerOutcome};
    let mut state = power_test_state();
    state.power.backlights = vec![raw_panel_backlight(50)];
    let _ = change_brightness(&mut state, true);
    let first = owned_generation_state(&state).power.pending.unwrap();
    assert!(matches!(
        power_operations(change_brightness(&mut state, true)).as_slice(),
        [PowerOperation::Brightness { percent: 60, .. }]
    ));
    settle_power_result(&mut state, first, PowerOutcome::Accepted);
    assert!(matches!(
        power_operations(change_brightness(&mut state, false)).as_slice(),
        [PowerOperation::Brightness { percent: 55, .. }]
    ));
}

#[test]
fn power_blank_and_off_scenes_pass_the_actual_protocol_validator() {
    use seeddesk_core::desktop_protocol::DisplayPower;
    for power in [DisplayPower::Blank, DisplayPower::Off] {
        let mut before = power_test_state();
        before.power.display_power = power;
        before.power.lock_required = true;
        let after = migrate_state(before.clone());
        validate_migration(&before, &after).unwrap();
        assert!(!after.appearance.cursor.is_empty());
        assert_eq!(after.appearance.scene_plane, ScenePlane::Exclusive);
    }
}

#[test]
fn power_display_reconciliation_uses_the_hardware_answer_when_another_reply_arrives() {
    use seeddesk_core::desktop_protocol::{DisplayPower, PowerOutcome};
    let mut state = power_test_state();
    update_generation_state(&mut state, |g| {
        g.power.last_display_result = Some(8);
        g.power.blank_requested = DisplayPower::Off;
    });
    state.power.display_power = DisplayPower::Off;
    settle_power_result(&mut state, 9, PowerOutcome::Accepted);
    assert_eq!(
        owned_generation_state(&state).power.last_display_result,
        None
    );
    state.power.display_power = DisplayPower::On;
    let _ = settle_power(&mut state);
    assert_eq!(
        owned_generation_state(&state).power.blank_requested,
        DisplayPower::On
    );
}

#[test]
fn refused_session_directive_shows_the_failure_and_preserves_the_lock_and_windows() {
    for locked in [false, true] {
        let mut state = power_test_state();
        if locked {
            let _ = lock_desktop(&mut state);
        }
        let windows = state.windows.clone();
        let (state, _) = send_event(state, DesktopEvent::SessionDirectiveRefused);
        assert_eq!(
            owned_generation_state(&state).power.notice,
            Some(PowerNotice::Failed)
        );
        assert_eq!(owned_generation_state(&state).locked(), locked);
        assert_eq!(state.windows, windows);
    }
}

/// A manual clock for the broker's physical-input age. No shell event, redraw
/// or power-service reply advances or resets this clock implicitly.
struct PowerFixture {
    state: DesktopState,
}

impl PowerFixture {
    fn new(seconds: u64) -> Self {
        let mut state = power_test_state();
        update_persistent_state(&mut state, |p| {
            p.lock_after_seconds = LockAfterSeconds(0);
            p.power.blank_ac_seconds = 0;
            p.power.blank_battery_seconds = 0;
            p.power.off_ac_seconds = 0;
            p.power.off_battery_seconds = 0;
            p.power.suspend_battery_seconds = seconds;
        });
        let _ = settle_power(&mut state);
        Self { state }
    }
    fn advance(&mut self, seconds: u64) -> Vec<seeddesk_core::desktop_protocol::PowerOperation> {
        let elapsed = seconds * MICROS_PER_SECOND;
        self.state.activity.idle_micros += elapsed;
        advance_power(&mut self.state, elapsed);
        power_operations(settle_power(&mut self.state))
    }
    fn settle(&mut self) -> Vec<seeddesk_core::desktop_protocol::PowerOperation> {
        power_operations(settle_power(&mut self.state))
    }
    fn input(&mut self) {
        self.state.activity.serial += 1;
        self.state.activity.idle_micros = 0;
        let _ = settle_power(&mut self.state);
    }
}

fn has_power_sleep(operations: &[seeddesk_core::desktop_protocol::PowerOperation]) -> bool {
    operations
        .iter()
        .any(|operation| operation.sleep_mode().is_some())
}

fn power_devices() -> Vec<seeddesk_core::desktop_protocol::BrightnessControl> {
    use seeddesk_core::desktop_protocol::{BrightnessControl, BrightnessKind};
    vec![
        BrightnessControl {
            id: "keyboard:1:1".into(),
            name: "Built in keyboard".into(),
            kind: BrightnessKind::Keyboard,
            level: 1,
            maximum: 2,
            writable: true,
            output: None,
        },
        BrightnessControl {
            id: "monitor:DP-1:7".into(),
            name: "Desk monitor".into(),
            kind: BrightnessKind::Monitor,
            level: 40,
            maximum: 100,
            writable: true,
            output: Some("card0-DP-1".into()),
        },
    ]
}

fn power_profile_state() -> seeddesk_core::desktop_protocol::PowerProfiles {
    use seeddesk_core::desktop_protocol::{PowerProfile, PowerProfileHold, PowerProfiles};
    PowerProfiles {
        available: vec![
            PowerProfile::PowerSaver,
            PowerProfile::Balanced,
            PowerProfile::Performance,
        ],
        active: PowerProfile::Balanced,
        performance_degraded: Some("High temperature".into()),
        holds: vec![
            PowerProfileHold {
                profile: PowerProfile::PowerSaver,
                application: "Video call".into(),
                reason: "Keep the fan quiet".into(),
            },
            PowerProfileHold {
                profile: PowerProfile::Performance,
                application: "Render".into(),
                reason: "Finish the export".into(),
            },
        ],
    }
}

fn power_settings_fixture(page: PowerPage) -> DesktopState {
    let mut state = PowerFixture::new(0).state;
    state.power.brightness_controls = power_devices();
    state.power.power_profiles = Some(power_profile_state());
    state.power.hibernate_available = true;
    state.power.suspend_then_hibernate_available = true;
    let settings = open_settings(&state, 0);
    update_generation_state(&mut state, |g| {
        g.settings = settings;
        g.power.settings_page = true;
    });
    open_power_page(&mut state, page);
    let _ = settle_power(&mut state);
    advance_power(&mut state, 0);
    advance_power(&mut state, 500_000);
    refresh_scene(&mut state);
    state
}

#[test]
fn power_all_manual_sleep_modes_use_host_capabilities_and_preserve_a_refused_lock() {
    use seeddesk_core::desktop_protocol::{PowerOutcome, SleepMode};
    for mode in [
        SleepMode::Suspend,
        SleepMode::Hibernate,
        SleepMode::SuspendThenHibernate,
    ] {
        for absent in 0..5 {
            let mut state = power_test_state();
            state.power.hibernate_available = true;
            state.power.suspend_then_hibernate_available = true;
            match absent {
                0 => {
                    state.power.suspend_available = false;
                    state.power.hibernate_available = false;
                    state.power.suspend_then_hibernate_available = false;
                }
                1 => state.power.connected = false,
                2 => state.power.sleep_delay = false,
                3 => state.power.session_active = false,
                _ => state.power.sleep_inhibited = true,
            }
            assert!(power_operations(request_sleep(&mut state, mode)).is_empty());
            assert!(!generation_state(&state).locked());
        }
        let mut state = power_test_state();
        state.power.hibernate_available = true;
        state.power.suspend_then_hibernate_available = true;
        state.idle_inhibitors.push(inhibitor("test", 1));
        let _ = lock_desktop(&mut state);
        state = password_prompt_state(state);
        let windows = state.windows.clone();
        let action = request_sleep(&mut state, mode);
        let operations = power_operations(action.clone());
        assert_eq!(operations.len(), 1);
        assert_eq!(operations[0].sleep_mode(), Some(mode));
        assert!(flatten_actions(action)
            .iter()
            .any(|action| matches!(action, DesktopAction::CancelSessionAuthentication { .. })));
        let request = operations[0].request().unwrap();
        settle_power_result(&mut state, request, PowerOutcome::Failed);
        assert!(generation_state(&state).locked());
        assert_eq!(state.windows, windows);
        assert_eq!(
            generation_state(&state).power.notice,
            Some(PowerNotice::Failed)
        );
    }
}

#[test]
fn power_idle_suspend_is_opt_in_independent_of_blanking_and_does_not_repeat_a_refusal() {
    use seeddesk_core::desktop_protocol::PowerOutcome;
    let mut fixture = PowerFixture::new(0);
    assert_eq!(persistent_state(&fixture.state).power.suspend_ac_seconds, 0);
    assert!(!has_power_sleep(&fixture.advance(100_000)));
    update_persistent_state(&mut fixture.state, |p| p.power.suspend_battery_seconds = 2);
    assert!(!has_power_sleep(&fixture.settle()));
    assert!(!has_power_sleep(&fixture.advance(1)));
    let operations = fixture.advance(1);
    assert!(has_power_sleep(&operations));
    assert!(generation_state(&fixture.state).locked());
    let request = operations
        .iter()
        .find(|p| p.sleep_mode().is_some())
        .unwrap()
        .request()
        .unwrap();
    settle_power_result(&mut fixture.state, request, PowerOutcome::Inhibited);
    for _ in 0..3 {
        assert!(!has_power_sleep(&fixture.advance(100)));
    }
    fixture.input();
    assert!(has_power_sleep(&fixture.advance(2)));
}

#[test]
fn power_idle_suspend_gives_full_grace_after_lifecycle_source_and_preference_changes() {
    for transition in 0..6 {
        let mut fixture = PowerFixture::new(2);
        assert!(!has_power_sleep(&fixture.advance(1)));
        match transition {
            0 => {
                reset_restored_power(&mut fixture.state);
            }
            1 => fixture.state.power.resume_serial += 1,
            2 => {
                fixture.state.power.session_active = false;
                let _ = settle_power(&mut fixture.state);
                fixture.state.power.session_active = true;
            }
            3 => {
                fixture.state.power.preparing = true;
                let _ = settle_power(&mut fixture.state);
                fixture.state.power.preparing = false;
            }
            4 => {
                update_persistent_state(&mut fixture.state, |p| p.power.suspend_ac_seconds = 2);
                fixture.state.power.on_battery = Some(false);
            }
            _ => {
                update_persistent_state(&mut fixture.state, |p| p.power.suspend_battery_seconds = 3)
            }
        }
        assert!(!has_power_sleep(&fixture.settle()));
        assert!(!has_power_sleep(&fixture.advance(1)));
        if transition == 5 {
            assert!(!has_power_sleep(&fixture.advance(1)));
        }
        assert!(
            has_power_sleep(&fixture.advance(1)),
            "transition {transition}"
        );
    }
    let mut fixture = PowerFixture::new(2);
    fixture.state.power.on_battery = None;
    let _ = settle_power(&mut fixture.state);
    assert!(!has_power_sleep(&fixture.advance(100)));
}

#[test]
fn power_idle_suspend_respects_each_blocker_even_locked_and_restarts_after_release() {
    for blocker in 0..6 {
        let mut fixture = PowerFixture::new(2);
        let _ = lock_desktop(&mut fixture.state);
        match blocker {
            0 => fixture.state.power.idle_inhibited = true,
            1 => fixture.state.power.sleep_inhibited = true,
            2 => fixture.state.idle_inhibitors.push(inhibitor("test", 1)),
            3 => fixture
                .state
                .application_session_control
                .inhibitors
                .push(ApplicationInhibitor {
                    application_id: "test".into(),
                    flags: INHIBIT_IDLE,
                    count: 1,
                }),
            4 => fixture.state.application_session_control.capacity_exhausted = true,
            _ => update_generation_state(&mut fixture.state, |g| {
                g.recording = Some(Recording {
                    audio_lost: vec![],
                    capture: 7,
                    output: 0,
                    path: "recording".into(),
                    region: Some(output()),
                    source: DesktopCaptureSource::DesktopRegion { region: output() },
                    quality: RecordingQuality::Balanced,
                    scale_percent: 100,
                    width: 100,
                    height: 100,
                    frames_per_second: 30,
                    microphone: None,
                    system: None,
                    finalizing: true,
                    stop_reason: None,
                })
            }),
        }
        assert!(!has_power_sleep(&fixture.advance(100)));
        fixture.state.power.idle_inhibited = false;
        fixture.state.power.sleep_inhibited = false;
        fixture.state.idle_inhibitors.clear();
        fixture.state.application_session_control.inhibitors.clear();
        fixture.state.application_session_control.capacity_exhausted = false;
        update_generation_state(&mut fixture.state, |g| g.recording = None);
        assert!(!has_power_sleep(&fixture.settle()));
        assert!(!has_power_sleep(&fixture.advance(1)));
        assert!(has_power_sleep(&fixture.advance(1)), "blocker {blocker}");
    }
}

#[test]
fn power_idle_suspend_uses_physical_input_age_and_unavailable_modes_do_not_act() {
    for unavailable in 0..4 {
        let mut fixture = PowerFixture::new(2);
        match unavailable {
            0 => fixture.state.power.connected = false,
            1 => fixture.state.power.session_active = false,
            2 => fixture.state.power.suspend_available = false,
            _ => fixture.state.power.sleep_delay = false,
        }
        assert!(!has_power_sleep(&fixture.advance(100)));
    }
    let mut fixture = PowerFixture::new(2);
    assert!(!has_power_sleep(&fixture.advance(1)));
    for _ in 0..5 {
        // Service updates and composition cannot impersonate physical input.
        let _ = settle_power(&mut fixture.state);
        refresh_scene(&mut fixture.state);
    }
    assert!(has_power_sleep(&fixture.advance(1)));
    let mut fixture = PowerFixture::new(2);
    let _ = fixture.advance(1);
    fixture.input();
    assert!(!has_power_sleep(&fixture.advance(1)));
    assert!(has_power_sleep(&fixture.advance(1)));
}

#[test]
fn power_profiles_show_individual_holds_and_never_persist_or_reapply_the_host_choice() {
    use seeddesk_core::desktop_protocol::{PowerOperation, PowerProfile};
    let mut state = power_settings_fixture(PowerPage::Profiles);
    let persistent = state.persistent_state.encode();
    let layout = settings_layout(settings_output(&state).unwrap().1).unwrap();
    let labels = power_settings_targets(&state, &layout);
    assert!(labels
        .iter()
        .any(|(_, label, _, enabled)| label == "Performance" && *enabled));
    assert!(matches!(
        power_operations(request_power_profile(&mut state, PowerProfile::PowerSaver)).as_slice(),
        [PowerOperation::Profile {
            profile: PowerProfile::PowerSaver,
            ..
        }]
    ));
    assert_eq!(state.persistent_state, persistent);
    reset_restored_power(&mut state);
    let operations = power_operations(settle_power(&mut state));
    assert!(!operations
        .iter()
        .any(|p| matches!(p, PowerOperation::Profile { .. })));
    assert_eq!(
        state.power.power_profiles.as_ref().unwrap().active,
        PowerProfile::Balanced
    );
    let detail = power_row(&layout, 4);
    state.pointer = stable_target_point(detail);
    advance_power(&mut state, 0);
    advance_power(&mut state, 500_000);
    let _ = handle_power_settings(&mut state, &layout);
    let text = &generation_state(&state).power.details_text;
    for expected in [
        "High temperature",
        "Video call",
        "Keep the fan quiet",
        "Render",
        "Finish the export",
    ] {
        assert!(text.contains(expected));
    }
}

#[test]
fn power_native_brightness_coalesces_latest_target_and_keeps_device_incarnations() {
    use seeddesk_core::desktop_protocol::{PowerOperation, PowerOutcome};
    let mut state = power_settings_fixture(PowerPage::Monitors);
    let id = "monitor:DP-1:7";
    let first = power_operations(request_device_brightness(&mut state, id, 41));
    let request = first[0].request().unwrap();
    assert!(power_operations(request_device_brightness(&mut state, id, 42)).is_empty());
    assert!(power_operations(request_device_brightness(&mut state, id, 43)).is_empty());
    let next = settle_power_result(&mut state, request, PowerOutcome::Accepted);
    assert!(
        matches!(next.as_slice(), [PowerOperation::DeviceBrightness { device, level: 43, .. }] if device == id)
    );
    state.power.brightness_controls[1].id = "monitor:DP-1:8".into();
    assert!(power_operations(settle_power(&mut state))
        .iter()
        .all(|p| !matches!(p, PowerOperation::DeviceBrightness { .. })));
    assert!(selected_power_device(
        &state,
        seeddesk_core::desktop_protocol::BrightnessKind::Monitor
    )
    .is_none());
    assert!(power_operations(request_device_brightness(&mut state, id, 44)).is_empty());
    assert_eq!(
        generation_state(&state).power.notice,
        Some(PowerNotice::DeviceChanged)
    );
}

#[test]
fn power_keyboard_native_levels_include_off_and_firmware_keys_never_double_step() {
    use seeddesk_core::desktop_protocol::{PowerOperation, PowerOutcome};
    let mut state = power_settings_fixture(PowerPage::Keyboard);
    let id = "keyboard:1:1";
    let operations = power_operations(request_device_brightness(&mut state, id, 0));
    assert!(matches!(
        operations.as_slice(),
        [PowerOperation::DeviceBrightness { level: 0, .. }]
    ));
    settle_power_result(
        &mut state,
        operations[0].request().unwrap(),
        PowerOutcome::Accepted,
    );
    assert!(power_operations(request_device_brightness(&mut state, id, 3)).is_empty());
    state.power.brightness_controls[0].writable = false;
    assert!(power_operations(request_device_brightness(&mut state, id, 1)).is_empty());
    update_generation_state(&mut state, |g| g.settings = None);
    for code in [228, 229, 230] {
        let (next, action, _) = press_key(state, MOD_NONE, code);
        state = next;
        assert!(!power_operations(action)
            .iter()
            .any(|p| matches!(p, PowerOperation::DeviceBrightness { .. })));
    }
}

#[test]
fn power_async_reply_purposes_do_not_finish_other_operations_or_mislabel_failures() {
    use seeddesk_core::desktop_protocol::{PowerOutcome, PowerProfile, SleepMode};
    let mut state = power_settings_fixture(PowerPage::Keyboard);
    let profile = power_operations(request_power_profile(&mut state, PowerProfile::Performance))[0]
        .request()
        .unwrap();
    let device = power_operations(request_device_brightness(&mut state, "keyboard:1:1", 0))[0]
        .request()
        .unwrap();
    let sleep = power_operations(request_sleep(&mut state, SleepMode::Hibernate))[0]
        .request()
        .unwrap();
    let _ = complete_power_request(&mut state, power_result(profile, PowerOutcome::Failed));
    assert_eq!(generation_state(&state).power.pending, Some(sleep));
    assert_eq!(
        generation_state(&state).power.notice,
        Some(PowerNotice::ProfileFailed)
    );
    let _ = complete_power_request(&mut state, power_result(device, PowerOutcome::Failed));
    assert_eq!(generation_state(&state).power.pending, Some(sleep));
    assert_eq!(
        generation_state(&state).power.notice,
        Some(PowerNotice::BrightnessFailed)
    );
    let _ = complete_power_request(&mut state, power_result(sleep, PowerOutcome::Failed));
    assert_eq!(generation_state(&state).power.pending, None);
    assert_eq!(
        generation_state(&state).power.notice,
        Some(PowerNotice::Failed)
    );
}

#[test]
fn power_settings_refresh_once_and_old_presses_cannot_gain_new_device_authority() {
    use seeddesk_core::desktop_protocol::PowerOperation;
    let mut state = power_settings_fixture(PowerPage::Keyboard);
    advance_power(&mut state, 20 * MICROS_PER_SECOND);
    let _ = settle_power(&mut state);
    update_generation_state(&mut state, |g| g.power.settings_page = false);
    let _ = settle_power(&mut state);
    update_generation_state(&mut state, |g| g.power.settings_page = true);
    let opening = power_operations(settle_power(&mut state));
    assert_eq!(
        opening
            .iter()
            .filter(|p| matches!(p, PowerOperation::RefreshBrightness { .. }))
            .count(),
        1
    );
    assert!(power_operations(settle_power(&mut state))
        .iter()
        .all(|p| !matches!(p, PowerOperation::RefreshBrightness { .. })));
    advance_power(&mut state, 0);
    advance_power(&mut state, 500_000);
    let layout = settings_layout(settings_output(&state).unwrap().1).unwrap();
    let row = power_row(&layout, 1);
    state.pointer = pt(
        f64::from(row.right() - 10),
        f64::from(row.y + row.height / 2),
    );
    assert!(press_shell_button(&state).is_some());
    state.power.brightness_controls[0].writable = false;
    let _ = settle_power(&mut state);
    state.power.brightness_controls[0].writable = true;
    let _ = settle_power(&mut state);
    advance_power(&mut state, 0);
    advance_power(&mut state, 500_000);
    assert!(
        release_shell_button(&state).is_none(),
        "even a held press longer than the guard cannot acquire new authority"
    );
    let inventory = shell_ui_inventory(&state);
    assert!(inventory.nodes.iter().any(|node| node
        .control_id
        .as_deref()
        .is_some_and(|id| id.contains(":power:keyboard:level:more:"))));
}

#[test]
fn power_all_subpages_fit_and_validate_real_serde_scenes_and_inventory() {
    for page in [
        PowerPage::Overview,
        PowerPage::Idle,
        PowerPage::Sleep,
        PowerPage::Profiles,
        PowerPage::Keyboard,
        PowerPage::Monitors,
        PowerPage::Panel,
    ] {
        let mut state = power_settings_fixture(page);
        state.power.brightness_controls[0].name = "LongKeyboardName".repeat(16);
        let before = state.clone();
        refresh_scene(&mut state);
        let encoded = serde_json::to_vec(&state).unwrap();
        let state: DesktopState = serde_json::from_slice(&encoded).unwrap();
        validate_migration(&before, &state).unwrap();
        let inventory = shell_ui_inventory(&state);
        validate_widget_inventory_payload(&inventory).unwrap();
        assert!(inventory.nodes_complete, "page {page:?}");
        let layout = settings_layout(settings_output(&state).unwrap().1).unwrap();
        for (rectangle, _, _, _) in power_settings_targets(&state, &layout) {
            assert!(rectangle.x >= layout.panel.x && rectangle.right() <= layout.panel.right());
            assert!(rectangle.y >= layout.panel.y && rectangle.bottom() <= layout.panel.bottom());
        }
    }
}

#[test]
fn power_details_keep_complete_long_values_with_keyboard_reachable_pagination() {
    let mut state = power_settings_fixture(PowerPage::Details);
    let text = "LongUnbrokenDeviceAndHoldDetail".repeat(100);
    update_generation_state(&mut state, |g| g.power.details_text = text.clone());
    let layout = settings_layout(settings_output(&state).unwrap().1).unwrap();
    let mut observed = String::new();
    loop {
        let before = state.clone();
        refresh_scene(&mut state);
        validate_migration(&before, &state).unwrap();
        let inventory = shell_ui_inventory(&state);
        validate_widget_inventory_payload(&inventory).unwrap();
        assert!(inventory.nodes_complete);
        let mut lines: Vec<_> = inventory
            .nodes
            .iter()
            .filter(|node| {
                node.role == "status"
                    && node.sources.first() == Some(&SETTINGS_DRAW.source())
                    && node.label != "Details"
            })
            .collect();
        lines.sort_by_key(|node| node.region.spans[0].rectangle.y);
        for line in lines {
            observed.push_str(&line.label);
        }
        let Some(next) = inventory
            .nodes
            .iter()
            .find(|node| node.label == "Next details" && node.interaction.enabled)
        else {
            break;
        };
        assert!(
            next.control_id.is_some(),
            "the shared keyboard focus ring receives a stable button"
        );
        state.pointer = stable_target_point(power_row(&layout, 11));
        let _ = handle_power_settings(&mut state, &layout);
    }
    assert_eq!(observed, text);
}

#[test]
fn power_completion_events_are_distinct_from_snapshot_summary_and_reload_restarts_idle_grace() {
    use seeddesk_core::desktop_protocol::{PowerOutcome, PowerProfile};
    let mut fixture = PowerFixture::new(2);
    assert!(!has_power_sleep(&fixture.advance(1)));
    let state = restore_state(fixture.state);
    fixture.state = state;
    assert!(fixture.state.wake_after_micros.is_some());
    assert!(
        !has_power_sleep(&fixture.advance(1)),
        "an actual generation restore gets a new full grace"
    );
    assert!(has_power_sleep(&fixture.advance(1)));

    let mut state = power_settings_fixture(PowerPage::Profiles);
    let profile = power_operations(request_power_profile(&mut state, PowerProfile::Performance))[0]
        .request()
        .unwrap();
    let device = power_operations(request_device_brightness(&mut state, "keyboard:1:1", 0))[0]
        .request()
        .unwrap();
    state.power.last_result = Some(power_result(device + 20, PowerOutcome::Accepted));
    let summary = state.power.last_result;
    let (state, _) = send_event(
        state,
        DesktopEvent::PowerCompleted {
            result: power_result(profile, PowerOutcome::Failed),
        },
    );
    assert_eq!(generation_state(&state).power.profile_pending, None);
    assert!(generation_state(&state)
        .power
        .device_pending
        .contains_key("keyboard:1:1"));
    assert_eq!(
        generation_state(&state).power.notice,
        Some(PowerNotice::ProfileFailed)
    );
    assert_eq!(
        state.power.last_result, summary,
        "completion handling cannot rewrite broker-owned state"
    );
}

#[test]
fn power_refreshes_have_one_worker_kind_and_firmware_keys_only_observe_keyboard_levels() {
    use seeddesk_core::desktop_protocol::{BrightnessKind, PowerOperation, PowerOutcome};
    let mut state = power_settings_fixture(PowerPage::Monitors);
    let initial = generation_state(&state).power.next_request;
    let _ = complete_power_request(&mut state, power_result(initial, PowerOutcome::Accepted));
    let keyboard = power_operations(refresh_power_brightness(
        &mut state,
        BrightnessKind::Keyboard,
    ));
    let monitor = power_operations(refresh_power_brightness(
        &mut state,
        BrightnessKind::Monitor,
    ));
    assert!(matches!(
        keyboard.as_slice(),
        [PowerOperation::RefreshBrightness {
            kind: BrightnessKind::Keyboard,
            ..
        }]
    ));
    assert!(matches!(
        monitor.as_slice(),
        [PowerOperation::RefreshBrightness {
            kind: BrightnessKind::Monitor,
            ..
        }]
    ));
    let levels = state.power.brightness_controls.clone();
    update_generation_state(&mut state, |g| g.settings = None);
    for code in [228, 229, 230] {
        let (next, action, consumed) = press_key(state, MOD_NONE, code);
        state = next;
        assert!(consumed);
        assert!(
            power_operations(action).is_empty(),
            "in-flight observation coalesces subsequent firmware keys"
        );
    }
    assert_eq!(
        state.power.brightness_controls, levels,
        "the desktop never takes a software step for native keys"
    );
    let again = power_operations(complete_power_request(
        &mut state,
        power_result(keyboard[0].request().unwrap(), PowerOutcome::Accepted),
    ));
    assert!(matches!(
        again.as_slice(),
        [PowerOperation::RefreshBrightness {
            kind: BrightnessKind::Keyboard,
            ..
        }]
    ));
    assert_eq!(
        generation_state(&state).power.refresh_pending.len(),
        2,
        "monitor and keyboard requests retain independent purpose"
    );
}

#[test]
fn power_controls_keep_their_own_capabilities_when_the_sleep_observer_is_unavailable() {
    use seeddesk_core::desktop_protocol::{
        BrightnessKind, PowerOperation, PowerOutcome, PowerProfile,
    };
    for (page, label) in [
        (PowerPage::Profiles, "Performance"),
        (PowerPage::Keyboard, "Brightness more"),
        (PowerPage::Monitors, "Brightness more"),
    ] {
        let mut state = power_settings_fixture(page);
        state.power.connected = false;
        let _ = settle_power(&mut state);
        advance_power(&mut state, 0);
        advance_power(&mut state, 500_000);
        let layout = settings_layout(settings_output(&state).unwrap().1).unwrap();
        assert!(power_settings_targets(&state, &layout)
            .iter()
            .any(|(_, name, _, enabled)| name == label && *enabled));
        assert!(!can_request_sleep(
            &state,
            seeddesk_core::desktop_protocol::SleepMode::Suspend
        ));
    }
    let mut state = power_settings_fixture(PowerPage::Profiles);
    state.power.connected = false;
    assert!(matches!(
        power_operations(request_power_profile(&mut state, PowerProfile::Performance)).as_slice(),
        [PowerOperation::Profile { .. }]
    ));
    for kind in [BrightnessKind::Keyboard, BrightnessKind::Monitor] {
        assert!(
            matches!(power_operations(refresh_power_brightness(&mut state, kind)).as_slice(), [PowerOperation::RefreshBrightness { kind: observed, .. }] if *observed == kind)
        );
    }
    let first = power_operations(request_device_brightness(&mut state, "keyboard:1:1", 0));
    assert_eq!(first.len(), 1);
    assert!(power_operations(request_device_brightness(&mut state, "keyboard:1:1", 1)).is_empty());
    let next = power_operations(complete_power_request(
        &mut state,
        power_result(first[0].request().unwrap(), PowerOutcome::Accepted),
    ));
    assert!(matches!(
        next.as_slice(),
        [PowerOperation::DeviceBrightness { level: 1, .. }]
    ));
    for preparing in [false, true] {
        let mut state = power_settings_fixture(PowerPage::Profiles);
        state.power.connected = false;
        state.power.preparing = preparing;
        state.power.session_active = preparing;
        assert!(
            power_operations(request_power_profile(&mut state, PowerProfile::Performance))
                .is_empty()
        );
        assert!(power_operations(refresh_power_brightness(
            &mut state,
            BrightnessKind::Keyboard
        ))
        .is_empty());
        assert!(
            power_operations(request_device_brightness(&mut state, "keyboard:1:1", 0)).is_empty()
        );
    }
}

/// The broker asks the host about sleep on no timer, so the desktop has to say when it begins to
/// show the answers: once for each opening, and never behind the lock screen.
#[test]
fn power_sleep_modes_are_asked_for_once_each_time_they_are_shown() {
    let mut state = power_test_state();
    let asked = |state: &DesktopState| {
        let mut response = DesktopResponse::Updated {
            state: state.clone(),
            action: DesktopAction::None,
            samples: Vec::new(),
        };
        ask_for_shown_sleep_modes(&mut response);
        let DesktopResponse::Updated { action, .. } = response else {
            unreachable!("an answer keeps its kind")
        };
        power_operations(action)
            .into_iter()
            .filter(|operation| {
                *operation == seeddesk_core::desktop_protocol::PowerOperation::AskSleepModes
            })
            .count()
    };
    assert_eq!(asked(&state), 0);
    open_start_menu(&mut state, 0);
    assert_eq!(asked(&state), 1);
    assert_eq!(asked(&state), 0, "the menu is still the same one");
    update_generation_state(&mut state, |g| g.menu_output = None);
    assert_eq!(asked(&state), 0);
    open_start_menu(&mut state, 0);
    assert_eq!(asked(&state), 1);
    update_generation_state(&mut state, |g| g.menu_output = None);
    assert_eq!(asked(&state), 0);
    update_generation_state(&mut state, |g| g.power.settings_page = true);
    assert_eq!(asked(&state), 0, "the page is not open without Settings");
    let _ = lock_desktop(&mut state);
    update_generation_state(&mut state, |g| g.menu_output = Some(0));
    assert_eq!(asked(&state), 0, "nothing offers sleep behind the curtain");
}

/// The journal has to tell a lock somebody asked for from one nobody did.
#[test]
fn power_and_idle_locks_name_their_reason_once() {
    let logged = || LOGGED_LOCKS.with_borrow_mut(std::mem::take);
    let _ = logged();

    let mut state = power_test_state();
    let _ = lock_desktop(&mut state);
    let _ = lock_desktop(&mut state);
    assert_eq!(
        logged(),
        [LockReason::Person],
        "a standing lock is not a new one"
    );

    let mut state = power_test_state();
    let _ = request_suspend(&mut state);
    assert_eq!(logged(), [LockReason::Sleep]);

    let mut state = power_test_state();
    state.activity.idle_micros = 24 * 60 * 60 * MICROS_PER_SECOND;
    let _ = settle_power(&mut state);
    assert!(generation_state(&state).locked());
    assert_eq!(logged(), [LockReason::Idle]);

    let mut state = power_test_state();
    update_persistent_state(&mut state, |p| p.power.lid_battery = LidAction::Lock);
    state.power.lid_closed = Some(true);
    let _ = settle_power(&mut state);
    assert!(generation_state(&state).locked());
    assert_eq!(logged(), [LockReason::Lid]);
}
