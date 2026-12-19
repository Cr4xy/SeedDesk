fn auto_display_panel_state() -> DesktopState {
    use seeddesk_core::desktop_protocol::{
        Backlight, BacklightKind, DisplayHardwareCapabilities, DisplayHardwareFact,
        DisplayMonitorIdentity, PanelBacklight, PhysicalDisplayInfo,
    };
    let mut state = power_settings_fixture(PowerPage::Panel);
    state.displays[0].physical = Some(PhysicalDisplayInfo {
        incarnation: 41,
        capability_revision: 7,
        monitor: DisplayMonitorIdentity::Edid {
            fingerprint: "a".repeat(64),
            manufacturer: "SAM".into(),
            product_code: 1,
            serial_number: Some(7),
        },
        capabilities: DisplayHardwareCapabilities {
            gamma_lut_size: DisplayHardwareFact::Absent,
            degamma_lut_size: DisplayHardwareFact::Absent,
            ctm: DisplayHardwareFact::Absent,
            hdr_output_metadata: DisplayHardwareFact::Absent,
            colorspace: DisplayHardwareFact::Absent,
            max_bpc: DisplayHardwareFact::Absent,
            vrr_capable: DisplayHardwareFact::Absent,
            vrr: DisplayHardwareFact::Absent,
        },
    });
    let target = state.displays[0].physical_target().unwrap();
    state.power.backlights = vec![Backlight {
        id: "auto-panel:41:7:1000".into(),
        name: "Built-in panel".into(),
        kind: BacklightKind::Firmware,
        percent: 50,
    }];
    state.power.panel_backlights = vec![PanelBacklight {
        id: "panel:auto".into(),
        legacy_id: state.power.backlights[0].id.clone(),
        target,
        level: 500,
        maximum: 1000,
        writable: true,
        manual_serial: 0,
    }];
    state.power.sensors.service = seeddesk_core::desktop_protocol::SensorServiceStatus::Unavailable;
    update_persistent_state(&mut state, |persistent| {
        persistent.power.backlight = None;
        persistent.automatic_display = AutomaticDisplayPreferences::default();
    });
    auto_display_ready(&mut state);
    state
}

fn auto_display_ready(state: &mut DesktopState) {
    // Hardware injected by the fixture must be in the actual Settings draft.
    // An open draft from before discovery is correctly retired on input.
    let settings = open_settings(state, 0).expect("the panel fits the fixture output");
    update_generation_state(state, |generation| generation.settings = Some(settings));
    let _ = settle_power(state);
    advance_power(state, 0);
    advance_power(state, 500_000);
    refresh_scene(state);
    fix_keyboard_clock(keyboard_now() + BAR_SETTLE);
}

fn auto_display_node(state: &DesktopState, label: &str) -> WidgetInventoryNode {
    let inventory = shell_ui_inventory(state);
    validate_widget_inventory_payload(&inventory).unwrap();
    assert!(inventory.nodes_complete);
    inventory
        .nodes
        .into_iter()
        .find(|node| node.label == label && node.sources.first() == Some(&SETTINGS_DRAW.source()))
        .unwrap_or_else(|| panic!("the rendered Panel page has {label}"))
}

fn auto_display_point(state: &DesktopState, label: &str) -> Point {
    let layout = settings_layout(settings_output(state).unwrap().1).unwrap();
    let rectangle = power_settings_targets(state, &layout)
        .into_iter()
        .find(|(_, name, _, _)| name == label)
        .unwrap()
        .0;
    center_of(rectangle)
}

fn auto_display_click(mut state: DesktopState, label: &str) -> (DesktopState, DesktopAction) {
    refresh_scene(&mut state);
    fix_keyboard_clock(keyboard_now() + BAR_SETTLE);
    let at = auto_display_point(&state, label);
    press_button_at(state, at.x, at.y, PRIMARY_POINTER_BUTTON)
}

