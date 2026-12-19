use super::*;

fn target() -> PhysicalOutputTarget {
    PhysicalOutputTarget {
        name: "card0-eDP-1".into(),
        incarnation: 1,
        capability_revision: 2,
        monitor_fingerprint: Some("a".repeat(64)),
    }
}
fn preferences() -> AutomaticDisplayPreferences {
    AutomaticDisplayPreferences {
        rotation_enabled: true,
        ambient_enabled: true,
        target: Some(AutomaticDisplayTarget {
            connector: target().name,
            monitor_fingerprint: "a".repeat(64),
        }),
        ..AutomaticDisplayPreferences::default()
    }
}
fn panel() -> PanelBacklight {
    PanelBacklight {
        id: "panel:fixture".into(),
        legacy_id: "fixture:1:2:1000".into(),
        target: target(),
        level: 500,
        maximum: 1000,
        writable: true,
        manual_serial: 0,
    }
}
fn sensor() -> SensorState {
    SensorState {
        service: SensorServiceStatus::Connected,
        target: Some(target()),
        epoch: 1,
        sample_serial: 1,
        has_accelerometer: true,
        has_ambient_light: true,
        accelerometer: SensorClaim::Claimed,
        ambient_light: SensorClaim::Claimed,
        orientation: Some(DisplayOrientation::Portrait),
        light: Some(AmbientLightSample {
            level: 100.0,
            unit: AmbientLightUnit::Lux,
        }),
    }
}
fn step(
    policy: &mut AutomaticDisplayPolicy,
    preferences: &AutomaticDisplayPreferences,
    sensor: &SensorState,
    panel: &PanelBacklight,
) -> Decision {
    policy.step(
        preferences,
        Input {
            target: Some(target()),
            orientation: Some(DisplayOrientation::Landscape),
            awake: true,
            sensor,
            panel: Some(panel),
        },
    )
}
fn step_default(
    policy: &mut AutomaticDisplayPolicy,
    preferences: &AutomaticDisplayPreferences,
) -> Decision {
    step(policy, preferences, &sensor(), &panel())
}
fn step_input(
    policy: &mut AutomaticDisplayPolicy,
    preferences: &AutomaticDisplayPreferences,
    target: PhysicalOutputTarget,
    awake: bool,
) -> Decision {
    policy.step(
        preferences,
        Input {
            target: Some(target),
            orientation: None,
            awake,
            sensor: &sensor(),
            panel: Some(&panel()),
        },
    )
}
fn set_light(sensor: &mut SensorState, level: f64) {
    sensor.sample_serial += 1;
    sensor.light.as_mut().unwrap().level = level;
}
fn expire(policy: &mut AutomaticDisplayPolicy) {
    policy.advance(u64::MAX);
    policy.advance(1_000_000);
}
fn complete_req(state: &mut DesktopState, request: u64, outcome: PowerOutcome) {
    complete_automatic_display(state, PowerResult { request, outcome });
}

#[test]
fn both_options_start_off_and_neither_selects_a_target_implicitly() {
    let mut policy = AutomaticDisplayPolicy::default();
    let mut preferences = AutomaticDisplayPreferences::default();
    let first = step_default(&mut policy, &preferences);
    assert!(first.subscription.is_none() && first.rotate.is_none() && first.brightness.is_none());
    preferences.rotation_enabled = true;
    preferences.ambient_enabled = true;
    let second = step_default(&mut policy, &preferences);
    assert!(
        second.subscription.is_none() && second.rotate.is_none() && second.brightness.is_none()
    );
}

