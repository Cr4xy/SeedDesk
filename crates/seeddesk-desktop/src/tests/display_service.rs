/// One request of Settings' Displays page: its answer and what the desktop does besides.
fn display_service_call(
    state: &mut DesktopState,
    application: &str,
    body: &serde_json::Value,
) -> (serde_json::Value, Vec<DesktopAction>) {
    let action = app_service_call(
        state,
        91,
        application,
        9,
        asking_program("/usr/lib/seeddesk/settings", 77),
        serde_json::to_vec(body).unwrap(),
    );
    let mut answers = Vec::new();
    let mut effects = Vec::new();
    for action in flatten_actions(action) {
        match action {
            DesktopAction::AnswerDesktopServiceRequest { request: 91, body } => answers.push(body),
            DesktopAction::None => {}
            other => effects.push(other),
        }
    }
    assert_eq!(answers.len(), 1, "one request has one answer");
    (serde_json::from_slice(&answers[0]).unwrap(), effects)
}

fn display_request(operation: &str, rest: serde_json::Value) -> serde_json::Value {
    let mut body = rest;
    body["service"] = "display_settings".into();
    body["version"] = 1.into();
    body["operation"] = operation.into();
    body
}

#[track_caller]
fn display_service_query(state: &mut DesktopState) -> serde_json::Value {
    let query = display_request("query", serde_json::json!({}));
    let (answer, effects) = display_service_call(state, SETTINGS_APPLICATION_ID, &query);
    assert_eq!(effects, [], "reading changes nothing");
    assert_eq!(answer["result"], "display_settings", "{answer}");
    answer
}

/// A change that is tried: what the broker is handed. The answer says it is under way.
#[track_caller]
fn display_service_try(state: &mut DesktopState, body: &serde_json::Value) -> DesktopAction {
    let (answer, effects) = display_service_call(state, SETTINGS_APPLICATION_ID, body);
    assert_eq!(answer["result"], "display_settings", "{answer}");
    assert_eq!(answer["settling"], true);
    let [tried @ DesktopAction::ConfigureDisplays { .. }] = effects.as_slice() else {
        panic!("{effects:?}");
    };
    assert_eq!(
        expect_configure_displays(tried).timeout_seconds,
        DISPLAY_CONFIRMATION_SECONDS,
        "nothing stands before it is kept"
    );
    tried.clone()
}

#[track_caller]
fn display_service_refusal(state: &mut DesktopState, body: &serde_json::Value) -> String {
    let before = state.persistent_state.encode();
    let (answer, effects) = display_service_call(state, SETTINGS_APPLICATION_ID, body);
    assert_eq!(answer["result"], "refused", "{answer}");
    assert_eq!(effects, [], "a refused change does nothing");
    assert_eq!(state.persistent_state.encode(), before);
    answer["reason"].as_str().unwrap().to_owned()
}

/// Edits made one after another, each in the draft the one before it left.
#[track_caller]
fn staged_displays(
    state: &mut DesktopState,
    edits: &[(&str, serde_json::Value)],
) -> serde_json::Value {
    let before = state.clone();
    let mut staged = serde_json::json!({"draft": null});
    for (display, edit) in edits {
        let body = display_request(
            "stage_displays",
            serde_json::json!({"draft": staged["draft"], "display": display, "edit": edit}),
        );
        let (answer, effects) = display_service_call(state, SETTINGS_APPLICATION_ID, &body);
        assert_eq!(answer["result"], "staged", "{edit}: {answer}");
        assert_eq!(effects, []);
        staged = answer;
    }
    assert_eq!(
        (&state.persistent_state, &state.generation_state),
        (&before.persistent_state, &before.generation_state),
        "what is staged is Settings' alone"
    );
    staged
}

fn apply_request(staged: &serde_json::Value) -> serde_json::Value {
    display_request(
        "apply_displays",
        serde_json::json!({"draft": staged["draft"]}),
    )
}

fn color_request(mode: &str, kelvin: u16, temporary: &str) -> serde_json::Value {
    display_request(
        "set_color",
        serde_json::json!({"mode": mode, "kelvin": kelvin, "start_minute": 1200,
                           "end_minute": 420, "temporary": temporary}),
    )
}

