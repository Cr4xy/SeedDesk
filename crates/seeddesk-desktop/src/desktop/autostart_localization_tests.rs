//! Deterministic Startup generation presentation and admission assertions.
use super::*;

const ENTRY_ID: &str = "org.example.Startup.desktop";

fn language(state: &mut DesktopState, language: Language) {
    let mut preferences = owned_persistent_state(state);
    preferences.locale.language = language;
    state.persistent_state = serde_json::to_value(preferences).unwrap().into();
}
fn fixture(extra: &str) -> StartupEntry {
    entries::parse_startup(
        ENTRY_ID, Path::new("/config/{path}/Startup.desktop"),
        &format!("[Desktop Entry]\nType=Application\nName=Already running {{name}}\nDBusActivatable=true\nExec=/missing/{{command}} %% %c %k\nPath=/work/{{directory}}\n{extra}"), &[],
    )
}
fn scan_result(
    rows: Option<Vec<StartupRow>>,
    reports: BTreeMap<String, ObservedStartupReport>,
    error: Option<Text>,
) -> ScanResult {
    ScanResult {
        rows,
        reports,
        error: error.as_ref().map(Text::english),
        error_text: error,
        complete: true,
    }
}
fn state() -> DesktopState {
    let mut state = super::super::tests::desk_state();
    update_generation_state(&mut state, |g| g.autostart.session = "a".repeat(32));
    let entry = fixture("");
    assert!(entry.reason.is_none());
    let evidence = autostart_observation::Observations::default().classify(&entry);
    install_scan(
        &mut state,
        scan_result(
            Some(vec![StartupRow::observed(entry, evidence)]),
            BTreeMap::new(),
            None,
        ),
    );
    state
}
fn service_body(state: &mut DesktopState, request: u64, body: Vec<u8>) -> Vec<u8> {
    let DesktopAction::AnswerDesktopServiceRequest { body, .. } =
        handle_autostart_service(state, request, body, false)
    else {
        panic!("autostart service must answer with a reply body");
    };
    body
}
fn query(state: &mut DesktopState) -> serde_json::Value {
    let body = service_body(
        state,
        77,
        br#"{"service":"autostart","version":3,"operation":"query"}"#.to_vec(),
    );
    serde_json::from_slice(&body).unwrap()
}
fn push_frozen_scan(state: &mut DesktopState) -> (StartupScanRecord, Vec<u8>) {
    let scan = StartupScanRecord {
        reference: StartupScanRef {
            scope: SurfaceIdentity::new(),
            serial: 1,
        },
        kind: StartupScanKind::Catalog,
        page: 0,
        state: StartupScanState::Succeeded,
        view: Some(startup_view(state, 0)),
        error: None,
    };
    let frozen = scan_reply(&scan);
    update_generation_state(state, |g| g.autostart.scans.push_back(scan.clone()));
    (scan, frozen)
}
fn scan_result_body(state: &mut DesktopState, reference: &StartupScanRef) -> Vec<u8> {
    let request = serde_json::to_vec(&serde_json::json!({
        "service": "autostart",
        "version": 2,
        "operation": "scan-result",
        "scan": reference
    }))
    .unwrap();
    service_body(state, 78, request)
}
fn entry_ref(state: &DesktopState) -> StartupEntryRef {
    StartupEntryRef {
        id: ENTRY_ID.into(),
        incarnation: generation_state(state).autostart.entry_identities[ENTRY_ID].incarnation,
    }
}
fn fail_separate_save(state: &mut DesktopState, error: &str) {
    let reference = entry_ref(state);
    let completion = admit_set_at(state, reference, StartupMode::Separate, 0, Ok(10)).unwrap();
    let saved = saving_snapshot(state, completion.reference.request);
    preferences_saved_at(
        state,
        Some(completion.reference.request),
        &saved,
        Some(error),
        Ok(11),
    );
}

