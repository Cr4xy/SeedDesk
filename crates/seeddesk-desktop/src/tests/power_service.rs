/// One request of Settings' Power & Battery page: its answer and what the desktop does besides.
fn power_service_call(
    state: &mut DesktopState,
    application: &str,
    body: &serde_json::Value,
) -> (serde_json::Value, Vec<DesktopAction>) {
    let action = app_service_call(
        state,
        93,
        application,
        9,
        asking_program("/usr/lib/seeddesk/settings", 77),
        serde_json::to_vec(body).unwrap(),
    );
    let mut answers = Vec::new();
    let mut effects = Vec::new();
    for action in flatten_actions(action) {
        match action {
            DesktopAction::AnswerDesktopServiceRequest { request: 93, body } => answers.push(body),
            DesktopAction::None => {}
            other => effects.push(other),
        }
    }
    assert_eq!(answers.len(), 1, "one request has one answer");
    (serde_json::from_slice(&answers[0]).unwrap(), effects)
}

fn power_service_query(state: &mut DesktopState) -> serde_json::Value {
    let query =
        serde_json::json!({"service": "power_settings", "version": 1, "operation": "query"});
    let (answer, effects) = power_service_call(state, SETTINGS_APPLICATION_ID, &query);
    assert_eq!(effects, [], "reading changes nothing");
    assert_eq!(answer["result"], "power_settings");
    answer
}

fn power_change(change: serde_json::Value) -> serde_json::Value {
    serde_json::json!({
        "service": "power_settings", "version": 1, "operation": "set", "change": change,
    })
}

/// An accepted change: the snapshot after it, and the hardware operations it led to.
#[track_caller]
fn power_service_set(
    state: &mut DesktopState,
    change: serde_json::Value,
) -> (
    serde_json::Value,
    Vec<seeddesk_core::desktop_protocol::PowerOperation>,
) {
    let (answer, effects) =
        power_service_call(state, SETTINGS_APPLICATION_ID, &power_change(change));
    assert_eq!(answer["result"], "power_settings", "{answer}");
    let operations = effects
        .into_iter()
        .filter_map(|action| match action {
            DesktopAction::Power { operation } => Some(operation),
            _ => None,
        })
        .collect();
    (answer, operations)
}

#[track_caller]
fn power_service_refusal(state: &mut DesktopState, change: serde_json::Value) -> String {
    let before = state.persistent_state.encode();
    let (answer, effects) =
        power_service_call(state, SETTINGS_APPLICATION_ID, &power_change(change));
    assert_eq!(answer["result"], "refused", "{answer}");
    assert_eq!(effects, [], "a refused change does nothing");
    assert_eq!(state.persistent_state.encode(), before);
    answer["reason"].as_str().unwrap().to_owned()
}

/// A laptop with everything the page can show, whose Displays & Power panel is closed.
fn power_service_laptop() -> DesktopState {
    let mut state = auto_display_panel_state();
    update_generation_state(&mut state, |generation| {
        generation.settings = None;
        generation.power.settings_page = false;
    });
    state.power.battery_percent = Some(76);
    state.power.charge_thresholds = vec![seeddesk_core::desktop_protocol::ChargeThresholdControl {
        id: "charge:42".into(),
        name: "Battery".into(),
        supported: true,
        enabled: Some(false),
        start: Some(60),
        end: Some(80),
    }];
    let _ = settle_power(&mut state);
    state
}

