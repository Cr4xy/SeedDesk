use super::*;

fn valid_application_crash_key(key: &ApplicationCrashKey) -> bool {
    let valid = |value: &str, maximum: usize| {
        !value.is_empty()
            && value.len() <= maximum
            && value
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_' | b'.'))
    };
    valid(&key.application_id, 64) && valid(&key.build_id, 128)
}

pub(super) fn validate_application_crash_state(generation: &GenerationState) -> Result<()> {
    if generation.reported_application_crashes.len() > MAX_REPORTED_APPLICATION_CRASHES
        || generation.pending_application_crash_reports.len()
            > MAX_PENDING_APPLICATION_CRASH_REPORTS
        || generation
            .reported_application_crashes
            .iter()
            .any(|key| !valid_application_crash_key(key))
        || generation
            .pending_application_crash_reports
            .iter()
            .any(|pending| {
                !valid_application_crash_key(&pending.key)
                    || validate_incident_id(&pending.incident_id).is_err()
                    || pending.attempts > MAX_APPLICATION_CRASH_REPORT_ATTEMPTS
                    || pending.request.as_ref().is_some_and(|request| {
                        request.len() > MAX_APPLICATION_CRASH_HELPER_BYTES
                            || serde_json::from_str::<ApplicationCrashChatRequest>(request)
                                .ok()
                                .and_then(|request| request.validate().ok().map(|()| request))
                                .is_none_or(|request| request.incident_id != pending.incident_id)
                    })
            })
    {
        bail!("application crash-report state is malformed or exceeds its bounds");
    }
    let reported = generation
        .reported_application_crashes
        .iter()
        .collect::<BTreeSet<_>>();
    let pending_keys = generation
        .pending_application_crash_reports
        .iter()
        .map(|pending| &pending.key)
        .collect::<BTreeSet<_>>();
    let pending_jobs = generation
        .pending_application_crash_reports
        .iter()
        .map(|pending| pending.job)
        .collect::<BTreeSet<_>>();
    let pending_incidents = generation
        .pending_application_crash_reports
        .iter()
        .map(|pending| pending.incident_id.as_str())
        .collect::<BTreeSet<_>>();
    if reported.len() != generation.reported_application_crashes.len()
        || pending_keys.len() != generation.pending_application_crash_reports.len()
        || pending_jobs.len() != generation.pending_application_crash_reports.len()
        || pending_incidents.len() != generation.pending_application_crash_reports.len()
        || reported.iter().any(|key| pending_keys.contains(key))
        || generation
            .recording_save
            .iter()
            .any(|save| pending_jobs.contains(&save.job))
    {
        bail!("application crash-report state repeats an application build, incident, or job");
    }
    Ok(())
}

pub(super) fn start_application_crash_report(
    state: &mut DesktopState,
    request: Option<ApplicationCrashChatRequest>,
) -> DesktopAction {
    let Some(request) = request else {
        return DesktopAction::None;
    };
    let incident_id = request.incident_id.clone();
    let key = ApplicationCrashKey {
        application_id: request.application_id.clone(),
        build_id: request.build_id.clone(),
    };
    let Ok(encoded) = request.encode() else {
        return DesktopAction::None;
    };
    let generation = generation_state(state);
    if generation.reported_application_crashes.contains(&key)
        || generation
            .pending_application_crash_reports
            .iter()
            .any(|pending| pending.key == key)
        || generation.pending_application_crash_reports.len()
            >= MAX_PENDING_APPLICATION_CRASH_REPORTS
    {
        return DesktopAction::None;
    }
    let job = next_background_job(state);
    update_generation_state(state, |generation| {
        generation
            .pending_application_crash_reports
            .push(PendingApplicationCrashReport {
                job,
                key,
                incident_id,
                request: Some(encoded.clone()),
                attempts: 1,
            });
    });
    application_crash_helper(job, encoded)
}

fn application_crash_helper(job: u64, encoded: String) -> DesktopAction {
    DesktopAction::StartBackgroundJob {
        job,
        application_id: MUTATOR_APPLICATION_ID.to_owned(),
        parameters: BTreeMap::from([(
            MUTATOR_APPLICATION_CRASH_PARAMETER.to_owned(),
            encoded.into_bytes(),
        )]),
        timeout_millis: MUTATOR_APPLICATION_CRASH_TIMEOUT_MILLIS,
    }
}