#[test]
fn current_startup_view_rerenders_owned_messages_without_changing_schema_or_bytes() {
    let mut state = state();
    update_generation_state(&mut state, |g| {
        g.autostart.notice = Some(
            Text::SaveFailed("External detail {detail}: /tmp/Already running".into()).english(),
        );
        g.autostart.notice_text = Some(Text::SaveFailed(
            "External detail {detail}: /tmp/Already running".into(),
        ));
    });
    language(&mut state, Language::English);
    let generation = state.generation_state.encode();
    let english = query(&mut state);
    assert_eq!(state.generation_state, generation);
    assert!(english["rows"][0]["detail"]
        .as_str()
        .unwrap()
        .starts_with("Some application buses"));
    let (scan, frozen) = push_frozen_scan(&mut state);
    let generation = state.generation_state.encode();
    language(&mut state, Language::German);
    let preferences = state.persistent_state.encode();
    let german = query(&mut state);
    assert_eq!(state.generation_state, generation);
    assert_eq!(state.persistent_state, preferences);
    assert_eq!(scan_result_body(&mut state, &scan.reference), frozen);
    assert!(german["rows"][0]["detail"]
        .as_str()
        .unwrap()
        .starts_with("Einige Anwendungsbusse"));
    assert!(german["notice"]
        .as_str()
        .unwrap()
        .contains("External detail {detail}: /tmp/Already running"));
    for field in [
        "id",
        "name",
        "mode",
        "eligible",
        "command",
        "path",
        "incarnation",
    ] {
        assert_eq!(
            english["rows"][0][field], german["rows"][0][field],
            "{field}"
        );
    }
    assert_eq!(
        english.as_object().unwrap().keys().collect::<Vec<_>>(),
        german.as_object().unwrap().keys().collect::<Vec<_>>()
    );
    assert_eq!(
        german["rows"][0]
            .as_object()
            .unwrap()
            .keys()
            .map(String::as_str)
            .collect::<Vec<_>>(),
        vec![
            "command",
            "detail",
            "eligible",
            "id",
            "incarnation",
            "mode",
            "name",
            "path",
            "status"
        ]
    );
    assert_eq!(german["version"], 3);
    assert_eq!(german["result"], "autostart");
    assert_eq!(german["rows"][0]["mode"], "once");
    language(&mut state, Language::English);
    assert_eq!(query(&mut state), english);
    let mut saved = owned_persistent_state(&state);
    saved
        .autostart
        .insert("org.example.Startup.desktop".into(), StartupMode::Disabled);
    saved.locale.language = Language::German;
    state.persistent_state = serde_json::to_value(saved).unwrap().into();
    assert_eq!(
        query(&mut state)["rows"][0]["status"],
        Text::Disabled.render(Language::German)
    );
}