#[test]
fn power_service_states_everything_the_panel_shows() {
    let mut state = power_service_laptop();
    state.idle_inhibitors.push(inhibitor("seedterm", 1));
    let answer = power_service_query(&mut state);
    assert_eq!(answer["version"], 1);
    assert_eq!(answer["settling"], false);
    assert_eq!(answer["problems"], serde_json::json!([]));
    assert_eq!(
        answer["battery"],
        serde_json::json!({"status": "discharging", "percent": 76, "plugged_in": false,
                           "critical_action": "unknown"})
    );
    assert_eq!(
        answer["charge"],
        serde_json::json!({"changing": null, "batteries": [
            {"id": "charge:42", "name": "Battery", "supported": true, "enabled": false,
             "start": 60, "end": 80}]})
    );
    assert_eq!(
        answer["lock"]["choices"],
        serde_json::json!([0, 60, 300, 600, 1800])
    );
    assert_eq!(answer["lock"]["keep_awake"]["active"], true);
    assert_eq!(
        answer["lock"]["keep_awake"]["sources"],
        serde_json::json!(idle_inhibitor_sources(&state))
    );
    assert_eq!(
        answer["profiles"]["available"],
        serde_json::json!(["power_saver", "balanced", "performance"])
    );
    assert_eq!(answer["profiles"]["active"], "balanced");
    assert_eq!(answer["profiles"]["holds"][0]["application"], "Video call");
    assert_eq!(
        answer["idle"]["choices"],
        serde_json::json!([0, 60, 300, 600, 1800])
    );
    assert_eq!(answer["idle"]["can_suspend"], true);
    assert_eq!(
        answer["lid"],
        serde_json::json!({"present": true, "manage": true, "owner": "seed_desk",
            "choices": ["suspend", "lock", "nothing"],
            "battery": "suspend", "ac": "suspend", "docked": "nothing"})
    );
    let panel = &state.power.backlights[0].id;
    assert_eq!(
        answer["backlights"],
        serde_json::json!({"devices": [{"id": panel, "name": "Built-in panel", "percent": 50}],
            "chosen": null, "selected": panel, "writable": true})
    );
    assert_eq!(answer["lights"][0]["kind"], "keyboard");
    assert_eq!(answer["lights"][1]["level"], 40);
    assert_eq!(
        answer["sensors"]["displays"][0]["monitor_fingerprint"],
        "a".repeat(64)
    );
    assert_eq!(answer["sensors"]["brightness_status"], "off");
    assert_eq!(answer["sensors"]["rotation_locked"], false);
}

#[test]
fn power_service_never_invents_a_battery() {
    let mut state = power_test_state();
    for (percent, on_battery, charging, status) in [
        (None, Some(false), false, "absent"),
        (None, Some(true), false, "unknown"),
        (None, None, false, "unknown"),
        (Some(40), None, false, "unknown"),
        (Some(40), Some(true), false, "discharging"),
        (Some(40), Some(false), true, "charging"),
        (Some(80), Some(false), false, "holding"),
        (Some(100), Some(false), false, "full"),
    ] {
        state.power.battery_percent = percent;
        state.power.on_battery = on_battery;
        state.power.charging = charging;
        let battery = power_service_query(&mut state)["battery"].clone();
        assert_eq!(
            (&battery["status"], &battery["percent"]),
            (&serde_json::json!(status), &serde_json::json!(percent))
        );
    }
    state.power.lid_closed = None;
    let answer = power_service_query(&mut state);
    assert_eq!(answer["lid"]["present"], false);
    assert_eq!(answer["profiles"], serde_json::Value::Null);
    assert_eq!(answer["lights"], serde_json::json!([]));
    assert_eq!(answer["backlights"]["selected"], serde_json::Value::Null);
}

