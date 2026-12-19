mod charge_consumer_tests {
    use super::*;
    use seeddesk_core::desktop_protocol::{
        validate_power_operation, ChargeThresholdControl, PowerOperation, PowerOutcome, PowerResult,
    };

    fn batteries() -> Vec<ChargeThresholdControl> {
        vec![
            ChargeThresholdControl {
                id: "charge:42".into(),
                name: "Battery".into(),
                supported: true,
                enabled: Some(false),
                start: Some(60),
                end: Some(80),
            },
            ChargeThresholdControl {
                id: "charge:43".into(),
                name: "Second battery".into(),
                supported: false,
                enabled: None,
                start: None,
                end: None,
            },
            ChargeThresholdControl {
                id: "charge:44".into(),
                name: "Dock battery".into(),
                supported: true,
                enabled: Some(true),
                start: None,
                end: None,
            },
        ]
    }

    fn ready(state: &mut DesktopState) {
        let _ = settle_power(state);
        advance_power(state, 0);
        advance_power(state, 500_000);
        refresh_scene(state);
    }

    fn fixture() -> DesktopState {
        let mut state = power_settings_fixture(PowerPage::Overview);
        state.power.charge_thresholds = batteries();
        cycle_charge_battery(&mut state, true);
        ready(&mut state);
        state
    }

    fn operations(action: DesktopAction) -> Vec<PowerOperation> {
        power_operations(action)
            .into_iter()
            .filter(|p| matches!(p, PowerOperation::ChargeThreshold { .. }))
            .collect()
    }

    fn send(state: &mut DesktopState, id: &str, enabled: bool) -> u64 {
        let operations = operations(request_charge_threshold(state, id, enabled));
        let [PowerOperation::ChargeThreshold {
            request,
            device,
            enabled: value,
        }] = operations.as_slice()
        else {
            panic!("one explicit charge operation expected: {operations:?}");
        };
        assert_eq!(device, id);
        assert_eq!(*value, enabled);
        validate_power_operation(&operations[0]).unwrap();
        *request
    }

    fn complete(state: DesktopState, request: u64, outcome: PowerOutcome) -> DesktopState {
        let (state, action) = send_event(
            state,
            DesktopEvent::PowerCompleted {
                result: PowerResult { request, outcome },
            },
        );
        assert!(
            operations(action).is_empty(),
            "a completion never retries a charge write"
        );
        state
    }

    #[test]
    fn exact_completion_keeps_readback_and_never_mutates_or_persists_a_requested_value() {
        let mut state = fixture();
        let preferences = state.persistent_state.encode();
        let observation = state.power.clone();
        let request = send(&mut state, "charge:42", true);
        assert_eq!(state.power, observation);
        assert_eq!(state.persistent_state, preferences);
        assert_eq!(
            selected_charge_control(&state).unwrap().enabled,
            Some(false)
        );
        assert!(!can_change_charge_threshold(&state));
        state.power.charge_thresholds[0].enabled = Some(true);
        state.power.last_result = Some(PowerResult {
            request: request + 99,
            outcome: PowerOutcome::Failed,
        });
        let summary = state.power.last_result;
        state = complete(state, request, PowerOutcome::Accepted);
        let generation = generation_state(&state);
        let charge = &generation.power.charge;
        assert!(charge.pending.is_none());
        let receipt = charge.last.as_ref().unwrap();
        assert_eq!(receipt.request, request);
        assert_eq!(receipt.outcome, PowerOutcome::Accepted);
        assert_eq!(receipt.readback.as_ref().unwrap().enabled, Some(true));
        assert_eq!(receipt.readback.as_ref().unwrap().start, Some(60));
        assert_eq!(receipt.readback.as_ref().unwrap().end, Some(80));
        assert_eq!(state.power.last_result, summary);
        assert_eq!(state.persistent_state, preferences);
        state.power.charge_thresholds.clear();
        let _ = settle_power(&mut state);
        assert_eq!(
            charge_limit_label(&state),
            "Unavailable",
            "a retained reading is never current evidence"
        );
        assert_eq!(
            generation_state(&state)
                .power
                .charge
                .last
                .as_ref()
                .unwrap()
                .readback
                .as_ref()
                .unwrap()
                .enabled,
            Some(true)
        );
        validate_private_state(&state).unwrap();
    }

    #[test]
    fn pending_battery_survives_query_invalidation_and_replacement_until_its_exact_result() {
        let mut state = fixture();
        let request = send(&mut state, "charge:42", true);
        state.power.charge_thresholds.clear();
        state.power.last_result = Some(PowerResult {
            request,
            outcome: PowerOutcome::Accepted,
        });
        assert!(operations(settle_power(&mut state)).is_empty());
        assert!(
            generation_state(&state).power.charge.pending.is_some(),
            "the summary is not a PowerCompleted event"
        );
        assert_eq!(
            generation_state(&state).power.charge.selected.as_deref(),
            Some("charge:42")
        );
        cycle_charge_battery(&mut state, true);
        let mut replacement = batteries()[0].clone();
        replacement.id = "charge:99".into();
        state.power.charge_thresholds = vec![replacement];
        let _ = settle_power(&mut state);
        state = complete(state, request + 1, PowerOutcome::Accepted);
        cycle_charge_battery(&mut state, true);
        assert_eq!(
            generation_state(&state).power.charge.selected.as_deref(),
            Some("charge:42")
        );
        assert!(selected_charge_control(&state).is_none());
        assert!(operations(request_charge_threshold(&mut state, "charge:99", true)).is_empty());
        validate_private_state(&state).unwrap();
        state = complete(state, request, PowerOutcome::DeviceChanged);
        assert!(generation_state(&state).power.charge.pending.is_none());
        assert_eq!(
            generation_state(&state)
                .power
                .charge
                .last
                .as_ref()
                .unwrap()
                .outcome,
            PowerOutcome::DeviceChanged
        );
        assert!(!can_change_charge_threshold(&state));
        assert!(operations(settle_power(&mut state)).is_empty());
        cycle_charge_battery(&mut state, true);
        assert_eq!(selected_charge_control(&state).unwrap().id, "charge:99");
        let next = send(&mut state, "charge:99", true);
        assert!(
            next > request + 1,
            "even a foreign completion occupies its request identity"
        );
        state = complete(state, request + 1, PowerOutcome::Accepted);
        assert_eq!(
            generation_state(&state)
                .power
                .charge
                .pending
                .as_ref()
                .unwrap()
                .request,
            next
        );
        state = complete(state, request, PowerOutcome::Accepted);
        assert_eq!(
            generation_state(&state)
                .power
                .charge
                .pending
                .as_ref()
                .unwrap()
                .request,
            next
        );
    }

    #[test]
    fn no_op_duplicate_missing_and_unavailable_requests_never_send_a_write() {
        let mut state = fixture();
        let before = state.generation_state.encode();
        assert!(operations(request_charge_threshold(&mut state, "charge:42", false)).is_empty());
        assert_eq!(
            state.generation_state, before,
            "a known no-op changes no accounting or result"
        );
        for id in ["charge:43", "charge:missing"] {
            assert!(operations(request_charge_threshold(&mut state, id, true)).is_empty());
        }
        state.power.charge_thresholds[0].enabled = None;
        assert!(operations(request_charge_threshold(&mut state, "charge:42", true)).is_empty());
        assert_eq!(charge_limit_label(&state), "Unknown");
        assert!(!can_change_charge_threshold(&state));
        state.power.charge_thresholds[0].enabled = Some(false);
        for preparing in [false, true] {
            state.power.session_active = preparing;
            state.power.preparing = preparing;
            assert!(operations(request_charge_threshold(&mut state, "charge:42", true)).is_empty());
        }
        state.power.session_active = true;
        state.power.preparing = false;
        // Optional charge capability is independent of logind's sleep observer.
        state.power.connected = false;
        let request = send(&mut state, "charge:42", true);
        let before = state.generation_state.encode();
        for (id, enabled) in [
            ("charge:42", true),
            ("charge:42", false),
            ("charge:44", false),
        ] {
            assert!(operations(request_charge_threshold(&mut state, id, enabled)).is_empty());
            assert_eq!(state.generation_state, before);
        }
        state = complete(state, request, PowerOutcome::Unavailable);
        assert!(charge_notice(&generation_state(&state).power.charge)
            .unwrap()
            .contains("unavailable"));
        assert!(operations(settle_power(&mut state)).is_empty());
    }

    #[test]
    fn each_terminal_outcome_is_retained_and_uncertain_changes_say_firmware_may_have_changed() {
        for outcome in [
            PowerOutcome::Accepted,
            PowerOutcome::Unavailable,
            PowerOutcome::Inhibited,
            PowerOutcome::Failed,
            PowerOutcome::Busy,
            PowerOutcome::DeviceChanged,
        ] {
            let mut state = fixture();
            let request = send(&mut state, "charge:42", true);
            state.power.charge_thresholds[0].enabled = Some(true);
            state = complete(state, request, outcome);
            let generation = generation_state(&state);
            let receipt = generation.power.charge.last.as_ref().unwrap();
            assert_eq!(receipt.outcome, outcome);
            assert_eq!(receipt.readback.as_ref().unwrap().enabled, Some(true));
            assert!(generation.power.charge.pending.is_none());
            let text = charge_details_text(&state);
            match outcome {
                PowerOutcome::Accepted => assert!(text.contains("Confirmed")),
                PowerOutcome::Failed => assert!(text.contains("firmware may have changed")),
                PowerOutcome::Inhibited => assert!(text.contains("Permission")),
                PowerOutcome::DeviceChanged => assert!(text.contains("Battery changed")),
                PowerOutcome::Busy => assert!(text.contains("in progress")),
                PowerOutcome::Unavailable => assert!(text.contains("unavailable")),
            }
            for _ in 0..2 {
                assert!(operations(settle_power(&mut state)).is_empty());
            }
            validate_private_state(&state).unwrap();
        }
    }

    #[test]
    fn timeout_sleep_and_restore_keep_the_receipt_without_a_fabricated_success_or_retry() {
        let mut state = fixture();
        let request = send(&mut state, "charge:42", true);
        advance_power(&mut state, 100 * MICROS_PER_SECOND);
        assert!(
            !generation_state(&state)
                .power
                .charge
                .pending
                .as_ref()
                .unwrap()
                .unconfirmed(),
            "first shared wake establishes a baseline"
        );
        state.power.preparing = true;
        advance_power(&mut state, 100 * MICROS_PER_SECOND);
        state.power.charge_thresholds.clear();
        state.power.last_result = Some(PowerResult {
            request: request + 1,
            outcome: PowerOutcome::Accepted,
        });
        let restored = restore_state(state);
        state = restored;
        assert_eq!(
            generation_state(&state)
                .power
                .charge
                .pending
                .as_ref()
                .unwrap()
                .request,
            request
        );
        state.power.preparing = false;
        state.power.resume_serial += 1;
        advance_power(&mut state, 100 * MICROS_PER_SECOND);
        assert!(!generation_state(&state)
            .power
            .charge
            .pending
            .as_ref()
            .unwrap()
            .unconfirmed());
        advance_power(&mut state, 16 * MICROS_PER_SECOND);
        assert!(operations(settle_power(&mut state)).is_empty());
        assert!(generation_state(&state)
            .power
            .charge
            .pending
            .as_ref()
            .unwrap()
            .unconfirmed());
        assert!(generation_state(&state).power.charge.last.is_none());
        assert!(charge_notice(&generation_state(&state).power.charge)
            .unwrap()
            .contains("Firmware may have changed"));
        assert!(!can_change_charge_threshold(&state));
        let restored = restore_state(state);
        state = restored;
        assert!(generation_state(&state)
            .power
            .charge
            .pending
            .as_ref()
            .unwrap()
            .unconfirmed());
        state = complete(state, request, PowerOutcome::Failed);
        assert!(generation_state(&state).power.charge.pending.is_none());
        assert!(generation_state(&state)
            .power
            .charge
            .last
            .as_ref()
            .unwrap()
            .readback
            .is_none());
        assert!(charge_details_text(&state).contains("Readback details unavailable"));
        assert!(operations(settle_power(&mut state)).is_empty());
        validate_private_state(&state).unwrap();
    }

    #[test]
    fn snapshot_and_completion_event_orders_produce_the_same_confirmed_reading() {
        let mut base = fixture();
        let request = send(&mut base, "charge:42", true);
        let mut snapshot_first = base.clone();
        snapshot_first.power.charge_thresholds[0].enabled = Some(true);
        let _ = settle_power(&mut snapshot_first);
        snapshot_first = complete(snapshot_first, request, PowerOutcome::Accepted);
        let mut event_first = complete(base, request, PowerOutcome::Accepted);
        event_first.power.charge_thresholds[0].enabled = Some(true);
        let _ = settle_power(&mut event_first);
        assert_eq!(
            generation_state(&snapshot_first).power.charge,
            generation_state(&event_first).power.charge
        );
        assert_eq!(charge_limit_label(&event_first), "Enabled");
    }

    #[test]
    fn selection_uses_exact_ids_in_both_directions_and_displays_all_provider_facts() {
        let mut state = fixture();
        assert_eq!(charge_controls(&state).len(), 3);
        cycle_charge_battery(&mut state, true);
        assert_eq!(selected_charge_control(&state).unwrap().id, "charge:43");
        assert_eq!(charge_limit_label(&state), "Unavailable");
        cycle_charge_battery(&mut state, true);
        assert_eq!(selected_charge_control(&state).unwrap().id, "charge:44");
        assert_eq!(charge_limit_label(&state), "Enabled");
        let thresholds = charge_thresholds_label(selected_charge_control(&state));
        assert_eq!(
            thresholds,
            "Start: firmware / unreported; end: firmware / unreported"
        );
        assert!(!thresholds.contains("80"));
        state.power.charge_thresholds.reverse();
        state.power.charge_thresholds[0].name = "Updated dock battery".into();
        let _ = settle_power(&mut state);
        assert_eq!(selected_charge_control(&state).unwrap().id, "charge:44");
        assert_eq!(charge_battery_label(&state), "Updated dock battery");
        cycle_charge_battery(&mut state, false);
        assert_eq!(selected_charge_control(&state).unwrap().id, "charge:42");
        let before = state.clone();
        refresh_scene(&mut state);
        validate_migration(&before, &state).unwrap();
        let layout = settings_layout(settings_output(&state).unwrap().1).unwrap();
        assert!(power_settings_targets(&state, &layout)
            .iter()
            .all(|(r, _, _, _)| r.bottom() <= layout.close.bottom()));
    }

    #[test]
    fn overview_keyboard_pointer_and_inspection_share_charge_controls_and_reject_old_presses() {
        let mut state = fixture();
        state = ring_key(state, super_b(), FOCUS_BAR_EVDEV_CODE).0;
        state = walk_to(state, |node| node.label == "Choose battery more");
        let (next, action, consumed) = ring_key(state, MOD_NONE, RETURN_EVDEV_CODE);
        state = next;
        assert!(consumed);
        assert!(operations(action).is_empty());
        assert_eq!(selected_charge_control(&state).unwrap().id, "charge:43");
        ready(&mut state);
        state = walk_to(state, |node| node.label == "Choose battery less");
        state = ring_key(state, MOD_NONE, RETURN_EVDEV_CODE).0;
        assert_eq!(selected_charge_control(&state).unwrap().id, "charge:42");
        state = ring_key(state, MOD_NONE, ESCAPE_EVDEV_CODE).0;
        ready(&mut state);
        let layout = settings_layout(settings_output(&state).unwrap().1).unwrap();
        let chooser = power_row(&layout, 8);
        state.pointer = pt(
            f64::from(chooser.right() - 10),
            f64::from(chooser.y + chooser.height / 2),
        );
        assert!(operations(handle_power_settings(&mut state, &layout)).is_empty());
        assert_eq!(selected_charge_control(&state).unwrap().id, "charge:43");
        ready(&mut state);
        let inventory = shell_ui_inventory(&state);
        validate_widget_inventory_payload(&inventory).unwrap();
        assert!(inventory
            .nodes
            .iter()
            .any(|n| n.label.starts_with("Charge limit:") && !n.interaction.enabled));
        state.pointer.x = f64::from(chooser.right() - 45);
        let _ = handle_power_settings(&mut state, &layout);
        assert_eq!(selected_charge_control(&state).unwrap().id, "charge:42");
        ready(&mut state);
        let inventory = shell_ui_inventory(&state);
        assert!(inventory
            .nodes
            .iter()
            .any(|n| n.label == "Choose battery more" && n.control_id.is_some()));
        let limit = power_row(&layout, 9);
        state.pointer = stable_target_point(limit);
        assert!(press_shell_button(&state).is_some());
        state.power.charge_thresholds[0].enabled = None;
        let _ = settle_power(&mut state);
        state.power.charge_thresholds[0].enabled = Some(false);
        ready(&mut state);
        assert!(
            release_shell_button(&state).is_none(),
            "an earlier press cannot gain replacement authority"
        );
        let request = send(&mut state, "charge:42", true);
        ready(&mut state);
        let targets = power_settings_targets(&state, &layout);
        assert!(
            targets
                .iter()
                .filter(|(_, l, _, _)| l.starts_with("Choose battery")
                    || l.starts_with("Charge limit:"))
                .all(|(_, _, _, enabled)| !enabled)
        );
        state = complete(state, request, PowerOutcome::Failed);
        ready(&mut state);
        state.pointer = stable_target_point(power_row(&layout, 10));
        let _ = handle_power_settings(&mut state, &layout);
        assert_eq!(generation_state(&state).power.page, PowerPage::Details);
        assert!(generation_state(&state)
            .power
            .details_text
            .contains("firmware may have changed"));
        assert!(generation_state(&state).power.details_text.contains("60%"));
    }

    #[test]
    fn opaque_receipts_use_public_control_validation_and_reject_foreign_or_impossible_accounting() {
        let mut state = fixture();
        let request = send(&mut state, "charge:42", true);
        validate_private_state(&state).unwrap();
        let good = generation_state(&state).power.clone();
        for bad_id in ["../battery", "battery\n", ""] {
            let mut policy = good.clone();
            policy.charge.selected = Some(bad_id.into());
            assert!(validate_charge_policy(&policy).is_err());
        }
        let mut policy = good.clone();
        policy.charge.selected = Some("battery. -_:42".into());
        policy.charge.pending.as_mut().unwrap().battery.id = "battery. -_:42".into();
        validate_charge_policy(&policy).unwrap();
        for change in 0..6 {
            let mut policy = good.clone();
            match change {
                0 => policy.charge.pending.as_mut().unwrap().request = 0,
                1 => policy.charge.pending.as_mut().unwrap().request = policy.next_request + 1,
                2 => policy.charge.pending.as_mut().unwrap().battery.start = Some(101),
                3 => policy.charge.pending.as_mut().unwrap().battery.enabled = Some(true),
                4 => policy.pending = Some(request),
                _ => policy.charge.selected = Some("charge:43".into()),
            }
            assert!(
                validate_charge_policy(&policy).is_err(),
                "invalid accounting {change}"
            );
        }
        state = complete(state, request, PowerOutcome::Accepted);
        update_generation_state(&mut state, |g| {
            g.power
                .charge
                .last
                .as_mut()
                .unwrap()
                .readback
                .as_mut()
                .unwrap()
                .id = "charge:43".into()
        });
        assert!(validate_private_state(&state).is_err());
    }
}