#[test]
fn rotation_uses_only_the_latest_stable_known_orientation() {
    let mut policy = AutomaticDisplayPolicy::default();
    let preferences = preferences();
    let mut sensor = sensor();
    assert!(step(&mut policy, &preferences, &sensor, &panel())
        .rotate
        .is_none());
    policy.advance(u64::MAX); // The first wake establishes this timer's epoch.
    assert!(step(&mut policy, &preferences, &sensor, &panel())
        .rotate
        .is_none());
    policy.advance(ROTATION_STABLE_MICROS - 1);
    assert!(step(&mut policy, &preferences, &sensor, &panel())
        .rotate
        .is_none());
    sensor.sample_serial += 1;
    sensor.orientation = Some(DisplayOrientation::Inverted);
    step(&mut policy, &preferences, &sensor, &panel());
    expire(&mut policy);
    assert_eq!(
        step(&mut policy, &preferences, &sensor, &panel()).rotate,
        Some((target(), DisplayOrientation::Inverted))
    );
    assert!(
        step(&mut policy, &preferences, &sensor, &panel())
            .rotate
            .is_none(),
        "an unchanged sample must not repeat a failed modeset"
    );
    sensor.sample_serial += 1;
    sensor.orientation = None;
    step(&mut policy, &preferences, &sensor, &panel());
    expire(&mut policy);
    assert!(step(&mut policy, &preferences, &sensor, &panel())
        .rotate
        .is_none());
}

#[test]
fn rotation_lock_releases_only_accelerometer_and_inactivity_releases_both() {
    let mut policy = AutomaticDisplayPolicy::default();
    let mut preferences = preferences();
    step_default(&mut policy, &preferences);
    preferences.rotation_locked = true;
    let locked = step_default(&mut policy, &preferences)
        .subscription
        .unwrap();
    assert!(!locked.accelerometer && locked.ambient_light);
    let paused = step_input(&mut policy, &preferences, target(), false)
        .subscription
        .unwrap();
    assert_eq!(paused, SensorSubscriptions::default());
    expire(&mut policy);
    assert!(policy.candidate.is_none() && policy.filter.is_none());
}

#[test]
fn same_connector_replacement_and_unknown_identity_never_receive_automatic_actions() {
    let mut policy = AutomaticDisplayPolicy::default();
    let preferences = preferences();
    step_default(&mut policy, &preferences);
    let mut replacement = target();
    replacement.monitor_fingerprint = Some("b".repeat(64));
    let decision = step_input(&mut policy, &preferences, replacement, true);
    assert_eq!(decision.subscription, Some(SensorSubscriptions::default()));
    assert!(decision.rotate.is_none() && decision.brightness.is_none());
    let mut unknown = target();
    unknown.monitor_fingerprint = None;
    assert!(!preferences.target.as_ref().unwrap().matches(&unknown));
}

#[test]
fn ambient_curve_is_relative_smoothed_coalesced_hysteretic_and_native() {
    let mut policy = AutomaticDisplayPolicy::default();
    let preferences = preferences();
    let mut sensor = sensor();
    let panel = panel();
    assert!(
        step(&mut policy, &preferences, &sensor, &panel)
            .brightness
            .is_none(),
        "first reading anchors at the existing level"
    );
    set_light(&mut sensor, 104.0);
    step(&mut policy, &preferences, &sensor, &panel);
    expire(&mut policy);
    assert!(
        step(&mut policy, &preferences, &sensor, &panel)
            .brightness
            .is_none(),
        "small jitter stays inside native hysteresis"
    );
    for level in [1000.0, 10000.0, 20000.0] {
        set_light(&mut sensor, level);
        assert!(
            step(&mut policy, &preferences, &sensor, &panel)
                .brightness
                .is_some()
                || policy.filter.as_ref().unwrap().wait.remaining > 0
        );
    }
    expire(&mut policy);
    let (_, level) = step(&mut policy, &preferences, &sensor, &panel)
        .brightness
        .unwrap();
    assert_eq!(
        level, 600,
        "even a large light change takes at most one native tenth per coalesced write"
    );
    assert!(step(&mut policy, &preferences, &sensor, &panel)
        .brightness
        .is_none());
}

