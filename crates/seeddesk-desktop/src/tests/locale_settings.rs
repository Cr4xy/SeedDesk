// Clock observations also dispatch read-only pointer discovery and dependency
// maintenance. Preference scenarios must not issue other operations.
#[test]
fn catalog_launcher_labels_and_aliases_follow_cached_interface_language() {
    use seeddesk_core::desktop_protocol::RepositoryApplicationLocale;
    use seeddesk_locale::Language;
    let _restore = AppearanceGuard::capture().with_cleanup(forget_locale_cache);
    let _programs = program::hold_test_catalog();
    let mut app = catalog_app("localized-fixture", 640, 480);
    app.title = "Interval Fixture".into();
    app.description = "Canonical description".into();
    app.keywords = vec!["pomodoro".into()];
    app.locales.insert(
        "de".into(),
        RepositoryApplicationLocale {
            title: Some("Zeitmesser".into()),
            description: Some("Arbeitszeit im Blick".into()),
            keywords: vec!["Uhr".into()],
        },
    );
    app.locales.insert(
        "en".into(),
        RepositoryApplicationLocale {
            keywords: vec!["sessionalias".into()],
            ..Default::default()
        },
    );
    let untranslated = catalog_app("plain-fixture", 640, 480);
    let _catalog = hold_catalog(vec![app.clone(), untranslated.clone()]);
    let mut state = click_focus_state();
    update_persistent_state(&mut state, |p| p.locale.language = Language::English);
    refresh_locale(&state);
    let english = menu_items();
    let row = english
        .iter()
        .find(|item| matches!(item.action, MenuAction::LaunchCatalog(0)))
        .unwrap();
    assert_eq!(row.name.as_ref(), "Interval Fixture");
    assert_eq!(row.detail.as_ref(), "Canonical description");
    assert!(menu_match_rank(row, "sessionalias").is_some());
    assert!(menu_match_rank(row, "uhr").is_none());
    update_persistent_state(&mut state, |p| p.locale.language = Language::German);
    refresh_locale(&state);
    let german = menu_items();
    assert!(
        !Rc::ptr_eq(&english, &german),
        "changing language invalidates the existing menu cache"
    );
    let row = german
        .iter()
        .find(|item| matches!(item.action, MenuAction::LaunchCatalog(0)))
        .unwrap();
    assert_eq!(row.name.as_ref(), "Zeitmesser");
    assert_eq!(row.detail.as_ref(), "Arbeitszeit im Blick");
    for query in [
        "zeit",
        "arbeitszeit",
        "uhr",
        "pomodoro",
        "interval",
        "localized",
    ] {
        assert!(menu_match_rank(row, query).is_some(), "{query}");
    }
    assert!(menu_match_rank(row, "sessionalias").is_none());
    assert_eq!(catalog_title(&untranslated), untranslated.title);
    assert_eq!(catalog_description(&untranslated), untranslated.description);
    let choices = rank_programs(&RankInputs {
        own: &[],
        catalog: std::slice::from_ref(&app),
        entries: &[],
        unlisted: &[],
        mime_type: "text/plain",
        ancestors: &[],
        fallback: None,
        default: None,
        links: false,
    });
    assert_eq!(choices[0].name, "Zeitmesser");
    assert_eq!(choices[0].detail, "Arbeitszeit im Blick");
    assert_eq!(choices[0].program, app.id);
    assert_eq!(app.id, "localized-fixture");
    assert!(matches!(row.action, MenuAction::LaunchCatalog(0)));
    update_persistent_state(&mut state, |p| p.locale.language = Language::English);
    refresh_locale(&state);
    let restored = menu_items();
    let row = restored
        .iter()
        .find(|item| matches!(item.action, MenuAction::LaunchCatalog(0)))
        .unwrap();
    assert_eq!(row.name.as_ref(), "Interval Fixture");
    assert!(menu_match_rank(row, "uhr").is_none());
}

#[track_caller]
fn locale_updated_state(response: DesktopResponse) -> DesktopState {
    let (mut state, action) = expect_updated(response);
    let action = apply_test_tablet_discovery(&mut state, action);
    for action in flatten_actions(action) {
        match action {
            DesktopAction::None | DesktopAction::QueryPointerDevices { .. } => {}
            DesktopAction::StartBackgroundJob {
                application_id,
                parameters,
                timeout_millis: 300_000,
                ..
            } => {
                assert_eq!(application_id, MUTATOR_APPLICATION_ID);
                assert_eq!(
                    parameters,
                    BTreeMap::from([(DEPENDENCY_UPDATES_PARAMETER.to_owned(), b"scan".to_vec())])
                );
            }
            other => panic!("unexpected operation: {other:?}"),
        }
    }
    state
}

#[track_caller]
fn locale_request(
    state: &mut DesktopState,
    app: &str,
    change: Option<seeddesk_locale::Change>,
) -> seeddesk_locale::Reply {
    let action = app_service_call(
        state,
        72,
        app,
        4,
        asking_program("/opt/seeddesk/control-fixture", 5310),
        serde_json::to_vec(&seeddesk_locale::Request {
            service: "locale".into(),
            version: 1,
            change,
        })
        .unwrap(),
    );
    let answer = match action {
        DesktopAction::Batch { mut actions } => {
            assert!(matches!(
                actions.pop(),
                Some(DesktopAction::SavePersistentState { request: Some(_) })
            ));
            assert_eq!(actions.len(), 1, "{actions:?}");
            actions.pop().unwrap()
        }
        action => action,
    };
    let (request, body) = expect_service_reply(&answer);
    assert_eq!(request, 72);
    serde_json::from_slice(body).unwrap()
}