/// Two displays side by side whose monitors say who they are, and the second does adaptive sync.
fn two_known_displays() -> DesktopState {
    reset_color_runtime();
    let mut state = with_adaptive_sync(with_adaptive_sync(two_desk_state(), 0), 1);
    let known = |state: &mut DesktopState, index: usize| {
        state.displays[index].physical.as_mut().unwrap().monitor =
            seeddesk_core::desktop_protocol::DisplayMonitorIdentity::Edid {
                fingerprint: ["a", "b"][index].repeat(64),
                manufacturer: ["SAM", "DEL"][index].into(),
                product_code: 2,
                serial_number: None,
            };
    };
    known(&mut state, 0);
    known(&mut state, 1);
    state.displays[0]
        .physical
        .as_mut()
        .unwrap()
        .capabilities
        .vrr = seeddesk_core::desktop_protocol::DisplayHardwareFact::Absent;
    for display in &mut state.displays {
        display.modes.push(mode(1280, 720, 60_000));
        display.modes.push(mode(1280, 720, 50_000));
    }
    update_generation_state(&mut state, |generation| {
        generation.clock = Some(WallClockTime {
            year: 2026,
            month: 12,
            day: 20,
            hour: 12,
            minute: 0,
            second: 0,
        });
    });
    state
}

/// The broker's answer to a trial, as the desktop hears it.
fn answer_trial(
    state: &mut DesktopState,
    id: u64,
    tried: &DesktopAction,
    outcome: DisplayChangeOutcome,
) {
    state.display_change = DisplayChange::Pending {
        id,
        remaining_millis: 15_000,
    };
    settle_color_trial(state);
    assert_eq!(display_service_query(state)["settling"], true);
    if outcome == DisplayChangeOutcome::Kept {
        state.persistent_state = expect_configure_displays(tried)
            .persistent_state
            .clone()
            .into();
    }
    state.display_change = DisplayChange::Finished { id, outcome };
    settle_color_trial(state);
}

const FIRST: &str = "card0-DP-1";
const SECOND: &str = "card0-DP-2";

#[test]
fn display_service_states_every_display_and_the_colors_in_use() {
    let mut state = two_known_displays();
    let answer = display_service_query(&mut state);
    assert_eq!(answer["version"], 1);
    assert_eq!(answer["settling"], false);
    assert_eq!(answer["outcome"], serde_json::Value::Null);
    assert_eq!(answer["problems"], serde_json::json!([]));
    let size = |width, height| serde_json::json!({"width": width, "height": height});
    assert_eq!(
        answer["displays"][1],
        serde_json::json!({
            "connector": SECOND,
            "monitor": {"manufacturer": "DEL", "product_code": 2},
            "enabled": true, "primary": false, "mirrored": false,
            "x": 1920, "y": 0, "width": 1920, "height": 1080,
            "place": {"side": "right", "beside": FIRST},
            "resolution": size(1920, 1080),
            "resolutions": [size(1280, 720), size(1920, 1080)],
            "refresh_mhz": 60_000, "refresh_rates": [60_000, 144_000],
            "orientation": "landscape",
            "orientations": ["landscape", "portrait", "inverted", "portrait_left"],
            "scale_percent": 100, "scales": [100, 125, 150, 175, 200, 225],
            "menu_bar": true, "menu_bar_edge": "bottom",
            "menu_bar_edges": ["bottom", "left", "top", "right"],
            "adaptive_sync": false, "adaptive_sync_available": true,
            "adaptive_sync_refused": false,
        })
    );
    assert_eq!(answer["displays"][0]["primary"], true);
    assert_eq!(answer["displays"][0]["place"]["side"], "left");
    assert_eq!(answer["displays"][0]["adaptive_sync_available"], false);
    let color = &answer["color"];
    for (field, value) in [
        ("mode", serde_json::json!("off")),
        ("kelvin", serde_json::json!(4000)),
        ("lowest_kelvin", serde_json::json!(2000)),
        ("highest_kelvin", serde_json::json!(6500)),
        ("start_minute", serde_json::json!(1200)),
        ("end_minute", serde_json::json!(420)),
        ("temporary", serde_json::json!("follow")),
        ("warm", serde_json::json!(false)),
        ("importing", serde_json::Value::Null),
    ] {
        assert_eq!(color[field], value, "{field}");
    }
    assert_eq!(color["profiles"][1]["display"], SECOND);
    assert_eq!(color["profiles"][1]["name"], serde_json::Value::Null);
    assert_eq!(color["profiles"][1]["session_only"], false);

    // One display stands beside nothing; one that is off keeps its choices.
    let mut off = state.displays.pop().unwrap();
    off.primary = false;
    state.disabled_displays.push(off);
    state.outputs.pop();
    let answer = display_service_query(&mut state);
    assert_eq!(answer["displays"][0]["place"], serde_json::Value::Null);
    assert_eq!(answer["displays"][1]["enabled"], false);
    assert_eq!(
        answer["displays"][1]["menu_bar_edges"],
        serde_json::json!([])
    );
    assert_eq!(answer["color"]["profiles"].as_array().unwrap().len(), 1);
}

