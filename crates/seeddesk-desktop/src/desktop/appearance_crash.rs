//! Initiates a dormant Mutator investigation for a theme abandoned by appearance auto-recovery,
//! requested by the recovery worker (the only component that knows which theme failed) via the
//! bounded crash-report helper.
use super::*;
use seeddesk_ui::appearance::investigation::{AppearanceCrashRequest, MAX_ENCODED_BYTES};

pub(super) fn validate_appearance_crash_state(generation: &GenerationState) -> Result<()> {
    let Some(pending) = generation.pending_appearance_crash_report.as_ref() else {
        return Ok(());
    };
    if pending.attempts > MAX_APPLICATION_CRASH_REPORT_ATTEMPTS
        || pending.job.is_some() != (pending.attempts > 0)
        || pending.request.len() > MAX_ENCODED_BYTES
        || AppearanceCrashRequest::decode(&pending.request).is_err()
        || uuid::Uuid::try_parse(&pending.notification).is_err()
    {
        bail!("appearance crash-report state is malformed or exceeds its bounds");
    }
    if pending.job.is_some_and(|job| {
        generation
            .pending_application_crash_reports
            .iter()
            .any(|report| report.job == job)
            || generation.recording_save.iter().any(|save| save.job == job)
    }) {
        bail!("appearance crash-report state repeats a background job");
    }
    Ok(())
}

/// Called by the restore that recovered from `theme`. The helper itself is
/// started by the first desktop event afterwards, because a restore's answer
/// cannot carry a broker action.
pub(super) fn queue_appearance_crash_report(state: &mut DesktopState, theme: &str) {
    let request = AppearanceCrashRequest {
        theme: theme.to_owned(),
        desktop_build_id: build_id().to_owned(),
        recovered_unix_ms: seeddesk_core::clock::wall_unix_millis(),
    };
    let Ok(request) = request.encode() else {
        return;
    };
    update_generation_state(state, |generation| {
        generation.pending_appearance_crash_report = Some(PendingAppearanceCrashReport {
            job: None,
            request,
            notification: uuid::Uuid::new_v4().simple().to_string(),
            attempts: 0,
        });
    });
}

pub(super) fn start_appearance_crash_report(state: &mut DesktopState) -> DesktopAction {
    let Some(request) = generation_state(state)
        .pending_appearance_crash_report
        .as_ref()
        .filter(|pending| pending.job.is_none())
        .map(|pending| pending.request.clone())
    else {
        return DesktopAction::None;
    };
    let job = next_background_job(state);
    update_generation_state(state, |generation| {
        if let Some(pending) = generation.pending_appearance_crash_report.as_mut() {
            pending.job = Some(job);
            pending.attempts = 1;
        }
    });
    appearance_crash_helper(job, request)
}

fn appearance_crash_helper(job: u64, request: String) -> DesktopAction {
    DesktopAction::StartBackgroundJob {
        job,
        application_id: MUTATOR_APPLICATION_ID.to_owned(),
        parameters: BTreeMap::from([(
            MUTATOR_APPEARANCE_CRASH_PARAMETER.to_owned(),
            request.into_bytes(),
        )]),
        timeout_millis: MUTATOR_APPLICATION_CRASH_TIMEOUT_MILLIS,
    }
}

pub(super) fn finish_appearance_crash_report(
    state: &mut DesktopState,
    job: u64,
    outcome: BackgroundJobOutcome,
) -> DesktopAction {
    let Some(pending) = generation_state(state)
        .pending_appearance_crash_report
        .clone()
        .filter(|pending| pending.job == Some(job))
    else {
        return DesktopAction::None;
    };
    // Retries on `TimedOut` are idempotent: the helper locates the investigation already prepared
    // for this theme and build.
    if outcome == BackgroundJobOutcome::TimedOut
        && pending.attempts < MAX_APPLICATION_CRASH_REPORT_ATTEMPTS
    {
        let retry = next_background_job(state);
        update_generation_state(state, |generation| {
            if let Some(pending) = generation.pending_appearance_crash_report.as_mut() {
                pending.job = Some(retry);
                pending.attempts = pending.attempts.saturating_add(1);
            }
        });
        return appearance_crash_helper(retry, pending.request);
    }
    update_generation_state(state, |generation| {
        generation.pending_appearance_crash_report = None;
    });
    let prepared = matches!(outcome, BackgroundJobOutcome::Completed);
    let (summary, body) = if prepared {
        (
            "Appearance investigation ready",
            "A dormant investigation of the appearance that stopped working is ready in Mutator.",
        )
    } else {
        (
            "Appearance investigation not prepared",
            "SeedDesk could not prepare an investigation of the appearance that stopped working. Its next failure will try again.",
        )
    };
    crash_investigation_notification(
        state,
        &pending.notification,
        summary.to_owned(),
        body.to_owned(),
        prepared,
    );
    DesktopAction::None
}