fn auto_display_subscriptions(
    action: DesktopAction,
) -> Vec<seeddesk_core::desktop_protocol::SensorSubscriptions> {
    power_operations(action)
        .into_iter()
        .filter_map(|operation| {
            if let seeddesk_core::desktop_protocol::PowerOperation::Sensors { subscription } =
                operation
            {
                Some(subscription)
            } else {
                None
            }
        })
        .collect()
}

#[test]
fn auto_display_panel_defaults_and_toggles_never_choose_hardware_implicitly() {
    let _clock = StableTargetClock::new();
    let mut state = auto_display_panel_state();
    let before = state.clone();
    refresh_scene(&mut state);
    let state: DesktopState = serde_json::from_slice(&serde_json::to_vec(&state).unwrap()).unwrap();
    validate_migration(&before, &state).unwrap();
    assert_eq!(
        persistent_state(&state).automatic_display,
        AutomaticDisplayPreferences::default()
    );
    for label in [
        "Automatic brightness",
        "Automatic rotation",
        "Rotation lock",
    ] {
        assert_eq!(
            auto_display_node(&state, label).interaction.checked,
            Some(false)
        );
    }
    assert!(
        auto_display_node(&state, "Sensors of")
            .interaction
            .supports_press
    );
    assert!(
        !auto_display_node(&state, "Rotation lock")
            .interaction
            .supports_press
    );
    assert!(
        !auto_display_node(&state, "Resume automatic brightness")
            .interaction
            .supports_press
    );
    let (state, action) = auto_display_click(state, "Automatic brightness");
    assert!(persistent_state(&state).automatic_display.ambient_enabled);
    assert_eq!(persistent_state(&state).automatic_display.target, None);
    assert!(auto_display_subscriptions(action)
        .iter()
        .all(|subscription| !subscription.requested()));
    assert_eq!(
        automatic_display_view(&state).ambient,
        AutomaticFeatureStatus::NoTarget
    );
    assert_eq!(
        auto_display_node(&state, "Automatic brightness")
            .interaction
            .checked,
        Some(true)
    );
}