#[test]
fn manual_submission_revokes_ambient_even_across_a_provider_restart() {
    let mut policy = AutomaticDisplayPolicy::default();
    let preferences = preferences();
    let mut sensor = sensor();
    let mut panel = panel();
    step(&mut policy, &preferences, &sensor, &panel);
    sensor.epoch += 1;
    panel.manual_serial += 1;
    let decision = step(&mut policy, &preferences, &sensor, &panel);
    assert!(decision.manual_override);
    assert!(!decision.subscription.unwrap().ambient_light);
    assert!(decision.brightness.is_none());
    let mut saved = preferences;
    saved.manual_override = true;
    for level in [1.0, 100000.0] {
        set_light(&mut sensor, level);
        expire(&mut policy);
        assert!(step(&mut policy, &saved, &sensor, &panel)
            .brightness
            .is_none());
    }
}

#[test]
fn provider_loss_unit_change_and_refused_claim_keep_the_last_working_level() {
    let mut policy = AutomaticDisplayPolicy::default();
    let preferences = preferences();
    let mut sensor = sensor();
    let mut panel = panel();
    step(&mut policy, &preferences, &sensor, &panel);
    sensor.service = SensorServiceStatus::Unavailable;
    sensor.light = None;
    expire(&mut policy);
    assert!(step(&mut policy, &preferences, &sensor, &panel)
        .brightness
        .is_none());
    panel.level = 321;
    sensor = super::tests::sensor();
    sensor.epoch += 1;
    sensor.light = Some(AmbientLightSample {
        level: 50.0,
        unit: AmbientLightUnit::Vendor,
    });
    assert!(step(&mut policy, &preferences, &sensor, &panel)
        .brightness
        .is_none());
    assert_eq!(policy.filter.as_ref().unwrap().anchor_level, 321);
    sensor.ambient_light = SensorClaim::Refused;
    expire(&mut policy);
    assert!(step(&mut policy, &preferences, &sensor, &panel)
        .brightness
        .is_none());
}