fn locale_settings_call(
    state: &mut DesktopState,
    request: u64,
    call: seeddesk_locale::SettingsRequest,
) -> DesktopAction {
    app_service_call(
        state,
        request,
        SETTINGS_APPLICATION_ID,
        4,
        asking_program("/opt/seeddesk/control-fixture", 5310),
        serde_json::to_vec(&call).unwrap(),
    )
}
fn locale_set(change: seeddesk_locale::Change) -> seeddesk_locale::SettingsRequest {
    seeddesk_locale::SettingsRequest::Set {
        service: "locale".into(),
        version: seeddesk_locale::SETTINGS_VERSION,
        change,
    }
}
fn locale_query() -> seeddesk_locale::SettingsRequest {
    seeddesk_locale::SettingsRequest::Query {
        service: "locale".into(),
        version: seeddesk_locale::SETTINGS_VERSION,
    }
}
fn locale_retry() -> seeddesk_locale::SettingsRequest {
    seeddesk_locale::SettingsRequest::Retry {
        service: "locale".into(),
        version: seeddesk_locale::SETTINGS_VERSION,
    }
}
fn flat_actions(action: DesktopAction) -> Vec<DesktopAction> {
    flatten_actions(action)
        .into_iter()
        .filter(|item| *item != DesktopAction::None)
        .collect()
}
fn locale_outcome(
    action: DesktopAction,
) -> (
    Option<seeddesk_core::desktop_protocol::PersistentWriteId>,
    Vec<(u64, seeddesk_locale::SaveStatus)>,
) {
    let mut tag = None;
    let mut answers = Vec::new();
    for action in flat_actions(action) {
        match action {
            DesktopAction::SavePersistentState { request } => {
                assert!(tag.is_none(), "one write per response");
                tag = Some(request.expect("locale writes are tagged"));
            }
            DesktopAction::AnswerDesktopServiceRequest { request, body } => {
                let seeddesk_locale::SettingsReply::Preferences { save, .. } =
                    serde_json::from_slice(&body).unwrap()
                else {
                    panic!("{}", String::from_utf8_lossy(&body));
                };
                answers.push((request, save));
            }
            other => panic!("unexpected operation: {other:?}"),
        }
    }
    (tag, answers)
}
fn locale_receipt(
    state: &mut DesktopState,
    request: Option<seeddesk_core::desktop_protocol::PersistentWriteId>,
    saved: &serde_json::Value,
    error: Option<&str>,
) -> Vec<(u64, seeddesk_locale::SaveStatus)> {
    let (tag, answers) = locale_outcome(locale_preferences_saved(state, request, saved, error));
    assert!(tag.is_none());
    answers
}

/// A failed locale write keeps the choice applied and preserves the error across reads;
/// re-selecting the same value or Retry writes again, and only the newest write's receipt settles
/// it.
#[test]
fn locale_failed_save_is_kept_until_a_same_value_retry_is_saved() {
    use seeddesk_locale::{Change, Language, SaveStatus};
    let mut state = ticked_desk_state();
    let (first, answers) = locale_outcome(locale_settings_call(
        &mut state,
        1,
        locale_set(Change::Language(Language::German)),
    ));
    let first = first.expect("a changed choice writes");
    assert!(answers.is_empty(), "answered once saving settles");
    assert_eq!(persistent_state(&state).locale.language, Language::German);
    assert_eq!(
        locale_outcome(locale_settings_call(&mut state, 2, locale_query())),
        (None, vec![(2, SaveStatus::Saving)])
    );
    let written = state.persistent_state.encode();
    let failed = SaveStatus::Failed {
        reason: "Disk is full.".into(),
    };
    assert_eq!(
        locale_receipt(&mut state, Some(first), &written, Some("Disk is full.")),
        [(1, failed.clone())]
    );
    assert_eq!(
        locale_outcome(locale_settings_call(&mut state, 3, locale_query())),
        (None, vec![(3, failed.clone())]),
        "a read never clears or writes"
    );
    let (second, answers) = locale_outcome(locale_settings_call(
        &mut state,
        4,
        locale_set(Change::Language(Language::German)),
    ));
    let second = second.expect("the same choice after a failure writes again");
    assert_ne!(second, first);
    assert!(answers.is_empty());
    assert!(locale_receipt(&mut state, Some(first), &written, None).is_empty());
    let (none, answers) = locale_outcome(locale_settings_call(&mut state, 5, locale_retry()));
    assert_eq!(none, None, "a retry joins the write under way");
    assert!(answers.is_empty());
    assert_eq!(
        locale_receipt(&mut state, Some(second), &written, None),
        [(4, SaveStatus::Saved), (5, SaveStatus::Saved)]
    );
    assert_eq!(
        locale_outcome(locale_settings_call(&mut state, 6, locale_retry())),
        (None, vec![(6, SaveStatus::Saved)]),
        "nothing to save again"
    );
    let migrated = migrate_state(state);
    assert_eq!(
        locale_outcome(locale_settings_call(
            &mut migrated.clone(),
            7,
            locale_query()
        )),
        (None, vec![(7, SaveStatus::Saved)])
    );
}

