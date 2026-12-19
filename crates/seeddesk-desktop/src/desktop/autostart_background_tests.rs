//! Deterministic integration of portal-managed defaults with the login ledger.
use super::*;
use seeddesk_core::background_portal::{BackgroundPermission, BackgroundPreference};

struct Fixture {
    previous_catalog: (String, Rc<Vec<RepositoryApplication>>),
    previous_clock: Option<u64>,
}
impl Fixture {
    fn new() -> Self {
        let app = RepositoryApplication {
            id: "fixture-app".into(),
            repository: None,
            title: "Fixture app".into(),
            description: String::new(),
            keywords: Vec::new(),
            locales: Default::default(),
            artifact: "fixture-app".into(),
            icon_png: Vec::new(),
            width: 640,
            height: 480,
            background: true,
            open_path: true,
            command_argv: true,
            xwayland: false,
            type_ahead: false,
            noninteractive: false,
            unlisted: false,
            open_types: Vec::new(),
            open_extensions: Vec::new(),
            places: Vec::new(),
            capabilities: Default::default(),
        };
        Self {
            previous_catalog: ACTIVE_REPOSITORY_CATALOG
                .with(|active| active.replace(("startup-fixture".into(), Rc::new(vec![app])))),
            previous_clock: TEST_MONOTONIC_MICROS.with(|clock| clock.replace(Some(100))),
        }
    }
}
impl Drop for Fixture {
    fn drop(&mut self) {
        ACTIVE_REPOSITORY_CATALOG.with(|active| active.replace(self.previous_catalog.clone()));
        TEST_MONOTONIC_MICROS.with(|clock| clock.set(self.previous_clock));
    }
}
fn state() -> DesktopState {
    let mut state = super::super::tests::desk_state();
    update_generation_state(&mut state, |g| g.autostart = StartupSession::default());
    update_persistent_state(&mut state, |p| {
        p.autostart.clear();
        p.background_portal.records.clear();
    });
    state
}
fn principal() -> RegisteredPrincipalId {
    RegisteredPrincipalId::new("fixture-app").unwrap()
}
fn managed_key() -> String {
    background_startup_key(&principal())
}
fn set_mode(state: &mut DesktopState, key: impl Into<String>, mode: StartupMode) {
    let key = key.into();
    update_persistent_state(state, |p| {
        p.autostart.insert(key, mode);
    });
}
fn boot_scan(state: &mut DesktopState, rows: Vec<StartupRow>) {
    initialize_startup_session(state);
    install_scan(state, scan(rows, true));
}
fn register_launch(state: &mut DesktopState, action: &mut DesktopAction) {
    tag_application_launches(state, action);
    background_startup_launch_registered(state, action);
}
fn approve(state: &mut DesktopState) -> ManagedStartupEntry {
    let record = ManagedStartupEntry {
        principal: principal(),
        recipe: background_startup::default_recipe_for_request(
            &principal(),
            &catalog_applications(),
            &repository_application_environment(),
            &[],
            false,
        )
        .unwrap(),
        enabled: true,
    };
    update_persistent_state(state, |p| {
        p.background_portal.records = vec![BackgroundPreference {
            principal: principal(),
            permission: BackgroundPermission::Allow,
            startup: Some(record.clone()),
        }];
        p.autostart.insert(managed_key(), StartupMode::Separate);
    });
    record
}
fn scan(rows: Vec<StartupRow>, complete: bool) -> ScanResult {
    ScanResult {
        rows: Some(rows),
        reports: BTreeMap::new(),
        error: None,
        error_text: None,
        complete,
    }
}
fn xdg(id: &str) -> StartupRow {
    StartupRow::observed(
        StartupEntry {
            id: id.into(),
            name: id.into(),
            path: PathBuf::from("/config/autostart").join(id),
            command: vec!["/bin/true".into()],
            dbus_name: None,
            terminal: false,
            directory: None,
            reason: None,
            reason_text: None,
        },
        Evidence::new(Presence::Absent, Text::ProcessUnknown),
    )
}
fn next(state: &mut DesktopState) -> DesktopAction {
    let key = generation_state(state)
        .autostart
        .pending
        .front()
        .cloned()
        .unwrap();
    update_generation_state(state, |g| {
        g.autostart.pending.pop_front();
    });
    start_entry(state, &key, false)
}
fn validate(state: &DesktopState) {
    validate_autostart(&generation_state(state), &persistent_state(state)).unwrap();
}
fn reload(state: &mut DesktopState) {
    let decoded: GenerationState = serde_json::from_value(state.generation_state.encode()).unwrap();
    validate_autostart(&decoded, &persistent_state(state)).unwrap();
    state.generation_state = serde_json::to_value(decoded).unwrap().into();
}