#[test]
fn power_service_keeps_every_choice_the_panel_keeps() {
    let mut state = power_service_laptop();
    for (change, kept) in [
        (
            serde_json::json!({"setting": "lock_after", "seconds": 1800}),
            ("/lock/after_seconds", serde_json::json!(1800)),
        ),
        (
            serde_json::json!({"setting": "idle", "supply": "battery", "step": "blank", "seconds": 60}),
            ("/idle/battery/blank", serde_json::json!(60)),
        ),
        (
            serde_json::json!({"setting": "idle", "supply": "battery", "step": "off", "seconds": 300}),
            ("/idle/battery/off", serde_json::json!(300)),
        ),
        (
            serde_json::json!({"setting": "idle", "supply": "battery", "step": "suspend", "seconds": 1800}),
            ("/idle/battery/suspend", serde_json::json!(1800)),
        ),
        (
            serde_json::json!({"setting": "idle", "supply": "ac", "step": "blank", "seconds": 1800}),
            ("/idle/ac/blank", serde_json::json!(1800)),
        ),
        (
            serde_json::json!({"setting": "idle", "supply": "ac", "step": "off", "seconds": 60}),
            ("/idle/ac/off", serde_json::json!(60)),
        ),
        (
            serde_json::json!({"setting": "idle", "supply": "ac", "step": "suspend", "seconds": 600}),
            ("/idle/ac/suspend", serde_json::json!(600)),
        ),
        (
            serde_json::json!({"setting": "lid", "place": "battery", "action": "lock"}),
            ("/lid/battery", serde_json::json!("lock")),
        ),
        (
            serde_json::json!({"setting": "lid", "place": "ac", "action": "nothing"}),
            ("/lid/ac", serde_json::json!("nothing")),
        ),
        (
            serde_json::json!({"setting": "lid", "place": "docked", "action": "suspend"}),
            ("/lid/docked", serde_json::json!("suspend")),
        ),
        (
            serde_json::json!({"setting": "manage_lid", "on": false}),
            ("/lid/owner", serde_json::json!("host")),
        ),
        (
            serde_json::json!({"setting": "automatic_brightness", "on": true}),
            ("/sensors/brightness", serde_json::json!(true)),
        ),
        (
            serde_json::json!({"setting": "automatic_rotation", "on": true}),
            ("/sensors/rotation", serde_json::json!(true)),
        ),
        (
            serde_json::json!({"setting": "rotation_lock", "on": true}),
            ("/sensors/rotation_locked", serde_json::json!(true)),
        ),
    ] {
        let saved = state.persistent_state.encode();
        let (answer, _) = power_service_set(&mut state, change.clone());
        assert_eq!(answer.pointer(kept.0), Some(&kept.1), "{change}");
        assert_eq!(answer["settling"], true, "{change} is not saved yet");
        assert_ne!(state.persistent_state.encode(), saved, "{change}");
        // The settings file holds it, and the next desktop reads it from there.
        let stored = state.persistent_state.encode();
        power_service::preferences_saved(&mut state, &stored, None);
        let restored = migrate_state(
            serde_json::from_value(serde_json::to_value(state.clone()).unwrap()).unwrap(),
        );
        state = restored;
        let answer = power_service_query(&mut state);
        assert_eq!(answer.pointer(kept.0), Some(&kept.1), "{change}");
        assert_eq!(answer["settling"], false, "{change}");
    }
    // Choosing what is chosen already saves nothing.
    let (answer, _) = power_service_set(
        &mut state,
        serde_json::json!({"setting": "lock_after", "seconds": 1800}),
    );
    assert_eq!(answer["settling"], false);
}

#[test]
fn power_service_follows_the_display_and_backlight_chosen() {
    let mut state = power_service_laptop();
    let display = power_service_query(&mut state)["sensors"]["displays"][0].clone();
    let (answer, _) = power_service_set(
        &mut state,
        serde_json::json!({"setting": "sensor_display", "display": display}),
    );
    assert_eq!(answer["sensors"]["chosen"], display);
    update_persistent_state(&mut state, |persistent| {
        persistent.automatic_display.ambient_enabled = true;
        persistent.automatic_display.manual_override = true;
    });
    let (answer, _) = power_service_set(
        &mut state,
        serde_json::json!({"setting": "resume_automatic_brightness"}),
    );
    assert_eq!(answer["sensors"]["brightness_paused"], false);

    state.power.backlights.push(raw_panel_backlight(30));
    let (answer, _) = power_service_set(
        &mut state,
        serde_json::json!({"setting": "backlight", "device": "panel:1"}),
    );
    assert_eq!(answer["backlights"]["selected"], "panel:1");
    // The chosen device went away: nothing takes its place.
    state.power.backlights.pop();
    let answer = power_service_query(&mut state);
    assert_eq!(answer["backlights"]["chosen"], "panel:1");
    assert_eq!(answer["backlights"]["selected"], serde_json::Value::Null);
    let (answer, _) = power_service_set(
        &mut state,
        serde_json::json!({"setting": "backlight", "device": null}),
    );
    assert_eq!(answer["backlights"]["chosen"], serde_json::Value::Null);

    let gone = "That device or display is no longer connected.";
    let mut other = display.clone();
    other["monitor_fingerprint"] = serde_json::json!("b".repeat(64));
    for change in [
        serde_json::json!({"setting": "sensor_display", "display": other}),
        serde_json::json!({"setting": "backlight", "device": "panel:1"}),
        serde_json::json!({"setting": "panel_brightness", "device": "panel:1", "percent": 40}),
    ] {
        assert_eq!(power_service_refusal(&mut state, change), gone);
    }
}