#[test]
fn display_service_stages_what_the_panels_own_rows_do() {
    let mut state = two_known_displays();
    // What the panel comes to for the same choices.
    let layout = settings_layout(desk_shell()).unwrap();
    let panel = select_display(open_settings_panel(state.clone()), 1);
    let (panel, _) = press_in(panel, stepper_boxes(layout.resolution).0);
    let (panel, _) = press_in(panel, stepper_boxes(layout.orientation).2);
    let (panel, _) = press_in(panel, stepper_boxes(layout.bar_edge).0);
    let (panel, _) = press_in(panel, layout.adaptive_sync);
    let (panel, _) = press_in(panel, layout.display_primary);

    let staged = staged_displays(
        &mut state,
        &[
            (
                SECOND,
                serde_json::json!({"edit": "resolution", "width": 1280, "height": 720}),
            ),
            (
                SECOND,
                serde_json::json!({"edit": "orientation", "orientation": "portrait"}),
            ),
            (
                SECOND,
                serde_json::json!({"edit": "menu_bar_edge", "edge": settings_state(&panel).unwrap().displays[1].bar_edge}),
            ),
            (
                SECOND,
                serde_json::json!({"edit": "adaptive_sync", "on": true}),
            ),
            (SECOND, serde_json::json!({"edit": "primary"})),
        ],
    );
    assert_eq!(staged["changed"], true);
    assert_eq!(staged["obstacle"], serde_json::Value::Null);
    assert_eq!(
        staged["draft"]["displays"],
        serde_json::to_value(pending(&panel)).unwrap()
    );
    let second = &staged["displays"][1];
    assert_eq!(
        (&second["width"], &second["height"]),
        (&720.into(), &1280.into())
    );
    assert_eq!(second["refresh_rates"], serde_json::json!([50_000, 60_000]));
    assert_eq!(second["primary"], true);

    // Taking every choice back leaves nothing to apply.
    let staged = staged_displays(
        &mut state,
        &[
            (
                FIRST,
                serde_json::json!({"edit": "refresh_rate", "refresh_mhz": 144_000}),
            ),
            (
                FIRST,
                serde_json::json!({"edit": "refresh_rate", "refresh_mhz": 60_000}),
            ),
        ],
    );
    assert_eq!(staged["changed"], false);
}