#[test]
fn grant_during_slow_initial_scan_waits_until_next_real_session() {
    let _fixture = Fixture::new();
    let mut state = state();
    initialize_startup_session(&mut state);
    install_scan(&mut state, scan(Vec::new(), false));
    assert!(!generation_state(&state).autostart.scanned);
    let record = approve(&mut state);
    reload(&mut state);
    boot_scan(&mut state, Vec::new());
    assert!(generation_state(&state).autostart.pending.is_empty());
    assert_eq!(
        generation_state(&state).autostart.background_snapshot,
        Some(Vec::new())
    );
    assert!(background_startup_eligible(&state, &record.recipe));
    // A save or repeated complete rescan cannot add it to this session.
    for _ in 0..3 {
        install_scan(&mut state, scan(Vec::new(), true));
        assert!(generation_state(&state).autostart.pending.is_empty());
    }
    assert!(generation_state(&state).autostart.attempts.is_empty());
    validate(&state);
}

#[test]
fn migrated_session_without_snapshot_defers_even_before_first_scan() {
    let _fixture = Fixture::new();
    let mut state = state();
    approve(&mut state);
    update_generation_state(&mut state, |g| g.autostart.session = "a".repeat(32));
    state.generation_state.encode()["autostart"]
        .as_object_mut()
        .unwrap()
        .remove("background_snapshot");
    reload(&mut state);
    boot_scan(&mut state, Vec::new());
    assert!(generation_state(&state).autostart.pending.is_empty());
    assert!(generation_state(&state)
        .autostart
        .background_snapshot
        .is_none());
    // A genuinely new session captures the same durable record and queues it.
    update_generation_state(&mut state, |g| g.autostart = StartupSession::default());
    boot_scan(&mut state, Vec::new());
    assert_eq!(
        generation_state(&state).autostart.pending,
        VecDeque::from([managed_key()])
    );
    validate(&state);
    // Recovery has lost the real session's launch ledger. Even a persisted
    // managed recipe must wait for another login instead of starting twice.
    state.generation_state = PrivateState::default();
    let previous = APPEARANCE_RECOVERY.with(|recovering| recovering.replace(true));
    initialize_autostart_scans_on_restore(&mut state);
    APPEARANCE_RECOVERY.with(|recovering| recovering.set(previous));
    assert!(generation_state(&state).autostart.automatic_suppressed);
    install_scan(&mut state, scan(Vec::new(), true));
    assert!(generation_state(&state).autostart.pending.is_empty());
    // A carried or delayed queue item cannot bypass the same recovery fence.
    update_generation_state(&mut state, |g| {
        g.autostart.pending.push_back(managed_key());
    });
    assert_eq!(next(&mut state), DesktopAction::None);
    assert_eq!(generation_state(&state).autostart.launches, 0);
    assert!(generation_state(&state).autostart.attempts.is_empty());
    validate(&state);
}