#[test]
fn auto_display_panel_pointer_selects_exact_output_and_manual_brightness_requires_explicit_resume()
{
    use seeddesk_core::desktop_protocol::PowerOperation;
    let _clock = StableTargetClock::new();
    let mut state = auto_display_panel_state();
    let mut other = state.displays[0].clone();
    other.name = "card0-eDP-2".into();
    other.primary = false;
    other.physical.as_mut().unwrap().incarnation = 42;
    state.disabled_displays.push(other);
    auto_display_ready(&mut state);
    let target = state.displays[0].physical_target().unwrap();
    let (state, action) = auto_display_click(state, "Sensors of");
    let selected = persistent_state(&state)
        .automatic_display
        .target
        .clone()
        .unwrap();
    assert_eq!(selected.connector, target.name);
    assert_eq!(
        Some(selected.monitor_fingerprint),
        target.monitor_fingerprint
    );
    assert!(auto_display_subscriptions(action)
        .iter()
        .all(|subscription| !subscription.requested()));
    let (state, action) = auto_display_click(state, "Automatic brightness");
    assert!(auto_display_subscriptions(action)
        .iter()
        .any(|subscription| subscription.target.as_ref() == Some(&target)
            && subscription.ambient_light));
    let (state, _) = auto_display_click(state, "Automatic rotation");
    assert_eq!(
        auto_display_node(&state, "Automatic rotation")
            .interaction
            .checked,
        Some(true)
    );
    let (state, _) = auto_display_click(state, "Rotation lock");
    assert_eq!(
        auto_display_node(&state, "Rotation lock")
            .interaction
            .checked,
        Some(true)
    );
    let (mut state, action) = auto_display_click(state, "Brightness more");
    let operations = power_operations(action);
    let request = operations
        .iter()
        .find_map(|operation| match operation {
            PowerOperation::Brightness {
                request,
                device,
                percent: 55,
            } if device == "auto-panel:41:7:1000" => Some(*request),
            _ => None,
        })
        .expect("the existing manual control still changes the chosen panel");
    assert!(persistent_state(&state).automatic_display.manual_override);
    assert_eq!(
        automatic_display_view(&state).ambient,
        AutomaticFeatureStatus::ManualOverride
    );
    assert_eq!(
        auto_display_node(&state, "Automatic brightness")
            .interaction
            .checked,
        Some(true)
    );
    assert!(
        auto_display_node(&state, "Resume automatic brightness")
            .interaction
            .supports_press
    );
    let _ = complete_power_request(
        &mut state,
        seeddesk_core::desktop_protocol::PowerResult {
            request,
            outcome: seeddesk_core::desktop_protocol::PowerOutcome::Accepted,
        },
    );
    let (state, action) = auto_display_click(state, "Resume automatic brightness");
    assert!(!persistent_state(&state).automatic_display.manual_override);
    assert!(persistent_state(&state).automatic_display.ambient_enabled);
    assert!(auto_display_subscriptions(action)
        .iter()
        .any(|subscription| subscription.target.as_ref() == Some(&target)
            && subscription.ambient_light));
    assert!(
        !auto_display_node(&state, "Resume automatic brightness")
            .interaction
            .supports_press
    );
    let (state, action) = auto_display_click(state, "Sensors of");
    assert_eq!(
        persistent_state(&state)
            .automatic_display
            .target
            .as_ref()
            .unwrap()
            .connector,
        "card0-eDP-2"
    );
    assert_eq!(
        automatic_display_view(&state).ambient,
        AutomaticFeatureStatus::TargetUnavailable
    );
    assert!(
        auto_display_subscriptions(action)
            .iter()
            .all(|subscription| !subscription.requested()),
        "explicitly choosing a disabled panel cannot use another panel's sensors"
    );
}

#[test]
fn auto_display_panel_missing_sensors_and_unknown_display_keep_manual_controls_and_fixed_rows() {
    let _clock = StableTargetClock::new();
    let mut state = auto_display_panel_state();
    let labels = [
        "Sensors of",
        "Automatic brightness",
        "Resume automatic brightness",
        "Automatic rotation",
        "Rotation lock",
    ];
    let regions: Vec<_> = labels
        .iter()
        .map(|label| auto_display_node(&state, label).region)
        .collect();
    state.displays[0].physical = None;
    state.power.panel_backlights.clear();
    auto_display_ready(&mut state);
    assert!(
        !auto_display_node(&state, "Sensors of")
            .interaction
            .supports_press
    );
    assert!(
        auto_display_node(&state, "Brightness more")
            .interaction
            .supports_press
    );
    assert!(
        auto_display_node(&state, "Backlight")
            .interaction
            .supports_press
    );
    for (label, region) in labels.iter().zip(regions) {
        assert_eq!(auto_display_node(&state, label).region, region);
    }
    let (state, action) = auto_display_click(state, "Brightness more");
    assert!(power_operations(action).iter().any(|operation| matches!(
        operation,
        seeddesk_core::desktop_protocol::PowerOperation::Brightness { percent: 55, .. }
    )));
    assert_eq!(persistent_state(&state).automatic_display.target, None);
}

#[test]
fn auto_display_panel_ring_reaches_and_toggles_the_same_checked_controls() {
    let _clock = StableTargetClock::new();
    let mut state = auto_display_panel_state();
    let pointer = state.pointer;
    state = ring_key(state, super_b(), FOCUS_BAR_EVDEV_CODE).0;
    state = ring_release(state, FOCUS_BAR_EVDEV_CODE).0;
    for label in [
        "Sensors of",
        "Automatic brightness",
        "Automatic rotation",
        "Rotation lock",
    ] {
        state = walk_to(state, |node| node.label == label);
        let (next, _, consumed) = ring_key(state, MOD_NONE, RETURN_EVDEV_CODE);
        assert!(consumed);
        state = ring_release(next, RETURN_EVDEV_CODE).0;
        if label == "Sensors of" {
            assert!(persistent_state(&state).automatic_display.target.is_some());
        } else {
            assert_eq!(
                auto_display_node(&state, label).interaction.checked,
                Some(true)
            );
        }
    }
    assert_eq!(
        state.pointer, pointer,
        "named controls do not move the physical pointer"
    );
}