fn application_crash_notification(
    state: &mut DesktopState,
    pending: &PendingApplicationCrashReport,
    prepared: bool,
) {
    let application_name = own_application(&pending.key.application_id)
        .map(|application| application.label.to_owned())
        .or_else(|| {
            catalog_applications()
                .iter()
                .find(|application| application.id == pending.key.application_id)
                .map(|application| application.title.clone())
        })
        .unwrap_or_else(|| pending.key.application_id.clone());
    crash_investigation_notification(
        state,
        &pending.incident_id,
        format!("{application_name} stopped unexpectedly"),
        if prepared {
            "A dormant investigation with frozen evidence is ready in Mutator.".to_owned()
        } else {
            "SeedDesk could not prepare an investigation. A later crash of this build will retry."
                .to_owned()
        },
        prepared,
    );
}

/// The shell's answer once a Mutator helper preparing a crash investigation
/// has ended, keyed by the incident so a repeated answer replaces its own.
pub(super) fn crash_investigation_notification(
    state: &mut DesktopState,
    incident_id: &str,
    summary: String,
    body: String,
    prepared: bool,
) {
    let generation = generation_state(state);
    let output = notification_output(state);
    let arrived = generation.clock;
    let popup_suppressed = generation.locked()
        || generation.authentication.is_some()
        || generation.snip.is_some()
        || generation.widget_picker.is_some();
    let center_open = generation.notification_center.is_some();
    let do_not_disturb = persistent_state(state).do_not_disturb;
    let notification = notifications::PublishedNotification {
        key: notifications::NotificationKey {
            instance: incident_id.to_owned(),
            id: 1,
        },
        app_name: "SeedDesk".to_owned(),
        desktop_entry: Some(MUTATOR_APPLICATION_ID.to_owned()),
        summary,
        body,
        urgency: if prepared { 1 } else { 2 },
        icon: None,
        actions: Vec::new(),
    };
    let mut retired = Vec::new();
    update_generation_state(state, |generation| {
        retired.extend(generation.notifications.accept_owned(
            (
                notification,
                NotificationOrigin::ShellMessage {
                    creation: incident_id.to_owned(),
                },
            ),
            output,
            arrived,
            popup_suppressed,
            do_not_disturb,
            center_open,
        ));
    });
    for key in retired {
        notifications::retire(&key);
    }
}

pub(super) fn finish_application_crash_report(
    state: &mut DesktopState,
    job: u64,
    outcome: BackgroundJobOutcome,
) -> DesktopAction {
    let Some(pending) = generation_state(state)
        .pending_application_crash_reports
        .iter()
        .find(|pending| pending.job == job)
        .cloned()
    else {
        return DesktopAction::None;
    };
    if outcome == BackgroundJobOutcome::TimedOut
        && pending.attempts < MAX_APPLICATION_CRASH_REPORT_ATTEMPTS
    {
        if let Some(request) = pending.request.clone() {
            let retry = next_background_job(state);
            update_generation_state(state, |generation| {
                if let Some(report) = generation
                    .pending_application_crash_reports
                    .iter_mut()
                    .find(|candidate| candidate.job == job)
                {
                    report.job = retry;
                    report.attempts = report.attempts.saturating_add(1);
                }
            });
            return application_crash_helper(retry, request);
        }
    }
    let prepared = matches!(outcome, BackgroundJobOutcome::Completed);
    update_generation_state(state, |generation| {
        generation
            .pending_application_crash_reports
            .retain(|candidate| candidate.job != job);
        if prepared
            && !generation
                .reported_application_crashes
                .contains(&pending.key)
        {
            generation
                .reported_application_crashes
                .push(pending.key.clone());
            if generation.reported_application_crashes.len() > MAX_REPORTED_APPLICATION_CRASHES {
                generation.reported_application_crashes.remove(0);
            }
        }
    });
    application_crash_notification(state, &pending, prepared);
    DesktopAction::None
}