#[test]
fn rescans_and_accepted_or_rejected_reload_keep_one_managed_attempt() {
    let _fixture = Fixture::new();
    let mut state = state();
    let record = approve(&mut state);
    boot_scan(&mut state, Vec::new());
    let before_candidate = state.generation_state.encode();
    let mut candidate = state.clone();
    let mut candidate_action = next(&mut candidate);
    register_launch(&mut candidate, &mut candidate_action);
    // Rejection discards the candidate ledger and action together.
    assert_eq!(state.generation_state, before_candidate);
    assert!(generation_state(&state).autostart.attempts.is_empty());
    let mut action = next(&mut state);
    register_launch(&mut state, &mut action);
    let attempted = generation_state(&state).autostart.attempts.clone();
    for _ in 0..3 {
        reload(&mut state);
        boot_scan(&mut state, Vec::new());
        assert!(generation_state(&state).autostart.pending.is_empty());
        assert_eq!(generation_state(&state).autostart.attempts, attempted);
        assert!(matches!(
            start_entry(&mut state, &managed_key(), false),
            DesktopAction::None
        ));
    }
    assert_eq!(generation_state(&state).autostart.launches, 1);
    assert!(background_startup_eligible(&state, &record.recipe));
    validate(&state);
}

#[test]
fn disabled_and_nominal_hidden_or_ineligible_xdg_entries_veto_managed_start() {
    let _fixture = Fixture::new();
    for veto in 0..5 {
        let mut state = state();
        let record = approve(&mut state);
        initialize_startup_session(&mut state);
        let mut rows = Vec::new();
        if veto == 0 {
            set_mode(&mut state, managed_key(), StartupMode::Disabled);
        } else {
            let mut row = xdg("fixture-app.desktop");
            if veto == 1 {
                row.entry.command.clear();
                row.entry.reason = Some("Hidden by a local override".into());
            } else if veto == 2 {
                row.entry.reason = Some("Not eligible in this session".into());
            } else if veto == 3 {
                set_mode(&mut state, row.entry.id.clone(), StartupMode::Disabled);
            }
            rows.push(row);
        }
        install_scan(&mut state, scan(rows, true));
        assert!(!background_startup_eligible(&state, &record.recipe));
        assert!(!generation_state(&state)
            .autostart
            .pending
            .contains(&managed_key()));
        assert!(matches!(
            start_entry(&mut state, &managed_key(), false),
            DesktopAction::None
        ));
        assert_eq!(generation_state(&state).autostart.launches, 0);
        validate(&state);
    }
}

#[test]
fn queued_start_rechecks_durable_disable_recipe_and_xdg_veto() {
    let _fixture = Fixture::new();
    for change in 0..4 {
        let mut state = state();
        approve(&mut state);
        boot_scan(&mut state, Vec::new());
        assert_eq!(generation_state(&state).autostart.pending.len(), 1);
        match change {
            0 => set_mode(&mut state, managed_key(), StartupMode::Disabled),
            1 => update_persistent_state(&mut state, |p| {
                p.background_portal.records[0]
                    .startup
                    .as_mut()
                    .unwrap()
                    .enabled = false;
            }),
            2 => update_persistent_state(&mut state, |p| {
                p.background_portal.records[0]
                    .startup
                    .as_mut()
                    .unwrap()
                    .recipe
                    .recipe_digest = "a".repeat(64);
            }),
            _ => {
                let mut hidden = xdg("fixture-app.desktop");
                hidden.entry.reason = Some("Hidden override".into());
                install_scan(&mut state, scan(vec![hidden], true));
            }
        }
        assert!(matches!(next(&mut state), DesktopAction::None));
        assert_eq!(generation_state(&state).autostart.launches, 0);
        assert!(generation_state(&state).autostart.attempts.is_empty());
        validate(&state);
    }
}

#[test]
fn unknown_default_requires_explicit_separate_saved_before_session() {
    let _fixture = Fixture::new();
    for mode in [None, Some(StartupMode::Once), Some(StartupMode::Separate)] {
        let mut state = state();
        let record = approve(&mut state);
        update_persistent_state(&mut state, |p| {
            p.autostart.remove(&managed_key());
            if let Some(mode) = mode {
                p.autostart.insert(managed_key(), mode);
            }
        });
        boot_scan(&mut state, Vec::new());
        assert_eq!(
            background_startup_eligible(&state, &record.recipe),
            mode == Some(StartupMode::Separate)
        );
        assert_eq!(
            generation_state(&state).autostart.pending.len(),
            usize::from(mode == Some(StartupMode::Separate))
        );
        if mode != Some(StartupMode::Separate) {
            set_mode(&mut state, managed_key(), StartupMode::Separate);
            install_scan(&mut state, scan(Vec::new(), true));
            assert!(generation_state(&state).autostart.pending.is_empty());
        }
        validate(&state);
    }
}