#[test]
fn auto_display_panel_held_presses_refuse_replaced_reordered_targets_and_changed_preferences() {
    let _clock = StableTargetClock::new();
    for mutation in 0..5 {
        let mut state = auto_display_panel_state();
        let mut other = state.displays[0].clone();
        other.name = "card0-eDP-2".into();
        other.primary = false;
        other.physical.as_mut().unwrap().incarnation = 42;
        state.disabled_displays.push(other);
        auto_display_ready(&mut state);
        let at = auto_display_point(&state, "Sensors of");
        let id = auto_display_node(&state, "Sensors of").control_id;
        let (mut state, _) = pointer_down_button_at(state, at.x, at.y, PRIMARY_POINTER_BUTTON);
        match mutation {
            0 => state.displays[0].physical.as_mut().unwrap().incarnation += 1,
            1 => {
                state.displays[0]
                    .physical
                    .as_mut()
                    .unwrap()
                    .capability_revision += 1
            }
            2 => {
                state.displays[0].physical.as_mut().unwrap().monitor =
                    seeddesk_core::desktop_protocol::DisplayMonitorIdentity::Edid {
                        fingerprint: "b".repeat(64),
                        manufacturer: "SAM".into(),
                        product_code: 1,
                        serial_number: Some(7),
                    }
            }
            3 => {
                let mut other = state.disabled_displays.remove(0);
                other.primary = true;
                let mut active = std::mem::replace(&mut state.displays[0], other);
                active.primary = false;
                state.disabled_displays.push(active);
            }
            _ => state.disabled_displays.clear(),
        }
        refresh_scene(&mut state);
        assert_ne!(auto_display_node(&state, "Sensors of").control_id, id);
        fix_keyboard_clock(keyboard_now() + BAR_SETTLE);
        let (mut state, action) = prompt_release_at(state, at);
        assert_eq!(
            action,
            DesktopAction::None,
            "mutation {mutation} retargeted a held row"
        );
        assert_eq!(persistent_state(&state).automatic_display.target, None);
        // A removed connector retires its old draft. Reopen the current
        // inventory before a fresh, deliberate selection.
        auto_display_ready(&mut state);
        let (state, _) = auto_display_click(state, "Sensors of");
        assert!(
            persistent_state(&state).automatic_display.target.is_some(),
            "a fresh press can choose the current output"
        );
    }
    for label in [
        "Automatic brightness",
        "Automatic rotation",
        "Rotation lock",
        "Resume automatic brightness",
    ] {
        let mut state = auto_display_panel_state();
        update_persistent_state(&mut state, |persistent| {
            persistent.automatic_display.rotation_enabled = true;
            persistent.automatic_display.ambient_enabled = true;
            persistent.automatic_display.manual_override = true;
        });
        auto_display_ready(&mut state);
        let at = auto_display_point(&state, label);
        let (mut state, _) = pointer_down_button_at(state, at.x, at.y, PRIMARY_POINTER_BUTTON);
        update_persistent_state(&mut state, |persistent| match label {
            "Automatic brightness" => persistent.automatic_display.ambient_enabled = false,
            "Automatic rotation" => persistent.automatic_display.rotation_enabled = false,
            "Rotation lock" => persistent.automatic_display.rotation_locked = true,
            _ => persistent.automatic_display.manual_override = false,
        });
        let expected = persistent_state(&state).automatic_display.clone();
        refresh_scene(&mut state);
        fix_keyboard_clock(keyboard_now() + BAR_SETTLE);
        let (state, action) = prompt_release_at(state, at);
        assert_eq!(
            action,
            DesktopAction::None,
            "a held {label} inverted a newer preference"
        );
        assert_eq!(persistent_state(&state).automatic_display, expected);
    }
}