#[test]
fn startup_language_keeps_launch_admission_ledger_and_machine_report_tokens() {
    for lang in [Language::English, Language::German] {
        let mut state = state();
        language(&mut state, lang);
        assert!(
            matches!(
                start_entry(&mut state, "org.example.Startup.desktop", false),
                DesktopAction::None
            ),
            "unknown evidence must refuse automatic once startup"
        );
        assert!(generation_state(&state).autostart.attempts.is_empty());
        let entry = generation_state(&state).autostart.rows[0].entry.clone();
        let DesktopAction::LaunchApplication {
            parameters,
            activation_source,
            service_context,
            ..
        } = start_entry(&mut state, &entry.id, true)
        else {
            panic!("explicit launch remains admitted");
        };
        assert_eq!(activation_source, LaunchActivationSource::Background);
        assert_eq!(
            service_context["desktop_application"],
            "org.example.Startup"
        );
        let plan: serde_json::Value = serde_json::from_slice(&parameters["plan"]).unwrap();
        assert_eq!(plan["command"], serde_json::json!(entry.command));
        assert_eq!(plan["directory"], serde_json::json!(entry.directory));
        assert_eq!(plan["dbus_name"], "org.example.Startup");
        let attempt = generation_state(&state).autostart.attempts[&entry.id].clone();
        assert_eq!(attempt.command, entry.command);
        assert_eq!(attempt.dbus_name, entry.dbus_name);
        assert!(matches!(
            start_entry(&mut state, &entry.id, false),
            DesktopAction::None
        ));
        for token in [
            "starting",
            "running",
            "success",
            "failed",
            "signal:15",
            "exit:126",
            "arbitrary external report",
        ] {
            let text = report_text(Some(token));
            install_scan(
                &mut state,
                scan_result(
                    None,
                    BTreeMap::from([(
                        entry.id.clone(),
                        ObservedStartupReport {
                            report: attempt
                                .report
                                .clone()
                                .expect("XDG launches retain their report"),
                            status: text.english(),
                            status_text: Some(text.clone()),
                        },
                    )]),
                    None,
                ),
            );
            assert_eq!(query(&mut state)["rows"][0]["status"], text.render(lang));
            assert_eq!(generation_state(&state).autostart.launches, 1);
            assert_eq!(
                generation_state(&state).autostart.attempts[&entry.id],
                attempt
            );
        }
        assert_eq!(
            report_text(Some("signal:15")),
            Text::ReportSignal("15".into())
        );
        assert_eq!(
            report_text(Some("exit:126")),
            Text::ReportExit("126".into())
        );
        // Rescanning evidence does not reset the attempt or its translated status.
        install_scan(
            &mut state,
            scan_result(
                Some(vec![StartupRow::observed(
                    entry.clone(),
                    Evidence::new(Presence::Absent, Text::BusAbsent),
                )]),
                BTreeMap::new(),
                None,
            ),
        );
        assert_eq!(
            query(&mut state)["rows"][0]["status"],
            Text::ReportUnavailable.render(lang)
        );
        assert!(matches!(
            start_entry(&mut state, &entry.id, false),
            DesktopAction::None
        ));
    }
}

#[test]
fn startup_eligibility_and_owned_failures_use_current_language_and_preserve_external_detail() {
    for extra in [
        "Hidden=true\n",
        "OnlyShowIn=GNOME;\n",
        "Path=relative\n",
        "TryExec=/definitely/missing\n",
    ] {
        let entry = if extra.starts_with("Path=") {
            entries::parse_startup("org.example.Startup.desktop", Path::new("/config/Startup.desktop"), "[Desktop Entry]\nType=Application\nName=Name\nDBusActivatable=true\nPath=relative\n", &[])
        } else {
            fixture(extra)
        };
        assert!(entry.reason.is_some(), "{extra}");
        let reason = entry.reason_text.clone().unwrap();
        let mut state = state();
        update_generation_state(&mut state, |g| {
            g.autostart.rows = Rc::new(vec![StartupRow::observed(
                entry,
                Evidence::new(Presence::Unknown, Text::NoIdentity),
            )])
        });
        language(&mut state, Language::German);
        let view = query(&mut state);
        assert_eq!(view["rows"][0]["status"], reason.render(Language::German));
        assert_eq!(view["rows"][0]["eligible"], false);
        let generation = state.generation_state.encode();
        assert!(matches!(
            start_entry(&mut state, "org.example.Startup.desktop", true),
            DesktopAction::None
        ));
        assert_eq!(state.generation_state, generation);
    }
    let mut state = state();
    for lang in [Language::English, Language::German] {
        language(&mut state, lang);
        let body = service_body(&mut state, 1, b"invalid".to_vec());
        let result: serde_json::Value = serde_json::from_slice(&body).unwrap();
        assert_eq!(result["reason"], Text::InvalidRequest.render(lang));
        assert_eq!(result["result"], "unavailable");
    }
    let mut preferences = owned_persistent_state(&state);
    preferences
        .autostart
        .insert(ENTRY_ID.into(), StartupMode::Separate);
    state.persistent_state = serde_json::to_value(preferences).unwrap().into();
    fail_separate_save(&mut state, "external: {detail} /path/Already running");
    for lang in [Language::English, Language::German] {
        language(&mut state, lang);
        let notice = query(&mut state)["notice"].as_str().unwrap().to_owned();
        assert!(notice.contains("external: {detail} /path/Already running"));
        assert_eq!(
            notice,
            Text::SaveFailed("external: {detail} /path/Already running".into()).render(lang)
        );
    }
}
fn saving_snapshot(state: &DesktopState, request: PersistentWriteId) -> serde_json::Value {
    generation_state(state)
        .autostart
        .sets
        .iter()
        .find(|r| r.completion.reference.request == request)
        .unwrap()
        .expected
        .clone()
}