/// Version 1 Settings requests keep their immediate reply format and use tagged writes so only the
/// newest receipt settles state; untagged rescues count only if they carry standing preferences.
#[test]
fn locale_version_one_changes_answer_at_once_and_are_tracked_by_their_tag() {
    use seeddesk_locale::{Change, Language, Region, SaveStatus};
    let mut state = ticked_desk_state();
    let action = app_service_call(
        &mut state,
        72,
        SETTINGS_APPLICATION_ID,
        4,
        asking_program("/opt/seeddesk/control-fixture", 5310),
        serde_json::to_vec(&seeddesk_locale::Request {
            service: "locale".into(),
            version: 1,
            change: Some(Change::Region(Some(Region::Germany))),
        })
        .unwrap(),
    );
    let actions = flat_actions(action);
    let (request, body) = expect_service_reply(&actions[0]);
    assert_eq!(request, 72);
    assert_eq!(
        body,
        serde_json::to_vec(&seeddesk_locale::Reply::Preferences {
            version: 1,
            preferences: persistent_state(&state).locale.clone(),
        })
        .unwrap()
        .as_slice()
    );
    let DesktopAction::SavePersistentState {
        request: Some(older),
    } = actions[1]
    else {
        panic!("{actions:?}")
    };
    let region_only = state.persistent_state.encode();
    let (newer, _) = locale_outcome(locale_settings_call(
        &mut state,
        1,
        locale_set(Change::Language(Language::German)),
    ));
    let both = state.persistent_state.encode();
    assert!(
        locale_receipt(&mut state, Some(older), &region_only, Some("Disk is full.")).is_empty()
    );
    assert_eq!(
        locale_receipt(&mut state, newer, &both, None),
        [(1, SaveStatus::Saved)]
    );
    // The clock's own menu writes untagged. A failed write carrying its
    // change shows; a later unrelated write carrying it again rescues it.
    open_time_settings(&mut state, 0, false);
    activate_time_setting(&mut state, 1);
    let clock = state.persistent_state.encode();
    assert_eq!(
        locale_outcome(locale_settings_call(&mut state, 2, locale_query())),
        (None, vec![(2, SaveStatus::Saving)])
    );
    assert!(locale_receipt(&mut state, None, &both, Some("Disk is full.")).is_empty());
    locale_receipt(&mut state, None, &clock, Some("Disk is full."));
    assert!(matches!(
        locale_outcome(locale_settings_call(&mut state, 3, locale_query())).1[0].1,
        SaveStatus::Failed { .. }
    ));
    locale_receipt(&mut state, None, &clock, None);
    assert_eq!(
        locale_outcome(locale_settings_call(&mut state, 4, locale_query())),
        (None, vec![(4, SaveStatus::Saved)])
    );
}
#[test]
fn locale_queries_and_contextual_opening_do_not_write_preferences() {
    let mut state = ticked_desk_state();
    let before = state.persistent_state.encode();
    assert!(matches!(
        locale_request(&mut state, "calculator", None),
        seeddesk_locale::Reply::Preferences { .. }
    ));
    assert!(matches!(
        locale_request(
            &mut state,
            "unrelated-application",
            Some(seeddesk_locale::Change::Language(
                seeddesk_locale::Language::German
            ))
        ),
        seeddesk_locale::Reply::Unavailable { .. }
    ));
    open_time_settings(&mut state, 0, false);
    assert!(time_settings_layout(&state).is_some());
    assert_eq!(state.persistent_state, before);
    open_time_settings(&mut state, 0, true);
    assert_eq!(state.persistent_state, before);
}
#[test]
fn calendar_settings_write_week_numbers_as_a_box_with_no_third_state() {
    let mut state = ticked_desk_state();
    open_time_settings(&mut state, 0, true);
    let (_, _, rows) = time_settings_layout(&state).unwrap();
    let labels = time_settings_labels(true);
    assert_eq!(rows.len(), labels.len());
    assert_eq!(labels.last().map(String::as_str), Some("Close"));
    let week_numbers = labels.len() - 2;

    // The first weekday is one choice out of eight, so those rows wear the
    // round mark. Showing week numbers is on or off and wears the box, which
    // is the whole difference a reader has to go on.
    for (row, label) in labels.iter().enumerate().take(week_numbers) {
        assert!(
            label.starts_with('\u{25cf}') || label.starts_with('\u{25cb}'),
            "row {row} picks one of the first weekdays: {label}"
        );
    }
    assert_eq!(labels[week_numbers], "\u{25a1} Show week numbers");

    // Toggling the checkbox fills or empties it; intentionally omits a reset to unset regional
    // default because unset read identically to off (a third state with no third look).
    activate_time_setting(&mut state, week_numbers);
    assert_eq!(
        owned_persistent_state(&state).locale.show_week_numbers,
        Some(true)
    );
    assert_eq!(
        time_settings_labels(true)[week_numbers],
        "\u{25a0} Show week numbers"
    );
    for row in 0..week_numbers {
        activate_time_setting(&mut state, row);
        assert_eq!(
            owned_persistent_state(&state).locale.show_week_numbers,
            Some(true),
            "row {row} must leave week numbers alone"
        );
        assert!(
            time_settings_layout(&state).is_some(),
            "row {row} stays open"
        );
    }
    activate_time_setting(&mut state, week_numbers);
    assert_eq!(
        owned_persistent_state(&state).locale.show_week_numbers,
        Some(false)
    );

    activate_time_setting(&mut state, labels.len());
    assert!(time_settings_layout(&state).is_some());
    activate_time_setting(&mut state, labels.len() - 1);
    assert!(time_settings_layout(&state).is_none());
}
#[test]
fn locale_selection_uses_the_login_territory_without_guessing_from_the_language() {
    use seeddesk_locale::Region;
    for region in Region::ALL {
        assert_eq!(session_region(region.locale()), Some(region));
        assert_eq!(session_region(region.tag()), Some(region));
    }
    assert_eq!(session_region("en_DE.UTF-8@euro"), Some(Region::Germany));
    assert_eq!(session_region("cy_gb.utf8"), Some(Region::UnitedKingdom));
    assert_eq!(session_region("es-Latn-US"), Some(Region::UnitedStates));
    for locale in [
        "", "C", "C.UTF-8", "POSIX", "de", "en", "en_CA", "de_AT", "en_USA", "_DE", "en_GB_US",
    ] {
        assert_eq!(session_region(locale), None, "{locale}");
    }
}