#[test]
fn display_service_places_displays_without_gaps() {
    let mut state = two_known_displays();
    for (side, first, second) in [
        ("left", (1920, 0), (0, 0)),
        ("right", (0, 0), (1920, 0)),
        ("above", (0, 1080), (0, 0)),
        ("below", (0, 0), (0, 1080)),
    ] {
        let edit = serde_json::json!({"edit": "place", "side": side, "beside": FIRST});
        let staged = staged_displays(&mut state, &[(SECOND, edit)]);
        let at = |index: usize| {
            let display = &staged["displays"][index];
            (
                display["x"].as_i64().unwrap(),
                display["y"].as_i64().unwrap(),
            )
        };
        assert_eq!((at(0), at(1)), (first, second), "{side}");
        assert_eq!(staged["displays"][1]["place"]["side"], side);
    }

    // Among three, the others make room and close the hole the moved one leaves.
    state.outputs = (0..3)
        .map(|index| rect(index * 1920, 0, 1920, 1080))
        .collect();
    rehome_displays(&mut state);
    let third = state.displays[2].name.clone();
    for (moved, side, beside, order) in [
        (FIRST, "right", SECOND, [1, 0, 2]),
        (FIRST, "right", third.as_str(), [2, 0, 1]),
        (SECOND, "right", third.as_str(), [0, 2, 1]),
        (third.as_str(), "left", FIRST, [1, 2, 0]),
        (third.as_str(), "left", SECOND, [0, 2, 1]),
    ] {
        let edit = serde_json::json!({"edit": "place", "side": side, "beside": beside});
        let staged = staged_displays(&mut state, &[(moved, edit)]);
        let columns: Vec<_> = (0..3)
            .map(|index| staged["displays"][index]["x"].as_i64().unwrap() / 1920)
            .collect();
        assert_eq!(columns, order, "{moved} {side} of {beside}");
        assert_eq!(staged["obstacle"], serde_json::Value::Null);
    }
    let edit = serde_json::json!({"edit": "place", "side": "below", "beside": FIRST});
    let staged = staged_displays(&mut state, &[(SECOND, edit)]);
    assert_eq!(staged["displays"][1]["y"], 1080);
    assert_eq!(staged["displays"][2]["x"], 1920, "the hole closes");
}

#[test]
fn display_service_tries_a_staged_arrangement_until_it_is_kept() {
    let mut state = two_known_displays();
    let staged = staged_displays(
        &mut state,
        &[
            (SECOND, serde_json::json!({"edit": "scale", "percent": 150})),
            (SECOND, serde_json::json!({"edit": "menu_bar", "on": false})),
        ],
    );
    let saved = state.persistent_state.encode();
    let tried = display_service_try(&mut state, &apply_request(&staged));
    let requested = expect_configure_displays(&tried).displays;
    assert_eq!(requested[1].scale_percent, 150);
    assert_eq!(
        state.persistent_state.encode(),
        saved,
        "nothing is kept yet"
    );

    // A second change waits for the answer to this one.
    let mut reverted = state.clone();
    answer_trial(&mut reverted, 5, &tried, DisplayChangeOutcome::Reverted);
    let answer = display_service_query(&mut reverted);
    assert_eq!(answer["settling"], false);
    assert_eq!(answer["outcome"], "reverted");
    assert_eq!(answer["problems"], serde_json::json!([]));
    assert_eq!(reverted.persistent_state.encode(), saved);

    answer_trial(&mut state, 5, &tried, DisplayChangeOutcome::Kept);
    assert_eq!(display_service_query(&mut state)["outcome"], "kept");
    assert!(persistent_state(&state).hidden_bars.contains(SECOND));
}

#[test]
fn display_service_says_what_became_of_a_change_that_failed() {
    let mut state = two_known_displays();
    for (outcome, problems) in [
        (DisplayChangeOutcome::ApplyFailed, serde_json::json!([])),
        (
            DisplayChangeOutcome::SaveFailed,
            serde_json::json!(["The display settings are in use, but could not be saved."]),
        ),
        (
            DisplayChangeOutcome::RecoveryFailed,
            serde_json::json!([
                "Some displays could not be restored. Check their cables and try again."
            ]),
        ),
    ] {
        state.display_change = DisplayChange::Finished { id: 3, outcome };
        let answer = display_service_query(&mut state);
        assert_eq!(answer["problems"], problems);
        assert_eq!(answer["outcome"], serde_json::to_value(outcome).unwrap());
    }
}