#[test]
fn legacy_startup_state_remains_readable_and_english_looking_external_text_stays_opaque() {
    let mut state = state();
    let mut value = serde_json::to_value(&generation_state(&state).autostart).unwrap();
    let session = value.as_object_mut().unwrap();
    session.remove("notice_text");
    session.remove("preferences_notice_text");
    session["rows"][0]
        .as_object_mut()
        .unwrap()
        .remove("status_text");
    session["rows"][0]["evidence"]
        .as_object_mut()
        .unwrap()
        .remove("detail_text");
    session["rows"][0]["entry"]
        .as_object_mut()
        .unwrap()
        .remove("reason_text");
    session["rows"][0]["status"] = serde_json::json!(Text::LaunchRequested.english());
    session["rows"][0]["evidence"]["detail"] = serde_json::json!(Text::BusUnknown.english());
    session.insert("notice".into(), serde_json::json!(Text::Saving.english()));
    let legacy: StartupSession = serde_json::from_value(value).unwrap();
    update_generation_state(&mut state, |g| g.autostart = legacy);
    language(&mut state, Language::German);
    let view = query(&mut state);
    assert_eq!(view["rows"][0]["status"], Text::LaunchRequested.english());
    assert_eq!(view["rows"][0]["detail"], Text::BusUnknown.english());
    assert_eq!(view["notice"], Text::Saving.english());
}

#[test]
fn startup_catalog_is_complete_and_keeps_template_arguments_opaque() {
    text::CATALOG.validate().unwrap();
    let messages = vec![
        Text::ClockUnreadable,
        Text::ClockRange,
        Text::SaveViewTooLarge,
        Text::SaveUnconfirmed,
        Text::SaveClockRange,
        Text::EntryUnconfirmed,
        Text::DisplayPending,
        Text::TooManyChoices,
        Text::SettingsFull,
        Text::OperationsPending,
        Text::Saving,
        Text::ScanInterrupted,
        Text::Disabled,
        Text::ScanBusy,
        Text::ScanUninitialized,
        Text::ScanLimit,
        Text::PageUnavailable,
        Text::ScanWorkerLost,
        Text::ScanOwnershipLost,
        Text::ScanReplaced,
        Text::ScanRetentionFailed,
        Text::ScanViewTooLarge,
        Text::RuntimeUnavailable,
        Text::HomeUnavailable,
        Text::ReportUnavailable,
        Text::InspectorStartFailed,
        Text::InspectorStopped,
        Text::EquivalentAttempt,
        Text::LaunchLimit,
        Text::LaunchPreparationFailed,
        Text::LaunchRequested,
        Text::InvalidRequest,
        Text::RequestUnsupported,
        Text::ObserveSave,
        Text::NameSave,
        Text::SaveExpired,
        Text::ChooseConfirmed,
        Text::EntryChanged,
        Text::ObserveScan,
        Text::NameScan,
        Text::ScanExpired,
        Text::ChooseMode,
        Text::EntryRemoved,
        Text::EntryIneligible,
        Text::StartEntryChanged,
        Text::StartPageOutdated,
        Text::OperationUnsupported,
        Text::RequestViewTooLarge,
        Text::ReportStarting,
        Text::ReportRunning,
        Text::ReportSuccess,
        Text::ReportFailed,
        Text::TooManyDirectories,
        Text::TooManyFiles,
        Text::DirectoryIncomplete,
        Text::TooManyEntries,
        Text::FileUnreadable,
        Text::InvalidDesktopEntry,
        Text::Hidden,
        Text::InvalidType,
        Text::InvalidAudience,
        Text::ExcludedDesktop,
        Text::MissingName,
        Text::InvalidNameEscaping,
        Text::NameTooLong,
        Text::TryExecUnavailable,
        Text::InvalidDirectory,
        Text::CommandUnavailable,
        Text::InvalidExec,
        Text::BusRunning,
        Text::BusAbsent,
        Text::BusUnknown,
        Text::NoIdentity,
        Text::ExecutableUnreadable,
        Text::ScriptRunning,
        Text::GraphicalRunning,
        Text::BackgroundRunning,
        Text::AttachmentUnknown,
        Text::ProcessUnknown,
        Text::ProcessAbsent,
        Text::CannotReadDirectory("Opaque {detail} /path/Already running".into()),
        Text::PrepareResults("Opaque {detail} /path/Already running".into()),
        Text::SaveFailed("Opaque {detail} /path/Already running".into()),
        Text::ReportSignal("Opaque {detail} /path/Already running".into()),
        Text::ReportExit("Opaque {detail} /path/Already running".into()),
        Text::RecordErrorExcerpt(Box::new(Text::SaveFailed("Opaque {detail}".into()))),
    ];
    for message in messages {
        let english = message.render(Language::English);
        let german = message.render(Language::German);
        assert!(!english.is_empty());
        assert!(!german.is_empty());
        assert_ne!(english, german);
        assert!(english.len() <= 4096 && german.len() <= 4096);
    }
    let detail = "ä".repeat(5000);
    let source = Text::SaveFailed(detail);
    let rendered = text::present(Some(&source), "opaque", Language::German);
    assert!(rendered.ends_with(&"ä".repeat(5000)));
    let source = Text::ReportExit("126".into());
    assert!(source.render(Language::German).contains("126"));
}