#[test]
fn power_service_asks_the_hardware_once_and_settles_with_its_answer() {
    use seeddesk_core::desktop_protocol::{PowerOperation, PowerOutcome, PowerProfile};
    let mut state = power_service_laptop();
    let saved = state.persistent_state.encode();
    let panel = state.power.backlights[0].id.clone();
    for (change, shown) in [
        (
            serde_json::json!({"setting": "power_profile", "profile": "power_saver"}),
            None,
        ),
        (
            serde_json::json!({"setting": "charge_limit", "battery": "charge:42", "on": true}),
            Some(("/charge/changing", serde_json::json!("charge:42"))),
        ),
        (
            serde_json::json!({"setting": "panel_brightness", "device": panel, "percent": 35}),
            Some(("/backlights/devices/0/percent", serde_json::json!(35))),
        ),
        (
            serde_json::json!({"setting": "device_brightness", "device": "monitor:DP-1:7", "level": 63}),
            Some(("/lights/1/level", serde_json::json!(63))),
        ),
        (
            serde_json::json!({"setting": "device_brightness", "device": "keyboard:1:1", "level": 0}),
            Some(("/lights/0/level", serde_json::json!(0))),
        ),
    ] {
        let (answer, operations) = power_service_set(&mut state, change.clone());
        assert_eq!(answer["settling"], true, "{change}");
        if let Some((place, value)) = shown {
            assert_eq!(answer.pointer(place), Some(&value), "{change}");
        }
        let [operation] = operations.as_slice() else {
            panic!("{change} asked for {operations:?}");
        };
        let request = match operation {
            PowerOperation::Profile {
                request,
                profile: PowerProfile::PowerSaver,
            }
            | PowerOperation::ChargeThreshold {
                request,
                enabled: true,
                ..
            }
            | PowerOperation::Brightness {
                request,
                percent: 35,
                ..
            }
            | PowerOperation::DeviceBrightness {
                request,
                level: 63 | 0,
                ..
            } => *request,
            other => panic!("{change} asked for {other:?}"),
        };
        let _ = complete_power_request(&mut state, power_result(request, PowerOutcome::Accepted));
        let answer = power_service_query(&mut state);
        assert_eq!(answer["settling"], false, "{change}");
        assert_eq!(answer["problems"], serde_json::json!([]), "{change}");
    }
    assert_eq!(
        state.persistent_state.encode(),
        saved,
        "the hardware keeps these, the settings file does not"
    );

    // A failure heard later is said with the next reading.
    let (_, operations) = power_service_set(
        &mut state,
        serde_json::json!({"setting": "power_profile", "profile": "performance"}),
    );
    let [PowerOperation::Profile { request, .. }] = operations.as_slice() else {
        panic!("{operations:?}");
    };
    let _ = complete_power_request(&mut state, power_result(*request, PowerOutcome::Failed));
    let answer = power_service_query(&mut state);
    assert_eq!(answer["settling"], false);
    assert_eq!(
        answer["problems"],
        serde_json::json!([power_notice_text(PowerNotice::ProfileFailed)])
    );
}

