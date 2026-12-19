use super::*;

#[test]
fn numeric_ipp_states_retain_typed_meaning_and_fixed_diagnostic_text() {
    for (number, base, label) in [
        (3, StateBase::Queued, "Queued"),
        (4, StateBase::Held, "Held"),
        (5, StateBase::Printing, "Printing"),
        (6, StateBase::Stopped, "Stopped"),
        (7, StateBase::Cancelled, "Cancelled"),
        (8, StateBase::Failed, "Failed"),
        (9, StateBase::Completed, "Completed"),
    ] {
        let shown = StatePresentation::from_ipp(number, &[], true);
        assert_eq!(shown.base, base);
        assert!(state_text(number, &[], true).starts_with(label));
    }
    assert_eq!(
        StatePresentation::from_ipp(3, &[], false).base,
        StateBase::Ready
    );
    assert_eq!(
        StatePresentation::from_ipp(0, &[], false).base,
        StateBase::Unavailable
    );
    assert_eq!(state_text(3, &[], false), "Ready");
    assert_eq!(
        state_text(3, &["media-empty-error".into()], false),
        "Ready. Load paper in the printer."
    );
}

#[test]
fn owned_ipp_reasons_keep_existing_precedence_and_unknown_reasons_opaque() {
    assert_eq!(
        StatePresentation::from_ipp(
            5,
            &["media-empty-error".into(), "offline-error".into()],
            false
        )
        .reason,
        Some(StateReason::Offline)
    );
    assert_eq!(
        StatePresentation::from_ipp(3, &["unrecognized-vendor-phrase".into()], false).reason,
        None
    );
    assert_eq!(
        StatePresentation::from_ipp(6, &[], true).reason,
        Some(StateReason::Resume)
    );
    assert_eq!(
        StatePresentation::from_ipp(8, &[], true).reason,
        Some(StateReason::Failed)
    );
}

#[test]
fn attention_keeps_exact_jobs_through_outages_and_retires_only_observed_terminals() {
    let identity = JobIdentity {
        destination: "Office".into(),
        id: 129,
    };
    let mut tracker = AttentionTracker::default();
    tracker.track(identity.clone()).unwrap();
    let job = |base, reason, active| Job {
        id: 129,
        destination: "Office".into(),
        name: "Budget".into(),
        state: "fixture".into(),
        state_presentation: Some(StatePresentation { base, reason }),
        completed_sheets: None,
        total_sheets: None,
        active,
    };
    assert_eq!(
        tracker.observe(&identity, Err(Error::Unavailable)),
        Err(Error::Unavailable)
    );
    assert_eq!(tracker.pending().count(), 1);
    let blocked = job(StateBase::Queued, Some(StateReason::PaperEmpty), true);
    let event = tracker
        .observe(&identity, Ok(blocked.clone()))
        .unwrap()
        .attention
        .unwrap();
    assert_eq!(event.identity, identity);
    assert_eq!(event.name, "Budget");
    assert!(tracker
        .observe(&identity, Ok(blocked.clone()))
        .unwrap()
        .attention
        .is_none());
    tracker
        .observe(&identity, Ok(job(StateBase::Queued, None, true)))
        .unwrap();
    assert!(tracker
        .observe(&identity, Ok(blocked))
        .unwrap()
        .attention
        .is_some());
    let failed = tracker
        .observe(
            &identity,
            Ok(job(StateBase::Failed, Some(StateReason::Failed), false)),
        )
        .unwrap();
    assert!(failed.attention.is_some());
    assert_eq!(failed.retired, Some(Retirement::Failed));
    assert!(tracker.is_idle());
    tracker.track(identity.clone()).unwrap();
    assert_eq!(
        tracker
            .observe(&identity, Err(Error::Gone))
            .unwrap()
            .retired,
        Some(Retirement::Gone)
    );
    assert!(tracker.is_idle());
    for (base, retired) in [
        (StateBase::Completed, Retirement::Completed),
        (StateBase::Cancelled, Retirement::Cancelled),
    ] {
        tracker.track(identity.clone()).unwrap();
        let result = tracker
            .observe(&identity, Ok(job(base, None, false)))
            .unwrap();
        assert!(result.attention.is_none());
        assert_eq!(result.retired, Some(retired));
    }
    tracker.track(identity.clone()).unwrap();
    let mut wrong = job(StateBase::Failed, None, false);
    wrong.id = 130;
    assert_eq!(tracker.observe(&identity, Ok(wrong)), Err(Error::Invalid));
    assert!(!tracker.is_idle());
    let mut printer = Printer {
        name: "Office".into(),
        ..Printer::default()
    };
    printer.state_presentation = Some(StatePresentation {
        base: StateBase::QueueStopped,
        reason: Some(StateReason::Offline),
    });
    let update = tracker
        .observe_with_printer(
            &identity,
            Ok(job(StateBase::Queued, None, true)),
            Some(&printer),
        )
        .unwrap();
    assert_eq!(
        update.attention.unwrap().state.reason,
        Some(StateReason::Offline)
    );
}

#[test]
fn current_attention_admission_excludes_history_and_batches_resume_after_a_retired_cursor() {
    let mut tracker = AttentionTracker::default();
    let mut job = Job {
        id: 42,
        destination: "Study".into(),
        name: "Document".into(),
        state: "fixture".into(),
        state_presentation: Some(StatePresentation {
            base: StateBase::Completed,
            reason: None,
        }),
        completed_sheets: None,
        total_sheets: None,
        active: false,
    };
    assert_eq!(tracker.track_current(&job), Err(Error::Gone));
    assert!(tracker.is_idle());
    job.active = true;
    assert_eq!(tracker.track_current(&job), Err(Error::Gone));
    job.state_presentation.as_mut().unwrap().base = StateBase::Queued;
    for id in [42, 43, 44] {
        job.id = id;
        tracker.track_current(&job).unwrap();
    }
    tracker.track_current(&job).unwrap();
    assert_eq!(tracker.pending().count(), 3);
    let cursor = tracker.pending_after(None).next().unwrap().clone();
    tracker.observe(&cursor, Err(Error::Gone)).unwrap();
    assert_eq!(
        tracker
            .pending_after(Some(&cursor))
            .map(|id| id.id)
            .collect::<Vec<_>>(),
        [43, 44]
    );
}