#[test]
fn auto_display_panel_known_readings_render_without_changing_control_identity() {
    use seeddesk_core::desktop_protocol::{
        AmbientLightSample, AmbientLightUnit, SensorClaim, SensorServiceStatus, SensorState,
    };
    let _clock = StableTargetClock::new();
    let (state, _) = auto_display_click(auto_display_panel_state(), "Sensors of");
    let (state, _) = auto_display_click(state, "Automatic brightness");
    let (mut state, _) = auto_display_click(state, "Automatic rotation");
    assert_eq!(
        automatic_display_view(&state).ambient,
        AutomaticFeatureStatus::ServiceUnavailable
    );
    let identity = auto_display_node(&state, "Automatic brightness").control_id;
    state.power.sensors = SensorState {
        service: SensorServiceStatus::Connected,
        target: state.displays[0].physical_target(),
        epoch: 1,
        sample_serial: 1,
        has_accelerometer: true,
        has_ambient_light: true,
        accelerometer: SensorClaim::Claimed,
        ambient_light: SensorClaim::Claimed,
        orientation: Some(DisplayOrientation::Landscape),
        light: Some(AmbientLightSample {
            level: 123.0,
            unit: AmbientLightUnit::Lux,
        }),
    };
    let values = |state: &DesktopState, index| {
        let layout = settings_layout(settings_output(state).unwrap().1).unwrap();
        let row = power_row(&layout, index);
        let value = Rect {
            x: row.x + row.width / 2,
            width: row.width - row.width / 2,
            ..row
        };
        compose_scene(state, None, SceneDetail::CONTROLS)
            .elements
            .into_iter()
            .filter(|element| element.rectangle.fits(value))
            .map(|element| (element.rectangle, element.rgba))
            .collect::<Vec<_>>()
    };
    let light = values(&state, 4);
    let orientation = values(&state, 6);
    assert!(!light.is_empty() && !orientation.is_empty());
    state.power.sensors.light.as_mut().unwrap().level = 456.0;
    state.power.sensors.orientation = Some(DisplayOrientation::Portrait);
    assert_eq!(
        automatic_display_view(&state).ambient,
        AutomaticFeatureStatus::Active
    );
    assert_ne!(
        values(&state, 4),
        light,
        "the known light reading is drawn in the existing value cell"
    );
    assert_ne!(
        values(&state, 6),
        orientation,
        "the known orientation is drawn in the existing value cell"
    );
    assert_eq!(
        auto_display_node(&state, "Automatic brightness").control_id,
        identity
    );
    state.power.sensors.light = None;
    state.power.sensors.orientation = None;
    assert_eq!(
        automatic_display_view(&state).ambient,
        AutomaticFeatureStatus::WaitingForReading
    );
    assert_eq!(
        automatic_display_view(&state).rotation,
        AutomaticFeatureStatus::WaitingForReading
    );
    assert_eq!(
        auto_display_node(&state, "Automatic brightness").control_id,
        identity
    );
    state.power.sensors.has_ambient_light = false;
    state.power.sensors.has_accelerometer = false;
    assert_eq!(
        automatic_display_view(&state).ambient,
        AutomaticFeatureStatus::SensorMissing
    );
    assert_eq!(
        automatic_display_view(&state).rotation,
        AutomaticFeatureStatus::SensorMissing
    );
    assert_eq!(
        auto_display_node(&state, "Automatic brightness")
            .interaction
            .checked,
        Some(true)
    );
    assert!(
        auto_display_node(&state, "Brightness more")
            .interaction
            .supports_press
    );
}