#[test]
fn power_service_measures_only_the_lights_it_knows() {
    use seeddesk_core::desktop_protocol::{BrightnessKind, PowerOperation, PowerOutcome};
    let measure = serde_json::json!({
        "service": "power_settings", "version": 1, "operation": "query", "measure": true,
    });
    let mut state = power_test_state();
    let (answer, effects) = power_service_call(&mut state, SETTINGS_APPLICATION_ID, &measure);
    assert_eq!(effects, [], "there is nothing to measure");
    assert_eq!(answer["settling"], false);

    let mut state = power_service_laptop();
    let (answer, effects) = power_service_call(&mut state, SETTINGS_APPLICATION_ID, &measure);
    assert_eq!(answer["settling"], true);
    let mut asked = Vec::new();
    for effect in effects {
        let DesktopAction::Power {
            operation: PowerOperation::RefreshBrightness { request, kind },
        } = effect
        else {
            panic!("{effect:?}");
        };
        asked.push(kind);
        let _ = complete_power_request(&mut state, power_result(request, PowerOutcome::Accepted));
    }
    assert_eq!(asked, [BrightnessKind::Monitor, BrightnessKind::Keyboard]);
    assert_eq!(power_service_query(&mut state)["settling"], false);
}

#[test]
fn power_service_says_why_a_change_was_refused() {
    let mut state = power_service_laptop();
    for (change, reason) in [
        (
            serde_json::json!({"setting": "lock_after", "seconds": 7}),
            "Choose one of the times offered.".to_owned(),
        ),
        (
            serde_json::json!({"setting": "idle", "supply": "ac", "step": "off", "seconds": 61}),
            "Choose one of the times offered.".to_owned(),
        ),
        (
            serde_json::json!({"setting": "device_brightness", "device": "monitor:DP-1:7", "level": 101}),
            power_notice_text(PowerNotice::BrightnessFailed).to_owned(),
        ),
        (
            serde_json::json!({"setting": "device_brightness", "device": "monitor:DP-2:1", "level": 1}),
            power_notice_text(PowerNotice::DeviceChanged).to_owned(),
        ),
        (
            serde_json::json!({"setting": "charge_limit", "battery": "charge:9", "on": true}),
            "The selected battery is unavailable or changed. Choose a battery in Power settings."
                .to_owned(),
        ),
    ] {
        assert_eq!(
            power_service_refusal(&mut state, change.clone()),
            reason,
            "{change}"
        );
        assert_eq!(power_notice(&state), None, "Settings says it, once");
        assert_eq!(
            power_service_query(&mut state)["problems"],
            serde_json::json!([])
        );
    }
    state
        .power
        .power_profiles
        .as_mut()
        .unwrap()
        .available
        .retain(|profile| *profile != seeddesk_core::desktop_protocol::PowerProfile::Performance);
    assert_eq!(
        power_service_refusal(
            &mut state,
            serde_json::json!({"setting": "power_profile", "profile": "performance"})
        ),
        power_notice_text(PowerNotice::ProfileFailed)
    );
    power_service_set(
        &mut state,
        serde_json::json!({"setting": "charge_limit", "battery": "charge:42", "on": true}),
    );
    assert_eq!(
        power_service_refusal(
            &mut state,
            serde_json::json!({"setting": "charge_limit", "battery": "charge:42", "on": false})
        ),
        "The last charge limit change is still waiting to be confirmed."
    );
}

#[test]
fn power_service_answers_settings_alone_and_only_in_its_own_version() {
    let mut state = power_service_laptop();
    let before = state.persistent_state.encode();
    let change = serde_json::json!({"setting": "lock_after", "seconds": 60});
    let query =
        serde_json::json!({"service": "power_settings", "version": 1, "operation": "query"});
    for application in ["notepad", MUTATOR_APPLICATION_ID] {
        for body in [&query, &power_change(change.clone())] {
            let (answer, effects) = power_service_call(&mut state, application, body);
            assert_eq!(answer["reason"], "Only Settings can change these.");
            assert_eq!(answer["result"], "refused");
            assert_eq!(effects, []);
        }
    }
    for (field, value) in [
        ("version", serde_json::json!(2)),
        ("operation", serde_json::json!("reset")),
        ("surprise", serde_json::json!(true)),
        ("change", serde_json::json!({"setting": "volume"})),
        (
            "change",
            serde_json::json!({"setting": "lock_after", "seconds": 60, "minutes": 1}),
        ),
    ] {
        let mut body = power_change(change.clone());
        body[field] = value;
        let (answer, effects) = power_service_call(&mut state, SETTINGS_APPLICATION_ID, &body);
        assert_eq!(answer["result"], "refused", "{body}");
        assert!(answer["reason"]
            .as_str()
            .unwrap()
            .contains("matching versions"));
        assert_eq!(effects, []);
    }
    assert_eq!(state.persistent_state.encode(), before);
}