#[test]
fn large_startup_details_keep_complete_headings_raw_bytes_and_existing_refusal_bounds() {
    let raw = format!("Already running {{detail}} /raw/{}END", "ä".repeat(2400));
    let path = format!("/configuration/{{path}}/{}END.desktop", "p".repeat(4800));
    assert!(raw.len() > 4096 && path.len() > 4096);
    for lang in [Language::English, Language::German] {
        let mut state = state();
        language(&mut state, lang);
        let (frozen, frozen_bytes) = push_frozen_scan(&mut state);
        // The legacy, untagged save-error producer originally kept all detail.
        let saved = state.persistent_state.encode();
        preferences_saved_at(&mut state, None, &saved, Some(&raw), Ok(10));
        let view = query(&mut state);
        let notice = view["notice"].as_str().unwrap();
        let (heading, detail) = notice.split_once('\n').unwrap();
        assert_eq!(heading, text::CATALOG.static_text(lang, "SaveFailed"));
        assert_eq!(detail.as_bytes(), raw.as_bytes());
        assert!(notice.len() > 4096);
        // An opaque directory path and worker error bypass formatter arg limits.
        for source in [
            Text::CannotReadDirectory(path.clone()),
            Text::PrepareResults(raw.clone()),
        ] {
            let expected_detail = match &source {
                Text::CannotReadDirectory(path) => path,
                Text::PrepareResults(detail) => detail,
                _ => unreachable!(),
            };
            update_generation_state(&mut state, |g| {
                g.autostart.preferences_notice = None;
                g.autostart.preferences_notice_text = None;
            });
            install_scan(
                &mut state,
                scan_result(None, BTreeMap::new(), Some(source.clone())),
            );
            let view = query(&mut state);
            let notice = view["notice"].as_str().unwrap();
            assert_eq!(
                notice.split_once('\n').unwrap().1.as_bytes(),
                expected_detail.as_bytes()
            );
            assert_eq!(notice, source.render(lang));
        }
        // Legacy row detail and status also retain their original full bytes.
        // Only command/path keep the original explicit 512-character excerpts.
        update_generation_state(&mut state, |g| {
            g.autostart.notice = None;
            g.autostart.notice_text = None;
            let row = &mut Rc::make_mut(&mut g.autostart.rows)[0];
            row.status = raw.clone();
            row.status_text = None;
            row.evidence.detail = raw.clone();
            row.evidence.detail_text = None;
            row.entry.path = PathBuf::from(&path);
            row.entry.command = vec![raw.clone()];
        });
        let view = query(&mut state);
        assert_eq!(
            view["rows"][0]["status"].as_str().unwrap().as_bytes(),
            raw.as_bytes()
        );
        assert_eq!(
            view["rows"][0]["detail"].as_str().unwrap().as_bytes(),
            raw.as_bytes()
        );
        assert_eq!(
            view["rows"][0]["path"],
            path.chars().take(512).collect::<String>()
        );
        assert_eq!(
            view["rows"][0]["command"],
            raw.chars().take(512).collect::<String>()
        );
        assert_eq!(
            scan_result_body(&mut state, &frozen.reference),
            frozen_bytes
        );
        let too_large =
            "x".repeat(seeddesk_core::desktop_protocol::MAX_DESKTOP_SERVICE_MESSAGE_BYTES);
        update_generation_state(&mut state, |g| {
            g.autostart.notice = Some(Text::PrepareResults(too_large.clone()).english());
            g.autostart.notice_text = Some(Text::PrepareResults(too_large.clone()));
        });
        let generation = state.generation_state.encode();
        let refused = query(&mut state);
        assert_eq!(refused["result"], "unavailable");
        assert_eq!(refused["reason"], Text::RequestViewTooLarge.render(lang));
        assert_eq!(state.generation_state, generation);
    }
    // Tagged receipt completion already limited its current notice/error to
    // 512 characters before localization. Keep that exact producer limit only.
    for lang in [Language::English, Language::German] {
        let mut state = state();
        language(&mut state, lang);
        fail_separate_save(&mut state, &raw);
        let notice = query(&mut state)["notice"].as_str().unwrap().to_owned();
        assert_eq!(
            notice,
            Text::SaveFailed(raw.clone())
                .render(lang)
                .chars()
                .take(512)
                .collect::<String>()
        );
        assert_eq!(
            notice.split_once('\n').unwrap().0,
            text::CATALOG.static_text(lang, "SaveFailed")
        );
    }
}