fn desktop() -> DesktopState {
    use seeddesk_core::desktop_protocol::{
        DisplayHardwareCapabilities, DisplayHardwareFact, DisplayMonitorIdentity,
        PhysicalDisplayInfo,
    };
    let mut state = super::super::tests::desk_state();
    state.displays[0].name = target().name;
    state.displays[0].physical = Some(PhysicalDisplayInfo {
        incarnation: 1,
        capability_revision: 2,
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
    state.power.session_active = true;
    state.power.sensors = sensor();
    state.power.panel_backlights = vec![panel()];
    state
}

#[test]
fn display_trial_and_durable_save_pause_claims_and_resume_without_changing_preferences() {
    use seeddesk_core::desktop_protocol::{DisplayChange, DisplayChangeOutcome};
    let mut state = desktop();
    update_persistent_state(&mut state, |persistent| {
        persistent.automatic_display = preferences()
    });
    settle_automatic_display(&mut state);
    let preferences = state.persistent_state.encode();
    for phase in [
        DisplayChange::Pending {
            id: 4,
            remaining_millis: 15_000,
        },
        DisplayChange::Saving { id: 4 },
    ] {
        state.display_change = phase;
        assert_eq!(
            settle_automatic_display(&mut state),
            DesktopAction::Power {
                operation: PowerOperation::Sensors {
                    subscription: SensorSubscriptions::default()
                }
            }
        );
        let view = automatic_display_view(&state);
        assert_eq!(view.rotation, AutomaticFeatureStatus::Paused);
        assert_eq!(view.ambient, AutomaticFeatureStatus::Paused);
        // Samples and elapsed time arriving while durability is outstanding
        // grant neither a claim nor a physical operation.
        set_light(&mut state.power.sensors, 10_000.0);
        advance_automatic_display(&mut state, 1_000_000);
        advance_automatic_display(&mut state, 1_000_000);
        assert_eq!(settle_automatic_display(&mut state), DesktopAction::None);
        assert_eq!(state.displays[0].orientation, DisplayOrientation::Landscape);
        assert_eq!(state.power.panel_backlights[0].level, 500);
        assert_eq!(state.persistent_state, preferences);
        state.display_change = DisplayChange::Finished {
            id: 4,
            outcome: DisplayChangeOutcome::Kept,
        };
        assert_eq!(
            settle_automatic_display(&mut state),
            DesktopAction::Power {
                operation: PowerOperation::Sensors {
                    subscription: SensorSubscriptions {
                        target: Some(target()),
                        accelerometer: true,
                        ambient_light: true
                    }
                }
            }
        );
        assert_eq!(
            automatic_display_view(&state).rotation,
            AutomaticFeatureStatus::Active
        );
        assert_eq!(
            automatic_display_view(&state).ambient,
            AutomaticFeatureStatus::Active
        );
        assert_eq!(state.persistent_state, preferences);
    }
}

#[test]
fn commands_validate_exact_targets_and_resume_reanchors_without_saving_samples() {
    let mut state = desktop();
    automatic_display_command(&mut state, AutomaticDisplayCommand::Select(target()));
    automatic_display_command(&mut state, AutomaticDisplayCommand::Rotation(true));
    automatic_display_command(&mut state, AutomaticDisplayCommand::RotationLock(true));
    automatic_display_command(&mut state, AutomaticDisplayCommand::Ambient(true));
    let chosen = state.persistent_state.encode();
    let mut stale = target();
    stale.incarnation += 1;
    assert_eq!(
        automatic_display_command(&mut state, AutomaticDisplayCommand::Select(stale)),
        DesktopAction::None
    );
    assert_eq!(state.persistent_state, chosen);
    for level in [100.0, 1000.0, 500.0, 20.0] {
        set_light(&mut state.power.sensors, level);
        settle_automatic_display(&mut state);
        advance_automatic_display(&mut state, 1_000_000);
        assert_eq!(state.persistent_state, chosen);
    }
    let action = DesktopAction::Power {
        operation: PowerOperation::Brightness {
            request: 99,
            device: panel().legacy_id,
            percent: 30,
        },
    };
    settle_automatic_display_action(&mut state, action);
    assert!(persistent_state(&state).automatic_display.manual_override);
    assert_eq!(
        automatic_display_view(&state).ambient,
        AutomaticFeatureStatus::ManualOverride
    );
    automatic_display_command(&mut state, AutomaticDisplayCommand::Ambient(false));
    automatic_display_command(&mut state, AutomaticDisplayCommand::Ambient(true));
    assert!(
        persistent_state(&state).automatic_display.manual_override,
        "only Resume ends a deliberate override"
    );
    automatic_display_command(&mut state, AutomaticDisplayCommand::ResumeAmbient);
    assert!(!persistent_state(&state).automatic_display.manual_override);
    assert_eq!(
        generation_state(&state)
            .automatic_display
            .filter
            .as_ref()
            .unwrap()
            .anchor_level,
        500
    );
}

#[test]
fn completion_identity_and_failure_do_not_finish_another_feature_request() {
    let mut state = desktop();
    update_generation_state(&mut state, |generation| {
        generation.automatic_display.rotation_request = Some(12);
        generation.automatic_display.brightness_request = Some(13);
    });
    complete_req(&mut state, 11, PowerOutcome::Accepted);
    assert_eq!(
        generation_state(&state).automatic_display.rotation_request,
        Some(12)
    );
    complete_req(&mut state, 13, PowerOutcome::Failed);
    assert_eq!(
        generation_state(&state).automatic_display.rotation_request,
        Some(12)
    );
    assert_eq!(
        generation_state(&state)
            .automatic_display
            .brightness_request,
        None
    );
    assert_eq!(
        generation_state(&state).automatic_display.failure,
        Some(AutomaticDisplayFailure::Brightness)
    );
}
