use seeddesk_ui::appearance::investigation::AppearanceCrashRequest;

/// The restore a recovery worker answers after it replaced `theme` with
/// Original, as `recover_appearance` leaves this process before it.
fn recovering_restore(theme: Option<&str>) -> DesktopState {
    let mut state = click_focus_state();
    // A failed worker takes its private state with it.
    state.generation_state = PrivateState::default();
    let previous = APPEARANCE_RECOVERY.with(|recovering| recovering.replace(true));
    ABANDONED_THEME.with(|abandoned| abandoned.replace(theme.map(str::to_owned)));
    let response = restore(state);
    APPEARANCE_RECOVERY.with(|recovering| recovering.set(previous));
    ABANDONED_THEME.with(|abandoned| abandoned.replace(None));
    expect_restored(response)
}

fn appearance_crash_helper(action: &DesktopAction) -> (u64, AppearanceCrashRequest) {
    let DesktopAction::StartBackgroundJob {
        job,
        application_id,
        parameters,
        timeout_millis,
    } = action
    else {
        panic!("expected the Mutator appearance crash helper, found {action:?}");
    };
    assert_eq!(application_id, MUTATOR_APPLICATION_ID);
    assert_eq!(*timeout_millis, MUTATOR_APPLICATION_CRASH_TIMEOUT_MILLIS);
    assert_eq!(parameters.len(), 1);
    let request = AppearanceCrashRequest::decode(
        std::str::from_utf8(&parameters[MUTATOR_APPEARANCE_CRASH_PARAMETER]).unwrap(),
    )
    .expect("the helper carries its closed appearance request");
    (*job, request)
}

#[test]
fn an_abandoned_appearance_prepares_one_dormant_mutator_investigation() {
    let state = recovering_restore(Some("conversation-pit"));
    let generation = owned_generation_state(&state);
    assert!(generation
        .notifications
        .items
        .iter()
        .any(|record| { record.notification.summary == "Original appearance restored" }));
    assert!(generation.pending_appearance_crash_report.is_some());

    // A restore's answer cannot carry the helper; the broker's first event
    // after the recovery does.
    let (state, action) = pointer_event(state, DesktopEvent::StateChanged);
    let (job, request) = appearance_crash_helper(&action);
    assert_eq!(request.theme, "conversation-pit");
    assert_eq!(request.desktop_build_id, build_id());
    let (state, later) = pointer_event(state, DesktopEvent::StateChanged);
    assert_eq!(later, DesktopAction::None, "one recovery starts one helper");

    let (state, completed) = pointer_event(
        state,
        background_job_ended(job, BackgroundJobOutcome::Completed),
    );
    assert_eq!(completed, DesktopAction::None);
    let generation = owned_generation_state(&state);
    assert!(generation.pending_appearance_crash_report.is_none());
    assert!(generation.notifications.items.iter().any(|record| {
        record.notification.summary == "Appearance investigation ready"
            && record.notification.body.contains("ready in Mutator")
            && record.notification.desktop_entry.as_deref() == Some(MUTATOR_APPLICATION_ID)
    }));
}

#[test]
fn a_recovery_that_abandoned_no_theme_or_an_ordinary_restore_prepares_nothing() {
    assert_recover_appearance_allows_original_without_rewriting_saved_preferences();
    let state = recovering_restore(None);
    let generation = owned_generation_state(&state);
    assert!(generation
        .notifications
        .items
        .iter()
        .any(|record| record.notification.summary == "Desktop controls restarted"));
    assert!(!generation
        .notifications
        .items
        .iter()
        .any(|record| record.notification.summary == "Original appearance restored"));
    assert!(generation.pending_appearance_crash_report.is_none());
    let (_, action) = pointer_event(state, DesktopEvent::StateChanged);
    assert_eq!(action, DesktopAction::None);

    let state = restore_state(click_focus_state());
    assert!(owned_generation_state(&state)
        .pending_appearance_crash_report
        .is_none());
}

fn assert_recover_appearance_allows_original_without_rewriting_saved_preferences() {
    use seeddesk_ui::appearance::{Preferences, Store, TextSize};

    let fixture = tempfile::tempdir().unwrap();
    let store = Store::new(fixture.path().join("appearance"));
    ABANDONED_THEME.with(|theme| theme.replace(Some("stale-theme".to_owned())));
    recover_appearance_in(&store).expect("default Original profile must allow recovery");
    assert_eq!(ABANDONED_THEME.with(RefCell::take), None);
    assert_eq!(
        store.load().unwrap().revision,
        0,
        "recovering an unsaved Original profile must not write preferences"
    );

    let custom_original = Preferences {
        text_size: TextSize::from_percent(125),
        ..Preferences::default()
    };
    let saved = store.commit(0, custom_original.clone()).unwrap();
    recover_appearance_in(&store).expect("saved Original profile must allow recovery");
    assert_eq!(ABANDONED_THEME.with(RefCell::take), None);
    let after_original = store.load().unwrap();
    assert_eq!(
        after_original, saved,
        "recovering Original must preserve saved preferences and revision untouched"
    );

    let mut non_original = custom_original.clone();
    non_original.theme = seeddesk_ui::appearance::theme::ThemeName::new("paper").unwrap();
    let saved_theme = store.commit(saved.revision, non_original).unwrap();
    recover_appearance_in(&store).expect("non-Original profile must recover back to Original");
    assert_eq!(
        ABANDONED_THEME.with(RefCell::take).as_deref(),
        Some("paper")
    );
    let recovered = store.load().unwrap();
    assert_eq!(recovered.revision, saved_theme.revision + 1);
    assert_eq!(recovered.preferences, custom_original);
}

#[test]
fn an_appearance_crash_helper_that_runs_out_of_time_is_asked_again_a_bounded_number_of_times() {
    let state = recovering_restore(Some("paper"));
    let (mut state, mut action) = pointer_event(state, DesktopEvent::StateChanged);
    let (first_job, first_request) = appearance_crash_helper(&action);
    let mut jobs = vec![first_job];
    for _ in 1..MAX_APPLICATION_CRASH_REPORT_ATTEMPTS {
        (state, action) = pointer_event(
            state,
            background_job_ended(*jobs.last().unwrap(), BackgroundJobOutcome::TimedOut),
        );
        let (retry, request) = appearance_crash_helper(&action);
        assert!(!jobs.contains(&retry), "a retry runs as a job of its own");
        assert_eq!(request, first_request);
        jobs.push(retry);
    }
    let (state, exhausted) = pointer_event(
        state,
        background_job_ended(*jobs.last().unwrap(), BackgroundJobOutcome::TimedOut),
    );
    assert_eq!(exhausted, DesktopAction::None);
    let generation = owned_generation_state(&state);
    assert!(generation.pending_appearance_crash_report.is_none());
    assert!(generation.notifications.items.iter().any(|record| {
        record.notification.summary == "Appearance investigation not prepared"
            && record.notification.urgency == 2
    }));
}