#[test]
fn locale_short_readings_follow_the_region_without_the_bars_visibility_switches() {
    use seeddesk_locale::{HourCycle, Region};
    let _restore = AppearanceGuard::capture().with_cleanup(forget_locale_cache);
    let mut state = ticked_desk_state();
    let now = evening_time();
    let earlier = WallClockTime { day: 3, ..now };
    update_persistent_state(&mut state, |p| p.locale.region = Some(Region::UnitedStates));
    refresh_locale(&state);
    assert!(lock_clock_label(now).starts_with("5:30"));
    assert!(lock_clock_label(now).ends_with("PM"));
    assert_eq!(lock_date_label(now), "08/04/2026");
    assert_eq!(short_date_label(earlier), "08/03/2026");
    assert_eq!(short_clock_label(earlier), lock_clock_label(now));
    update_persistent_state(&mut state, |p| {
        p.locale.show_date = Some(false);
        p.locale.hour_cycle = Some(HourCycle::TwentyFour);
    });
    refresh_locale(&state);
    assert_eq!(lock_clock_label(now), "17:30");
    assert_eq!(lock_date_label(now), "08/04/2026");
    update_persistent_state(&mut state, |p| {
        p.locale.region = None;
        p.locale.hour_cycle = Some(HourCycle::Twelve);
    });
    refresh_locale(&state);
    assert_eq!(lock_clock_label(now), "17:30");
    assert_eq!(lock_date_label(now), "04.08.2026");
}