#[test]
fn display_service_says_why_an_arrangement_cannot_be_used() {
    let mut state = two_known_displays();
    let stage = |draft: &serde_json::Value, display: &str, edit: serde_json::Value| {
        display_request(
            "stage_displays",
            serde_json::json!({"draft": draft, "display": display, "edit": edit}),
        )
    };
    let none = serde_json::Value::Null;
    for (display, edit, reason) in [
        (
            FIRST,
            serde_json::json!({"edit": "resolution", "width": 4096, "height": 10}),
            "does not offer that",
        ),
        (
            FIRST,
            serde_json::json!({"edit": "refresh_rate", "refresh_mhz": 1}),
            "does not offer that",
        ),
        (
            FIRST,
            serde_json::json!({"edit": "scale", "percent": 9000}),
            "does not offer that",
        ),
        (
            FIRST,
            serde_json::json!({"edit": "adaptive_sync", "on": true}),
            "does not offer that",
        ),
        (
            FIRST,
            serde_json::json!({"edit": "menu_bar", "on": false}),
            "does not offer that",
        ),
        (
            "card0-DP-9",
            serde_json::json!({"edit": "primary"}),
            "no longer connected",
        ),
        (
            FIRST,
            serde_json::json!({"edit": "place", "side": "left", "beside": FIRST}),
            "without a gap",
        ),
    ] {
        let refusal = display_service_refusal(&mut state, &stage(&none, display, edit.clone()));
        assert!(refusal.contains(reason), "{edit}: {refusal}");
    }
    let one_off = staged_displays(
        &mut state,
        &[(FIRST, serde_json::json!({"edit": "enabled", "on": false}))],
    );
    assert_eq!(one_off["displays"][1]["primary"], true);
    assert_eq!(
        display_service_refusal(
            &mut state,
            &stage(
                &one_off["draft"],
                SECOND,
                serde_json::json!({"edit": "enabled", "on": false})
            )
        ),
        "Keep at least one display on."
    );
    let mut none_on = one_off.clone();
    none_on["draft"]["displays"][1]["enabled"] = false.into();
    assert_eq!(
        display_service_refusal(&mut state, &apply_request(&none_on)),
        "Keep at least one display on."
    );
    let mut torn = one_off;
    torn["draft"]["displays"][0]["enabled"] = true.into();
    torn["draft"]["displays"][0]["x"] = 9000.into();
    assert!(display_service_refusal(&mut state, &apply_request(&torn))
        .contains("cannot be used like this"));

    // Somebody changed the displays while Settings held its draft.
    let staged = staged_displays(
        &mut state,
        &[(SECOND, serde_json::json!({"edit": "scale", "percent": 150}))],
    );
    state.displays[0].mode.refresh_mhz = 144_000;
    let changed = display_service_refusal(&mut state, &apply_request(&staged));
    assert!(changed.contains("changed in the meantime"), "{changed}");
}

#[test]
fn display_service_tries_night_light_and_leaves_the_panels_draft_alone() {
    let mut state = two_known_displays();
    update_generation_state(&mut state, |generation| {
        generation.display_color.draft = Some(DisplayColorPreferences {
            kelvin: 2500,
            ..Default::default()
        });
    });
    let (answer, effects) = display_service_call(
        &mut state,
        SETTINGS_APPLICATION_ID,
        &color_request("off", 4000, "follow"),
    );
    assert_eq!(
        (answer["settling"].clone(), effects),
        (false.into(), vec![]),
        "nothing to try"
    );

    let mut empty = color_request("scheduled", 3000, "follow");
    empty["end_minute"] = 1200.into();
    assert_eq!(
        display_service_refusal(&mut state, &empty),
        "Choose different start and end times for Night Light."
    );
    for kelvin in [1999, 6501] {
        display_service_refusal(&mut state, &color_request("manual", kelvin, "follow"));
    }

    let tried = display_service_try(&mut state, &color_request("scheduled", 3000, "on"));
    let DesktopAction::ConfigureDisplays {
        output_colors: Some(colors),
        ..
    } = &tried
    else {
        panic!("{tried:?}");
    };
    assert_eq!(colors.len(), 2, "every display turns warmer");
    assert_eq!(
        generation_state(&state)
            .display_color
            .draft
            .as_ref()
            .unwrap()
            .kelvin,
        2500
    );
    let mut reverted = state.clone();
    answer_trial(&mut reverted, 7, &tried, DisplayChangeOutcome::Reverted);
    let color = display_service_query(&mut reverted)["color"].clone();
    assert_eq!(
        (&color["mode"], &color["kelvin"]),
        (&"off".into(), &4000.into())
    );

    answer_trial(&mut state, 7, &tried, DisplayChangeOutcome::Kept);
    let color = display_service_query(&mut state)["color"].clone();
    assert_eq!(
        (&color["mode"], &color["kelvin"]),
        (&"scheduled".into(), &3000.into())
    );
    assert_eq!(
        (&color["temporary"], &color["warm"]),
        (&"on".into(), &true.into())
    );
}

