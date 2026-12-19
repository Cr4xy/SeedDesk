use seeddesk_core::application_crash::{ApplicationExitOutcome, ApplicationProcessRole};

fn application_exit_event(serial: u64, build_id: &str, incident_id: &str) -> DesktopEvent {
    DesktopEvent::ApplicationExited {
        application_id: "seedterm".to_owned(),
        application_instance: DesktopApplicationInstance::Launch { serial },
        launch_context: 0,
        outcome: ApplicationExitOutcome::Signal { signal: 11 },
        process_role: ApplicationProcessRole::Window,
        build_id: Some(build_id.to_owned()),
        incident_id: Some(incident_id.to_owned()),
        occurred_unix_ms: 1_790_000_000_123,
        lifetime_millis: 412,
    }
}

#[test]
fn one_failed_application_build_prepares_one_dormant_mutator_investigation() {
    let mut seedterm = catalog_app(SEEDTERM_APPLICATION_ID, 940, 620);
    seedterm.title = "SeedTerm".to_owned();
    let catalog = hold_catalog(vec![seedterm]);
    let mut state = click_focus_state();
    state.repository_catalog_id.clone_from(&catalog.identity);
    let build = "0123456789abcdef0123456789abcdef01234567";
    let incident = "0123456789abcdef0123456789abcdef";
    let (state, action) = pointer_event(state, application_exit_event(1, build, incident));
    let job_view = expect_background_job(&action);
    assert_eq!(job_view.application_id, MUTATOR_APPLICATION_ID);
    assert_eq!(
        job_view.timeout_millis,
        MUTATOR_APPLICATION_CRASH_TIMEOUT_MILLIS
    );
    let request: ApplicationCrashChatRequest = serde_json::from_slice(
        job_view
            .parameters
            .get(MUTATOR_APPLICATION_CRASH_PARAMETER)
            .expect("the helper carries its closed crash request"),
    )
    .unwrap();
    let job = job_view.job;
    assert_eq!(request.incident_id, incident);
    assert_eq!(request.build_id, build);
    assert_eq!(
        owned_generation_state(&state)
            .pending_application_crash_reports
            .len(),
        1
    );

    let (state, repeated) = pointer_event(
        state,
        application_exit_event(2, build, "abcdef0123456789abcdef0123456789"),
    );
    assert_eq!(
        repeated,
        DesktopAction::None,
        "the same application build cannot prepare a crash-report storm"
    );
    let (state, completed) = pointer_event(
        state,
        background_job_ended(job, BackgroundJobOutcome::Completed),
    );
    assert_eq!(completed, DesktopAction::None);
    let generation = owned_generation_state(&state);
    assert!(generation.pending_application_crash_reports.is_empty());
    assert_eq!(generation.reported_application_crashes.len(), 1);
    assert!(generation.notifications.items.iter().any(|record| {
        record.notification.key.instance == incident
            && record.notification.summary == "SeedTerm stopped unexpectedly"
            && record.notification.body.contains("ready in Mutator")
            && record.origin
                == NotificationOrigin::ShellMessage {
                    creation: incident.to_owned(),
                }
    }));

    let (_, after_completion) = pointer_event(
        state,
        application_exit_event(3, build, "fedcba9876543210fedcba9876543210"),
    );
    assert_eq!(after_completion, DesktopAction::None);
}

#[test]
fn normal_application_exit_and_failed_system_program_prepare_no_chat() {
    let state = click_focus_state();
    let normal = DesktopEvent::ApplicationExited {
        application_id: "seedterm".to_owned(),
        application_instance: DesktopApplicationInstance::Launch { serial: 1 },
        launch_context: 0,
        outcome: ApplicationExitOutcome::Success {},
        process_role: ApplicationProcessRole::Window,
        build_id: Some("build-1".to_owned()),
        incident_id: None,
        occurred_unix_ms: 1_790_000_000_123,
        lifetime_millis: 4_000,
    };
    let (state, action) = pointer_event(state, normal);
    assert_eq!(action, DesktopAction::None);
    let failed_system = DesktopEvent::ApplicationExited {
        application_id: "external-tool".to_owned(),
        application_instance: DesktopApplicationInstance::Launch { serial: 2 },
        launch_context: 0,
        outcome: ApplicationExitOutcome::ExitCode { code: 1 },
        process_role: ApplicationProcessRole::Window,
        build_id: None,
        incident_id: None,
        occurred_unix_ms: 1_790_000_001_123,
        lifetime_millis: 2,
    };
    let (_, action) = pointer_event(state, failed_system);
    assert_eq!(action, DesktopAction::None);
}

#[test]
fn a_crash_report_helper_that_runs_out_of_time_is_asked_again_a_bounded_number_of_times() {
    let mut seedterm = catalog_app(SEEDTERM_APPLICATION_ID, 940, 620);
    seedterm.title = "SeedTerm".to_owned();
    let catalog = hold_catalog(vec![seedterm]);
    let mut state = click_focus_state();
    state.repository_catalog_id.clone_from(&catalog.identity);
    let build = "0123456789abcdef0123456789abcdef01234567";
    let incident = "0123456789abcdef0123456789abcdef";
    let (mut state, mut action) = pointer_event(state, application_exit_event(1, build, incident));
    let helper = |action: &DesktopAction| {
        let view = expect_background_job(action);
        assert_eq!(view.application_id, MUTATOR_APPLICATION_ID);
        assert_eq!(
            view.timeout_millis,
            MUTATOR_APPLICATION_CRASH_TIMEOUT_MILLIS
        );
        (
            view.job,
            view.parameters[MUTATOR_APPLICATION_CRASH_PARAMETER].clone(),
        )
    };
    let (first_job, first_request) = helper(&action);
    let mut jobs = vec![first_job];
    // A disk busy with other work held the helper past its minute: the
    // report is asked again, with the very same request, until it is
    // prepared or has been asked as often as it may be.
    for _ in 1..MAX_APPLICATION_CRASH_REPORT_ATTEMPTS {
        let job = *jobs.last().unwrap();
        (state, action) = pointer_event(
            state,
            background_job_ended(job, BackgroundJobOutcome::TimedOut),
        );
        let (retry, request) = helper(&action);
        assert!(!jobs.contains(&retry), "a retry runs as a job of its own");
        assert_eq!(request, first_request);
        jobs.push(retry);
        let generation = owned_generation_state(&state);
        assert_eq!(generation.pending_application_crash_reports.len(), 1);
        assert!(generation.notifications.items.is_empty());
    }
    let (state, exhausted) = pointer_event(
        state,
        background_job_ended(*jobs.last().unwrap(), BackgroundJobOutcome::TimedOut),
    );
    assert_eq!(exhausted, DesktopAction::None);
    let generation = owned_generation_state(&state);
    assert!(generation.pending_application_crash_reports.is_empty());
    assert!(generation.reported_application_crashes.is_empty());
    assert!(generation.notifications.items.iter().any(|record| {
        record.notification.key.instance == incident
            && record.notification.body.contains("could not prepare")
    }));
}

#[test]
fn a_crash_report_helper_that_failed_is_not_asked_again() {
    let state = click_focus_state();
    let build = "0123456789abcdef0123456789abcdef01234567";
    let incident = "0123456789abcdef0123456789abcdef";
    let (state, action) = pointer_event(state, application_exit_event(1, build, incident));
    let job = expect_background_job(&action).job;
    let (state, failed) = pointer_event(
        state,
        background_job_ended(job, BackgroundJobOutcome::Failed),
    );
    assert_eq!(failed, DesktopAction::None);
    assert!(owned_generation_state(&state)
        .pending_application_crash_reports
        .is_empty());
}