#[test]
fn locale_language_region_overrides_and_keyboard_have_independent_sources() {
    use seeddesk_locale::{Change, FirstWeekday, HourCycle, Language, Region};
    let mut state = ticked_desk_state();
    update_persistent_state(&mut state, |p| {
        p.locale.hour_cycle = Some(HourCycle::Twelve);
        p.locale.first_weekday = Some(FirstWeekday::Wednesday);
    });
    let keyboard = owned_persistent_state(&state).keyboard;
    locale_request(
        &mut state,
        SETTINGS_APPLICATION_ID,
        Some(Change::Region(Some(Region::Germany))),
    );
    let p = owned_persistent_state(&state).locale;
    assert_eq!(p.language, Language::English);
    assert_eq!(p.hour_cycle, Some(HourCycle::Twelve));
    assert_eq!(p.first_weekday, Some(FirstWeekday::Wednesday));
    locale_request(
        &mut state,
        SETTINGS_APPLICATION_ID,
        Some(Change::Language(Language::German)),
    );
    assert_eq!(owned_persistent_state(&state).keyboard, keyboard);
    assert_eq!(ui_text("Clock settings"), "Uhreinstellungen");
    assert_eq!(ui_count("{count} recordings", 1), "1 Aufnahme");
    assert_eq!(ui_count("{count} recordings", 2), "2 Aufnahmen");
    open_time_settings(&mut state, 0, false);
    activate_time_setting(&mut state, 0);
    assert!(owned_persistent_state(&state).locale.hour_cycle.is_none());
    assert_eq!(
        owned_persistent_state(&state).locale.first_weekday,
        Some(FirstWeekday::Wednesday)
    );
}
#[test]
fn locale_context_controls_have_distinct_pointer_and_keyboard_workflows() {
    let mut state = ticked_desk_state();
    let clock = desk_clock_box();
    state.pointer = pt(f64::from(clock.x + 2), f64::from(clock.y + 2));
    let state = locale_updated_state(answered_event(
        state,
        pointer_down_event(273, pt(f64::from(clock.x + 2), f64::from(clock.y + 2))),
    ));
    assert!(owned_generation_state(&state).time_settings.is_some());
    assert!(owned_generation_state(&state).calendar.is_none());
    let (state, _, _) = display_key(state, 1);
    let state = open_calendar_panel(state);
    let (state, _, _) = display_key(state, 15);
    let (state, _, _) = display_key(state, 15);
    let (state, _, _) = display_key(state, 28);
    assert!(
        owned_generation_state(&state)
            .time_settings
            .unwrap()
            .calendar
    );
    assert!(owned_generation_state(&state).calendar.is_none());
    let (state, _, _) = press_key(state, logo(), LOCK_EVDEV_CODE);
    assert!(
        owned_generation_state(&state).locked(),
        "context controls must not eat Super+L"
    );
    assert!(owned_generation_state(&state).time_settings.is_none());
}
#[test]
fn locale_current_calendar_follows_midnight_but_browsed_months_stay_put() {
    let state = open_calendar_panel(ticked_desk_state());
    let next = WallClockTime {
        year: 2027,
        month: 1,
        day: 1,
        hour: 0,
        minute: 0,
        second: 0,
    };
    let state = locale_updated_state(answered_event(state, DesktopEvent::Clock { time: next }));
    assert_eq!(on_view(&state), (2027, 1));
    assert_eq!(locale_clock_lines(next).1, "01.01.2027");
    let (state, _, _) = display_key(state, 105);
    assert_eq!(on_view(&state), (2026, 12));
    let state = locale_updated_state(answered_event(
        state,
        DesktopEvent::Clock {
            time: WallClockTime { month: 2, ..next },
        },
    ));
    assert_eq!(on_view(&state), (2026, 12));
}
#[test]
fn locale_saved_state_survives_migration_and_older_supported_field_carrying() {
    use seeddesk_locale::{Change, Region};
    let mut state = ticked_desk_state();
    locale_request(
        &mut state,
        SETTINGS_APPLICATION_ID,
        Some(Change::Region(Some(Region::Germany))),
    );
    update_persistent_state(&mut state, |p| {
        p.locale
            .carried
            .insert("future-format".into(), serde_json::json!({"value":3}));
    });
    let before = state.persistent_state.encode();
    let windows = state.windows.clone();
    let state = migrate_state(state);
    assert_eq!(state.persistent_state, before);
    assert_eq!(state.windows, windows);
    // This is the previous generation's existing unknown-field preservation contract.
    #[derive(Serialize, Deserialize)]
    struct Older {
        hidden_bars: BTreeSet<String>,
        #[serde(flatten)]
        carried: BTreeMap<String, serde_json::Value>,
    }
    let older: Older = serde_json::from_value(before.clone()).unwrap();
    assert_eq!(serde_json::to_value(older).unwrap(), before);
    let restored: PersistentState = serde_json::from_value(before).unwrap();
    assert_eq!(restored.locale.region, Some(Region::Germany));
    assert!(restored.locale.carried.contains_key("future-format"));
}
#[test]
fn locale_launch_parameters_do_not_overwrite_keyboard_or_machine_formats() {
    use seeddesk_locale::{Change, Region};
    let mut state = ticked_desk_state();
    let mut parameters = BTreeMap::new();
    add_locale_launch_parameters(&mut parameters);
    assert_eq!(
        parameters.len(),
        1,
        "only the private complete snapshot is added"
    );
    let snapshot: seeddesk_locale::Reply =
        serde_json::from_slice(&parameters["locale-preferences"]).unwrap();
    assert!(
        matches!(snapshot, seeddesk_locale::Reply::Preferences { version: 1, preferences } if preferences == seeddesk_locale::Preferences::default())
    );
    locale_request(
        &mut state,
        SETTINGS_APPLICATION_ID,
        Some(Change::Region(Some(Region::Germany))),
    );
    add_locale_launch_parameters(&mut parameters);
    assert_eq!(parameters["locale-language"], b"en");
    assert_eq!(parameters["locale-region"], b"de-DE");
    assert_eq!(parameters["locale-formats"], b"de_DE.UTF-8");
    assert!(!parameters.contains_key("LANG"));
    assert_eq!(serde_json::to_string(&1234.5).unwrap(), "1234.5");
    update_persistent_state(&mut state, |p| {
        p.locale.hour_cycle = Some(seeddesk_locale::HourCycle::Twelve);
        p.locale.show_seconds = Some(true);
        p.locale.show_date = Some(false);
        p.locale.show_weekday = Some(true);
        p.locale.first_weekday = Some(seeddesk_locale::FirstWeekday::Saturday);
        p.locale.show_week_numbers = Some(false);
        p.locale
            .carried
            .insert("future-data".into(), serde_json::json!("x".repeat(5000)));
    });
    refresh_locale(&state);
    add_locale_launch_parameters(&mut parameters);
    assert!(parameters["locale-preferences"].len() <= 4096);
    let seeddesk_locale::Reply::Preferences {
        version: 1,
        preferences: launched,
    } = serde_json::from_slice(&parameters["locale-preferences"]).unwrap()
    else {
        panic!("a complete snapshot")
    };
    let mut known = owned_persistent_state(&state).locale.clone();
    assert!(
        known.carried.contains_key("future-data"),
        "persistent unknown fields survive"
    );
    known.carried.clear();
    assert_eq!(launched, known);
    assert!(generation_manifest(desktop_policy()).applications.iter().any(|app| matches!(
        app.environment.get("SEEDDESK_LOCALE_PREFERENCES"),
        Some(ApplicationValue::OptionalLaunchParameter { name, .. }) if name == "locale-preferences")));

    seeddesk_core::desktop_protocol::validate_application_registry(
        &generation_manifest(desktop_policy()).applications,
    )
    .unwrap();
}
#[test]
fn locale_first_day_of_the_week_reaches_new_apps_as_the_region_or_the_person_has_it() {
    use seeddesk_locale::{Change, FirstWeekday, Region};
    let mut state = ticked_desk_state();
    let first_weekday = || {
        let mut parameters = BTreeMap::new();
        add_locale_launch_parameters(&mut parameters);
        parameters
            .get("locale-first-weekday")
            .map(|word| String::from_utf8(word.clone()).unwrap())
    };
    assert_eq!(first_weekday(), None, "an untouched profile says nothing");
    for (region, word) in [
        (Region::Germany, "monday"),
        (Region::UnitedKingdom, "monday"),
        (Region::UnitedStates, "sunday"),
    ] {
        locale_request(
            &mut state,
            SETTINGS_APPLICATION_ID,
            Some(Change::Region(Some(region))),
        );
        assert_eq!(first_weekday().as_deref(), Some(word), "{region:?}");
    }
    locale_request(
        &mut state,
        SETTINGS_APPLICATION_ID,
        Some(Change::FirstWeekday(Some(FirstWeekday::Saturday))),
    );
    assert_eq!(
        first_weekday().as_deref(),
        Some("saturday"),
        "the person's own choice goes before the region's"
    );
    locale_request(
        &mut state,
        SETTINGS_APPLICATION_ID,
        Some(Change::Region(None)),
    );
    assert_eq!(
        first_weekday().as_deref(),
        Some("saturday"),
        "and stands without a region"
    );
    assert!(generation_manifest(desktop_policy())
        .applications
        .iter()
        .any(|application| application
            .environment
            .contains_key("SEEDDESK_FIRST_WEEKDAY")));
}
#[test]
fn locale_explicit_english_choice_reaches_new_apps_without_selecting_a_region() {
    use seeddesk_locale::{Change, Language};
    let mut state = ticked_desk_state();
    for language in [Language::German, Language::English] {
        locale_request(
            &mut state,
            SETTINGS_APPLICATION_ID,
            Some(Change::Language(language)),
        );
        let mut parameters = BTreeMap::new();
        add_locale_launch_parameters(&mut parameters);
        assert_eq!(parameters["locale-language"], language.tag().as_bytes());
        assert!(!parameters.contains_key("locale-region"));
        assert!(!parameters.contains_key("locale-formats"));
        let saved = serde_json::to_value(owned_persistent_state(&state)).unwrap();
        let restored: PersistentState = serde_json::from_value(saved).unwrap();
        assert!(restored.locale.language_selected);
        assert_eq!(restored.locale.language, language);
    }
}
#[test]
fn locale_clock_reserves_only_the_widest_formatted_line() {
    use seeddesk_locale::{Change, HourCycle, Preferences, Region};
    use seeddesk_ui::appearance::{self, InterfaceFont, Snapshot, TextSize};
    let _restore = AppearanceGuard::capture().with_cleanup(forget_locale_cache);
    let mut state = ticked_desk_state();
    for face in [InterfaceFont::Sans, InterfaceFont::Serif] {
        for size in [TextSize::STANDARD, TextSize::LARGEST] {
            let mut appearance = Snapshot::default();
            appearance.preferences.interface_font = face;
            appearance.preferences.text_size = size;
            appearance::adopt(appearance);
            for region in [None].into_iter().chain(Region::ALL.map(Some)) {
                for (hour_cycle, seconds, date, weekday) in [
                    (None, true, true, false),
                    (Some(HourCycle::Twelve), true, true, false),
                    (Some(HourCycle::TwentyFour), true, true, false),
                    (None, false, true, true),
                    (None, true, false, true),
                    (None, false, false, false),
                ] {
                    update_persistent_state(&mut state, |p| {
                        p.locale = Preferences {
                            hour_cycle,
                            show_seconds: Some(seconds),
                            show_date: Some(date),
                            show_weekday: Some(weekday),
                            ..Preferences::default()
                        };
                    });
                    locale_request(
                        &mut state,
                        SETTINGS_APPLICATION_ID,
                        Some(Change::Region(region)),
                    );
                    let reserved = locale_clock_width();
                    let mut widest = 0;
                    // A different week from the layout samples covers every
                    // weekday, both day periods, midnight and noon.
                    for day in 23..=29 {
                        for hour in [0, 11, 12, 23] {
                            let time = WallClockTime {
                                year: 2026,
                                month: 11,
                                day,
                                hour,
                                minute: 58,
                                second: 47,
                            };
                            update_generation_state(&mut state, |g| g.clock = Some(time));
                            refresh_locale(&state);
                            assert_eq!(
                                locale_clock_width(),
                                reserved,
                                "ticks must not move targets"
                            );
                            let (time, date) = locale_clock_lines(time);
                            for label in [time, date] {
                                let width = text_width(detail_font(), &label);
                                assert!(width <= reserved, "{region:?}: {label} must fit");
                                widest = widest.max(width);
                            }
                        }
                    }
                    assert_eq!(reserved, widest, "{region:?}: do not reserve unused space");
                }
            }
        }
    }
}