#[test]
fn managed_and_xdg_launches_share_attempt_ledger_counter_and_limit() {
    let _fixture = Fixture::new();
    let mut state = state();
    approve(&mut state);
    boot_scan(&mut state, vec![xdg("ordinary.desktop")]);
    assert_eq!(
        generation_state(&state).autostart.pending,
        VecDeque::from(["ordinary.desktop".into(), managed_key()])
    );
    assert!(matches!(
        next(&mut state),
        DesktopAction::LaunchApplication { .. }
    ));
    assert!(matches!(
        next(&mut state),
        DesktopAction::LaunchApplication { .. }
    ));
    let startup = &generation_state(&state).autostart;
    assert_eq!(startup.launches, 2);
    assert_eq!(startup.attempts.len(), 2);
    assert!(startup.attempts["ordinary.desktop"].report.is_some());
    assert!(startup.attempts[&managed_key()].report.is_none());
    validate(&state);
    update_generation_state(&mut state, |g| {
        g.autostart = StartupSession::default();
        g.autostart.launches = 1024;
    });
    boot_scan(&mut state, vec![xdg("ordinary.desktop")]);
    assert!(matches!(next(&mut state), DesktopAction::None));
    assert!(matches!(next(&mut state), DesktopAction::None));
    assert_eq!(generation_state(&state).autostart.launches, 1024);
    assert!(generation_state(&state).autostart.attempts.is_empty());
    validate(&state);
}

#[test]
fn direct_registered_start_retains_requested_status_until_exact_broker_failure() {
    let _fixture = Fixture::new();
    let mut state = state();
    let record = approve(&mut state);
    boot_scan(&mut state, Vec::new());
    let mut action = next(&mut state);
    let DesktopAction::LaunchApplication {
        application_id,
        parameters,
        activation_source,
        activation_target,
        ..
    } = &action
    else {
        panic!("registered default launch")
    };
    assert_eq!(application_id, principal().as_str());
    assert!(parameters.is_empty());
    assert_eq!(*activation_source, LaunchActivationSource::Background);
    assert_eq!(
        *activation_target,
        LaunchActivationTarget::RegisteredApplication
    );
    assert_eq!(
        background_startup_status(&state, &principal()),
        Some(ManagedStartupStatus::Requested)
    );
    let mut foreign = action.clone();
    if let DesktopAction::LaunchApplication { application_id, .. } = &mut foreign {
        *application_id = "other-app".into();
    }
    register_launch(&mut state, &mut foreign);
    assert!(generation_state(&state).autostart.attempts[&managed_key()]
        .managed
        .as_ref()
        .unwrap()
        .context
        .is_none());
    register_launch(&mut state, &mut action);
    let context = match action {
        DesktopAction::LaunchApplication { launch_context, .. } => launch_context,
        _ => unreachable!(),
    };
    assert_ne!(context, 0);
    reload(&mut state);
    install_scan(&mut state, scan(Vec::new(), true));
    background_startup_launch_failed(&mut state, context + 1, ApplicationLaunchFailureKind::Busy);
    background_startup_launch_failed(&mut state, 0, ApplicationLaunchFailureKind::Busy);
    assert_eq!(
        background_startup_status(&state, &principal()),
        Some(ManagedStartupStatus::Requested)
    );
    background_startup_launch_failed(
        &mut state,
        context,
        ApplicationLaunchFailureKind::StartFailed,
    );
    background_startup_launch_failed(&mut state, context, ApplicationLaunchFailureKind::Busy);
    assert_eq!(
        background_startup_status(&state, &principal()),
        Some(ManagedStartupStatus::Failed(
            ApplicationLaunchFailureKind::StartFailed
        ))
    );
    assert!(generation_state(&state).autostart.attempts[&managed_key()]
        .report
        .is_none());
    assert!(background_startup_eligible(&state, &record.recipe));
    assert!(matches!(
        start_entry(&mut state, &managed_key(), true),
        DesktopAction::None
    ));
    validate(&state);
}