#[test]
fn display_service_tries_an_imported_profile_once_it_was_read() {
    let mut state = two_known_displays();
    let import = |path: &str| {
        display_request(
            "import_icc",
            serde_json::json!({"display": SECOND, "path": path.as_bytes()}),
        )
    };
    let remove = display_request("remove_icc", serde_json::json!({"display": SECOND}));
    let (answer, effects) = display_service_call(
        &mut state,
        SETTINGS_APPLICATION_ID,
        &import("/home/me/desk.icc"),
    );
    assert_eq!(effects, []);
    assert_eq!(
        (&answer["settling"], &answer["color"]["importing"]),
        (&true.into(), &SECOND.into())
    );
    for busy in [
        &import("/home/me/other.icc"),
        &color_request("manual", 3000, "follow"),
    ] {
        assert!(display_service_refusal(&mut state, busy).contains("still being read"));
    }

    let token = generation_state(&state).display_color.import_token;
    let mut damaged = state.clone();
    accept_color_profile_completion(
        &mut damaged,
        token,
        ProfileCompletion::Imported(Err("Choose a regular ICC file.".into())),
    );
    let answer = display_service_query(&mut damaged);
    assert_eq!(answer["settling"], false);
    assert_eq!(
        answer["problems"],
        serde_json::json!(["Choose a regular ICC file."])
    );

    let profile = seeddesk_core::color::CompiledDisplayProfile::from_icc(
        &display_color_tests::profile_bytes(),
    )
    .unwrap();
    accept_color_profile_completion(
        &mut state,
        token,
        ProfileCompletion::Imported(Ok(Box::new(profile))),
    );
    assert_eq!(display_service_query(&mut state)["settling"], true);
    // The panel's own Apply came first: what it led to is still being saved, and the profile does
    // not replace it.
    let mut overtaken = state.clone();
    overtaken.display_change = DisplayChange::Saving { id: 2 };
    assert_eq!(
        try_imported_color_profile(&mut overtaken),
        DesktopAction::None
    );
    overtaken.display_change = DisplayChange::Idle;
    let problem = display_service_query(&mut overtaken)["problems"][0].clone();
    assert!(problem
        .as_str()
        .unwrap()
        .contains("Import the profile again"));
    let tried = try_imported_color_profile(&mut state);
    assert_eq!(
        try_imported_color_profile(&mut state),
        DesktopAction::None,
        "once"
    );
    answer_trial(&mut state, 8, &tried, DisplayChangeOutcome::Kept);
    let profiles = display_service_query(&mut state)["color"]["profiles"].clone();
    assert!(profiles[1]["name"].is_string(), "{profiles}");
    assert_eq!(profiles[0]["name"], serde_json::Value::Null);

    let tried = display_service_try(&mut state, &remove);
    answer_trial(&mut state, 9, &tried, DisplayChangeOutcome::Kept);
    let profiles = display_service_query(&mut state)["color"]["profiles"].clone();
    assert_eq!(profiles[1]["name"], serde_json::Value::Null);
    let (_, effects) = display_service_call(&mut state, SETTINGS_APPLICATION_ID, &remove);
    assert_eq!(effects, [], "there is nothing left to remove");
    reset_color_runtime();
}

#[test]
fn display_service_answers_settings_alone_and_only_in_its_own_version() {
    let mut state = two_known_displays();
    let query = display_request("query", serde_json::json!({}));
    let warmer = color_request("manual", 3000, "follow");
    for application in ["notepad", MUTATOR_APPLICATION_ID] {
        for body in [&query, &warmer] {
            let (answer, effects) = display_service_call(&mut state, application, body);
            assert_eq!(answer["result"], "refused");
            assert_eq!(answer["reason"], "Only Settings can change these.");
            assert_eq!(effects, []);
        }
    }
    for (field, value) in [
        ("version", serde_json::json!(2)),
        ("operation", serde_json::json!("open")),
        ("surprise", serde_json::json!(true)),
        ("mode", serde_json::json!("sunset")),
    ] {
        let mut body = warmer.clone();
        body[field] = value;
        assert!(
            display_service_refusal(&mut state, &body).contains("matching versions"),
            "{body}"
        );
    }
}