#[test]
fn locale_equally_sized_region_formats_do_not_displace_bar_controls() {
    let mut state = ticked_desk_state();
    fix_keyboard_clock(seeddesk_core::clock::behaviour());
    let before = bar_status(shell_outputs(&state)[0]).clock.unwrap();
    locale_request(
        &mut state,
        SETTINGS_APPLICATION_ID,
        Some(seeddesk_locale::Change::Region(Some(
            seeddesk_locale::Region::Germany,
        ))),
    );
    assert_eq!(bar_status(shell_outputs(&state)[0]).clock.unwrap(), before);
    assert!(locale_bar_wait().is_none());
}

#[test]
fn locale_clock_geometry_stays_fixed_across_ticks_dates_and_output_scales() {
    use seeddesk_locale::{Change, Region};
    let mut state = two_desk_state();
    locale_request(
        &mut state,
        SETTINGS_APPLICATION_ID,
        Some(Change::Region(Some(Region::UnitedStates))),
    );
    let width = locale_clock_width();
    for (year, month, day, hour) in [(2024, 2, 29, 0), (2024, 12, 31, 23), (2025, 1, 1, 12)] {
        state = locale_updated_state(answered_event(
            state,
            DesktopEvent::Clock {
                time: WallClockTime {
                    year,
                    month,
                    day,
                    hour,
                    minute: 59,
                    second: 59,
                },
            },
        ));
        assert_eq!(locale_clock_width(), width);
        for output in shell_outputs(&state) {
            if let Some(clock) = bar_status(output).clock {
                assert!(clock.x >= output.rectangle.x && clock.right() <= output.rectangle.right());
            }
        }
    }
    for output in 0..2 {
        open_time_settings(&mut state, output, false);
        let (_, panel, rows) = time_settings_layout(&state).unwrap();
        let screen = shell_outputs(&state)[output].rectangle;
        assert!(panel.x >= screen.x && panel.right() <= screen.right());
        assert!(panel.y >= screen.y && panel.bottom() <= screen.bottom() - bar_height());
        assert_eq!(rows.len(), time_settings_labels(false).len());
    }
}
#[test]
fn locale_wall_clock_jumps_leave_monotonic_lock_and_power_deadlines_unchanged() {
    let state = automatic_lock_state(30);
    let expected = owned_generation_state(&state).idle_lock;
    let power = owned_persistent_state(&state).power;
    for year in [1970, 2040, 2000, 9999] {
        let next = locale_updated_state(answered_event(
            state.clone(),
            DesktopEvent::Clock {
                time: WallClockTime {
                    year,
                    month: 1,
                    day: 1,
                    hour: 0,
                    minute: 0,
                    second: 0,
                },
            },
        ));
        assert_eq!(owned_generation_state(&next).idle_lock, expected);
        assert_eq!(owned_persistent_state(&next).power, power);
        assert_eq!(next.activity, state.activity);
    }
}