#[test]
fn power_service_changes_nothing_while_the_desktop_is_locked_or_asks() {
    let change = serde_json::json!({"setting": "lock_after", "seconds": 60});
    let waiting = "The desktop is locked or waiting for an answer.";
    let mut state = power_service_laptop();
    let output = shell_outputs(&state)[0];
    begin_shutdown_confirmation(&mut state, output, SessionDirective::PowerOff);
    assert_eq!(power_service_refusal(&mut state, change.clone()), waiting);

    let mut state = power_service_laptop();
    let _ = lock_desktop(&mut state);
    assert_eq!(power_service_refusal(&mut state, change), waiting);
    assert_eq!(
        power_service_query(&mut state)["lock"]["after_seconds"],
        0,
        "what is kept can still be read"
    );
}

#[test]
fn power_service_says_when_a_choice_was_not_saved() {
    let mut state = power_service_laptop();
    let older = state.persistent_state.encode();
    power_service_set(
        &mut state,
        serde_json::json!({"setting": "lock_after", "seconds": 60}),
    );
    power_service::preferences_saved(&mut state, &older, None);
    assert_eq!(
        power_service_query(&mut state)["settling"],
        true,
        "an earlier write says nothing about this choice"
    );
    let chosen = state.persistent_state.encode();
    power_service::preferences_saved(&mut state, &chosen, Some("No space left on device"));
    let answer = power_service_query(&mut state);
    assert_eq!(answer["settling"], false);
    assert_eq!(
        answer["problems"],
        serde_json::json!(["These settings are in use, but could not be saved."])
    );
    assert_eq!(answer["lock"]["after_seconds"], 60);
    power_service::preferences_saved(&mut state, &chosen, None);
    assert_eq!(
        power_service_query(&mut state)["problems"],
        serde_json::json!([])
    );
}

#[test]
fn power_panel_leads_to_the_page_in_settings() {
    let mut state = power_settings_fixture(PowerPage::Overview);
    let layout = settings_layout(settings_output(&state).unwrap().1).unwrap();
    let (row, _, role, enabled) = power_settings_targets(&state, &layout)
        .into_iter()
        .find(|(_, label, _, _)| label == "Open in Settings…")
        .expect("the panel offers the page");
    assert_eq!((role, enabled), ("button", true));
    assert_eq!(row, power_row(&layout, 11), "the panel's last row");
    for language in seeddesk_locale::Language::ALL {
        let shown = locale_settings::DESKTOP_MESSAGES.text_or_key(language, "Open in Settings…");
        assert!(
            text_width(detail_font(), shown) <= row.width / 2 - 4,
            "{shown} is cut short"
        );
    }
    let window = state.windows[0].id;
    state.windows[0].application_id = Some(SETTINGS_APPLICATION_ID.to_owned());
    state.pointer = stable_target_point(row);
    let _ = handle_power_settings(&mut state, &layout);
    let generation = generation_state(&state);
    assert!(generation.settings.is_none(), "the panel makes way");
    assert_eq!(state.focused_window, Some(window));
    let [pending] = generation.activation.pending.as_slice() else {
        panic!("{:?}", generation.activation.pending);
    };
    assert_eq!(
        (pending.application_id.as_str(), pending.section.as_str()),
        (SETTINGS_APPLICATION_ID, "power")
    );
}