#[test]
fn display_service_changes_nothing_while_the_desktop_is_locked_or_asks() {
    let mut state = two_known_displays();
    let staged = staged_displays(
        &mut state,
        &[(SECOND, serde_json::json!({"edit": "scale", "percent": 150}))],
    );
    let changes = [
        apply_request(&staged),
        color_request("manual", 3000, "follow"),
        display_request(
            "import_icc",
            serde_json::json!({"display": FIRST, "path": b"/a.icc"}),
        ),
        display_request("remove_icc", serde_json::json!({"display": FIRST})),
    ];
    let waiting = "The desktop is locked or waiting for an answer.";
    let mut asking = state.clone();
    let output = shell_outputs(&asking)[0];
    begin_shutdown_confirmation(&mut asking, output, SessionDirective::PowerOff);
    let mut locked = state.clone();
    let _ = lock_desktop(&mut locked);
    for change in &changes {
        assert_eq!(display_service_refusal(&mut asking, change), waiting);
        assert_eq!(display_service_refusal(&mut locked, change), waiting);
    }
    assert_eq!(
        display_service_query(&mut locked)["displays"]
            .as_array()
            .unwrap()
            .len(),
        2
    );

    // A change still being saved holds the next one back too.
    state.display_change = DisplayChange::Saving { id: 4 };
    for change in &changes {
        assert!(display_service_refusal(&mut state, change).contains("not finished yet"));
    }
}

#[test]
fn the_panel_leads_to_its_pages_in_settings() {
    let mut state = open_settings_panel(two_desk_state());
    let window = state.windows[0].id;
    state.windows[0].application_id = Some(SETTINGS_APPLICATION_ID.to_owned());
    let layout = settings_layout(desk_shell()).unwrap();
    for language in seeddesk_locale::Language::ALL {
        let shown = locale_settings::DESKTOP_MESSAGES.text_or_key(language, "Open in Settings…");
        assert!(
            text_width(body_font(), shown) + 16 <= layout.title.width,
            "{shown} is cut short"
        );
    }
    let button = open_settings_button(&layout).unwrap();
    for (color, section) in [(false, "displays"), (true, "display-color")] {
        let mut state = state.clone();
        update_generation_state(&mut state, |generation| {
            generation.display_color.settings_page = color;
        });
        let targets = display_settings_targets(&state, &layout);
        let (place, _, role, enabled) = targets
            .iter()
            .find(|(_, label, _, _)| label == "Open in Settings…")
            .expect("the panel offers the page");
        assert_eq!((*place, *role, *enabled), (button, "button", true));
        for (other, label, _, _) in targets.iter().filter(|target| target.0 != button) {
            assert!(!overlaps(*other, button), "{label} lies under it");
        }
        let (state, _) = press_in(state, button);
        let generation = generation_state(&state);
        assert!(generation.settings.is_none(), "the panel makes way");
        assert_eq!(state.focused_window, Some(window));
        let [pending] = generation.activation.pending.as_slice() else {
            panic!("{:?}", generation.activation.pending);
        };
        assert_eq!(
            (pending.application_id.as_str(), pending.section.as_str()),
            (SETTINGS_APPLICATION_ID, section)
        );
    }
    // A display without the room keeps the whole panel and leaves the way out.
    let small = settings_layout(shell(rect(0, 0, 800, 600))).unwrap();
    assert_eq!(open_settings_button(&small), None);
}

/// The title and the two page buttons beside it share one row.
#[test]
fn the_panels_title_and_page_buttons_fit_in_every_language() {
    let layout = settings_layout(desk_shell()).unwrap();
    let title_room = display_settings_title_width(&layout);
    let mut cut = Vec::new();
    for language in seeddesk_locale::Language::ALL {
        for (key, font, room) in [
            ("Displays & Power", heading_font(), title_room),
            ("Displays", body_font(), PAGE_TAB_WIDTH - PAGE_TAB_INSET),
            ("Color", body_font(), PAGE_TAB_WIDTH - PAGE_TAB_INSET),
            ("Power", body_font(), PAGE_TAB_WIDTH - PAGE_TAB_INSET),
        ] {
            let shown = locale_settings::DESKTOP_MESSAGES.text_or_key(language, key);
            let width = text_width(font, shown);
            if width > room {
                cut.push(format!("{shown} is {width} wide and has {room}"));
            }
        }
    }
    assert!(cut.is_empty(), "{cut:?}");
}