#[test]
fn locale_widening_the_clock_quarantines_the_displaced_bar_controls() {
    let mut state = ticked_desk_state();
    fix_keyboard_clock(seeddesk_core::clock::behaviour());
    let clock = desk_clock_box();
    state.pointer = pt(f64::from(clock.x + 2), f64::from(clock.y + 2));
    locale_request(
        &mut state,
        SETTINGS_APPLICATION_ID,
        Some(seeddesk_locale::Change::Region(Some(
            seeddesk_locale::Region::UnitedStates,
        ))),
    );
    assert!(bar_blocked_at(&state));
    assert!(shell_button_at(&state).is_none());
    assert_eq!(
        handle_pointer_press(&mut state, None, 273, true),
        DesktopAction::None
    );
    assert!(owned_generation_state(&state).time_settings.is_none());
    fix_keyboard_clock(fixed_keyboard_clock() + Duration::from_millis(501));
    assert!(!bar_blocked_at(&state));
    handle_pointer_press(&mut state, None, 273, true);
    assert!(owned_generation_state(&state).time_settings.is_some());
    // Moving back from a regional 12-hour format also displaces controls.
    // Both choices used to share the same oversized reservation.
    let wide = locale_clock_width();
    locale_request(
        &mut state,
        SETTINGS_APPLICATION_ID,
        Some(seeddesk_locale::Change::Region(Some(
            seeddesk_locale::Region::Germany,
        ))),
    );
    assert!(locale_clock_width() < wide);
    assert!(locale_bar_wait().is_some());
}

/// Broker fails a generation outright if it requests a wake sooner than MIN_DESKTOP_WAKE_MICROS.
#[test]
fn a_bar_quarantine_ending_inside_the_wake_floor_is_woken_at_the_floor() {
    let mut state = ticked_desk_state();
    fix_keyboard_clock(seeddesk_core::clock::behaviour());
    locale_request(
        &mut state,
        SETTINGS_APPLICATION_ID,
        Some(seeddesk_locale::Change::Region(Some(
            seeddesk_locale::Region::UnitedStates,
        ))),
    );
    assert!(
        locale_bar_wait().is_some(),
        "widening the clock quarantines the bar"
    );
    let before = state.clone();
    let after = updated_state(answered_event(
        state,
        DesktopEvent::Wake {
            elapsed_micros: 500_000 - 22,
        },
    ));
    assert_eq!(after.wake_after_micros, Some(MIN_DESKTOP_WAKE_MICROS));
    seeddesk_core::desktop_protocol::validate_migration(&before, &after)
        .expect("the broker must accept the wake the bar asks for");
}