#[test]
fn startup_message_sidecars_debit_the_existing_retained_budget_before_save_admission() {
    let mut state = state();
    let startup = generation_state(&state).autostart.clone();
    let mut legacy = startup.clone();
    legacy.notice_text = None;
    legacy.preferences_notice_text = None;
    for row in Rc::make_mut(&mut legacy.rows) {
        row.status_text = None;
        row.evidence.detail_text = None;
        row.entry.reason_text = None;
    }
    let actual_added_json =
        serde_json::to_vec(&startup).unwrap().len() - serde_json::to_vec(&legacy).unwrap().len();
    assert!(actual_added_json > 0);
    assert_eq!(
        startup_records_bytes(&startup).unwrap() - startup_records_bytes(&legacy).unwrap(),
        actual_added_json
    );
    update_generation_state(&mut state, |g| {
        g.autostart.notice = Some("opaque notice".into());
        g.autostart.notice_text =
            Some(Text::PrepareResults("x".repeat(MAX_STARTUP_RETAINED_BYTES)));
    });
    assert!(
        startup_records_bytes(&generation_state(&state).autostart).unwrap()
            > MAX_STARTUP_RETAINED_BYTES
    );
    let before = state.clone();
    let reference = entry_ref(&state);
    assert_eq!(
        admit_set_at(&mut state, reference, StartupMode::Separate, 0, Ok(10)).unwrap_err(),
        Text::OperationsPending
    );
    assert_eq!(state, before);
    assert!(validate_autostart(&generation_state(&state), &persistent_state(&state)).is_err());
}