#[test]
fn every_wake_request_stays_inside_what_the_broker_honours() {
    let mut state = ticked_desk_state();
    state.wake_after_micros = None;
    request_wake(&mut state, 0);
    assert_eq!(state.wake_after_micros, Some(MIN_DESKTOP_WAKE_MICROS));
    state.wake_after_micros = None;
    request_wake(&mut state, u64::MAX);
    assert_eq!(state.wake_after_micros, Some(MAX_DESKTOP_WAKE_MICROS));
    // Folding keeps the sooner request, and neither can leave the range.
    request_wake(&mut state, 22);
    assert_eq!(state.wake_after_micros, Some(MIN_DESKTOP_WAKE_MICROS));
}

#[test]
fn locale_clock_jumps_preserve_recording_frame_counts_and_identity() {
    let outputs = two_screens();
    let (mut state, action) = recording_state(pt(12.0, 34.0), &outputs);
    let started = expect_start_capture(&action);
    state.captures = vec![seeddesk_core::desktop_protocol::DesktopCapture {
        capture: started.capture,
        width: 1440,
        height: 810,
        frames_per_second: 30,
        source: started.source.identity(),
        cursor_mode: DesktopCaptureCursorMode::Embedded,
        scale_percent: started.scale_percent,
        application_instance: None,
        frames: 210,
    }];
    assert!(matches!(
        recording_readout(&state),
        Some(RecordingReadout::Running { seconds: 7, .. })
    ));
    let captures = state.captures.clone();
    let recording = owned_generation_state(&state).recording;
    for year in [1970, 2099, 2026] {
        let next = locale_updated_state(answered_event(
            state.clone(),
            DesktopEvent::Clock {
                time: WallClockTime {
                    year,
                    month: 12,
                    day: 31,
                    hour: 23,
                    minute: 59,
                    second: 59,
                },
            },
        ));
        assert_eq!(next.captures, captures);
        assert!(matches!(
            recording_readout(&next),
            Some(RecordingReadout::Running { seconds: 7, .. })
        ));
        assert_eq!(owned_generation_state(&next).recording, recording);
    }
}

#[test]
fn locale_pointer_choices_become_the_keyboard_focus() {
    let mut state = ticked_desk_state();
    open_time_settings(&mut state, 0, false);
    let (_, _, rows) = time_settings_layout(&state).unwrap();
    state.pointer = pt(f64::from(rows[2].x + 2), f64::from(rows[2].y + 2));
    handle_pointer_press(&mut state, None, 272, true);
    assert_eq!(
        owned_generation_state(&state)
            .time_settings
            .unwrap()
            .selected,
        2
    );
    let (state, _, _) = display_key(state, 28);
    assert_eq!(
        owned_persistent_state(&state).locale.hour_cycle,
        Some(seeddesk_locale::HourCycle::TwentyFour)
    );
    let (state, _, _) = display_key(state, 1);
    let mut state = open_calendar_panel(state);
    let (_, output) = calendar_output(&state).unwrap();
    let next = calendar_layout(output).unwrap().next;
    state.pointer = pt(f64::from(next.x + 2), f64::from(next.y + 2));
    let calendar = calendar_state(&state).unwrap();
    let first = stepped_month(calendar.year, calendar.month, true).unwrap();
    handle_calendar_press(&mut state);
    assert_eq!(on_view(&state), first);
    assert_eq!(owned_generation_state(&state).calendar_focus, 1);
    let (state, _, _) = display_key(state, 28);
    assert_eq!(
        on_view(&state),
        stepped_month(first.0, first.1, true).unwrap()
    );
}

#[test]
fn published_language_and_region_is_written_only_when_it_changes() {
    use std::os::unix::fs::MetadataExt;
    let directory = tempfile::tempdir().unwrap();
    let path = seeddesk_locale::presentation::published_path(directory.path());
    let german = seeddesk_locale::Preferences {
        language: seeddesk_locale::Language::German,
        ..seeddesk_locale::Preferences::default()
    };
    let body = seeddesk_locale::presentation::published_document(&german);
    locale_settings::write_published_locale(&path, &body).unwrap();
    assert_eq!(
        seeddesk_locale::presentation::decode_preferences(&std::fs::read(&path).unwrap()),
        Some(german.clone()),
        "applications read what was published"
    );
    let written = std::fs::metadata(&path).unwrap().ino();
    locale_settings::write_published_locale(&path, &body).unwrap();
    assert_eq!(
        std::fs::metadata(&path).unwrap().ino(),
        written,
        "the same preferences are not written again"
    );
    let english =
        seeddesk_locale::presentation::published_document(&seeddesk_locale::Preferences::default());
    locale_settings::write_published_locale(&path, &english).unwrap();
    assert_ne!(std::fs::metadata(&path).unwrap().ino(), written);
}

#[test]
fn desktop_catalogs_validate_and_keep_their_english_fallbacks() {
    locale_settings::DESKTOP_MESSAGES.validate().unwrap();
    assert_eq!(
        locale_settings::DESKTOP_MESSAGES
            .text_or_key(seeddesk_locale::Language::German, "missing desktop key"),
        "missing desktop key"
    );
}
