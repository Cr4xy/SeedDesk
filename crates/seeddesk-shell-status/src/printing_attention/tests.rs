use super::*;
use seeddesk_printing::{StateBase, StatePresentation, StateReason};

fn identity(id: u32) -> JobIdentity {
    JobIdentity {
        destination: "Study".into(),
        id,
    }
}
fn job(id: u32, base: StateBase, reason: Option<StateReason>) -> Job {
    Job {
        id,
        destination: "Study".into(),
        name: format!("Document {id}"),
        state: "external diagnostic".into(),
        state_presentation: Some(StatePresentation { base, reason }),
        completed_sheets: None,
        total_sheets: None,
        active: !matches!(
            base,
            StateBase::Completed | StateBase::Cancelled | StateBase::Failed
        ),
    }
}
fn printer(reason: Option<StateReason>) -> Printer {
    Printer {
        name: "Study".into(),
        state_presentation: Some(StatePresentation {
            base: StateBase::Ready,
            reason,
        }),
        ..Printer::default()
    }
}
fn reading(result: Result<Job, Error>, queue: Result<Printer, Error>) -> Observation {
    Observation {
        admissions: Vec::new(),
        jobs: [(identity(42), result)].into(),
        printers: [("Study".into(), queue)].into(),
    }
}
fn queued() -> Job {
    job(42, StateBase::Queued, None)
}
fn body(id: u32) -> Vec<u8> {
    serde_json::to_vec(&serde_json::json!({
        "service":"printing_attention", "version":1, "operation":"register", "destination":"Study", "id":id,
    })).unwrap()
}

#[test]
fn admitted_jobs_use_exact_identity_and_attention_precedes_terminal_retirement() {
    let mut ledger = Ledger::default();
    register(&mut ledger, identity(42)).unwrap();
    assert_eq!(
        registration(&ledger, 101, &body(42), false),
        Some(registration_reply(true))
    );
    assert!(!ledger.is_idle());
    assert!(ledger
        .accept(reading(Ok(queued()), Ok(printer(None))))
        .is_empty());
    let blocked = || reading(Ok(queued()), Ok(printer(Some(StateReason::PaperEmpty))));
    let events = ledger.accept(blocked());
    assert!(
        matches!(events.as_slice(), [Event::Attention(JobAttention { identity: exact, name, state })]
        if exact == &identity(42) && name == "Document 42" && state.reason == Some(StateReason::PaperEmpty))
    );
    assert!(ledger.accept(blocked()).is_empty());
    let failed = job(42, StateBase::Failed, Some(StateReason::Failed));
    assert!(
        matches!(ledger.accept(reading(Ok(failed), Err(Error::Unavailable))).as_slice(),
        [Event::Attention(_), Event::Retired { identity: exact, reason: Retirement::Failed }] if exact == &identity(42))
    );
    assert!(ledger.is_idle());
    assert!(ledger.names.is_empty());
    assert!(ledger.unavailable.is_empty());
}

#[test]
fn outages_duplicates_and_reload_preserve_ownership_and_rearm_after_recovery() {
    let mut ledger = Ledger::default();
    register(&mut ledger, identity(42)).unwrap();
    ledger.accept(reading(
        Ok(queued()),
        Ok(printer(Some(StateReason::Offline))),
    ));
    for _ in 0..3 {
        register(&mut ledger, identity(42)).unwrap();
    }
    assert_eq!(ledger.tracker.pending().count(), 1);
    let outage = || reading(Err(Error::Unavailable), Err(Error::Unavailable));
    assert!(
        matches!(ledger.accept(outage()).as_slice(), [Event::ProviderUnavailable { identity: exact, .. }] if exact == &identity(42))
    );
    assert!(!ledger.is_idle());
    let mut restored: Ledger =
        serde_json::from_slice(&serde_json::to_vec(&ledger).unwrap()).unwrap();
    assert!(restored.accept(outage()).is_empty());
    assert_eq!(restored.known_name(&identity(42)), "Document 42");
    let still_blocked = || reading(Ok(queued()), Ok(printer(Some(StateReason::Offline))));
    assert_eq!(
        restored.accept(still_blocked()),
        [Event::ProviderRecovered {
            identity: identity(42)
        }]
    );
    assert!(restored
        .accept(reading(Ok(queued()), Ok(printer(None))))
        .is_empty());
    assert!(matches!(
        restored.accept(still_blocked()).as_slice(),
        [Event::Attention(_)]
    ));
    assert_eq!(
        restored.accept(reading(Err(Error::Gone), Err(Error::Unavailable))),
        [Event::Retired {
            identity: identity(42),
            reason: Retirement::Gone
        }]
    );
    assert!(restored.is_idle());
}

#[test]
fn terminal_accounting_remains_reachable_during_queue_outages_without_success_attention() {
    for (base, retirement) in [
        (StateBase::Completed, Retirement::Completed),
        (StateBase::Cancelled, Retirement::Cancelled),
    ] {
        let mut ledger = Ledger::default();
        register(&mut ledger, identity(42)).unwrap();
        ledger.accept(reading(Err(Error::Unavailable), Err(Error::Unavailable)));
        assert_eq!(
            ledger.accept(reading(Ok(job(42, base, None)), Err(Error::Unavailable))),
            [Event::Retired {
                identity: identity(42),
                reason: retirement
            }]
        );
        assert!(ledger.is_idle());
    }
    let mut ledger = Ledger::default();
    register(&mut ledger, identity(42)).unwrap();
    assert!(matches!(
        ledger
            .accept(reading(Err(Error::Unauthorized), Ok(printer(None))))
            .as_slice(),
        [Event::ProviderUnavailable {
            error: Error::Unauthorized,
            ..
        }]
    ));
    assert!(
        !ledger.is_idle(),
        "a refusal is never an invented failed job"
    );
}

#[test]
fn registration_refuses_descriptors_versions_paths_and_extra_authority_without_a_workload_cap() {
    let mut ledger = Ledger::default();
    for malformed in [body(0), body(u32::MAX), br#"{"service":"printing_attention","version":2,"operation":"register","destination":"Study","id":42}"#.to_vec(),
        br#"{"service":"printing_attention","version":1,"operation":"register","destination":"../Study","id":42}"#.to_vec(),
        br#"{"service":"printing_attention","version":1,"operation":"register","destination":"Study","id":42,"owner":"someone"}"#.to_vec(),
        br#"{"service":"printing_attention","version":1,"operation":"submit","destination":"Study","id":42}"#.to_vec()] {
        let reply: serde_json::Value = serde_json::from_slice(&registration(&ledger, 101, &malformed, false).unwrap()).unwrap();
        assert_eq!(reply["registered"], false);
        assert!(ledger.is_idle());
    }
    registration(&ledger, 101, &body(42), true);
    assert!(ledger.is_idle());
    for id in 1..=1024 {
        register(&mut ledger, identity(id)).unwrap();
    }
    assert_eq!(ledger.tracker.pending().count(), 1024);
    let restored: Ledger = serde_json::from_slice(&serde_json::to_vec(&ledger).unwrap()).unwrap();
    assert_eq!(restored, ledger);
    assert!(serde_json::from_value::<Ledger>(
        serde_json::json!({"tracker":[[{"destination":"../Study","id":1},null]]})
    )
    .is_err());
}

#[test]
fn scheduler_double_reads_each_relevant_queue_once_and_only_registered_exact_jobs() {
    struct Fake {
        queues: RefCell<Vec<String>>,
        jobs: RefCell<Vec<JobIdentity>>,
    }
    impl Provider for Fake {
        fn printer(&self, destination: &str) -> Result<Printer, Error> {
            self.queues.borrow_mut().push(destination.into());
            Ok(printer(Some(StateReason::PaperJam)))
        }
        fn job(&self, identity: &JobIdentity) -> Result<Job, Error> {
            self.jobs.borrow_mut().push(identity.clone());
            Ok(job(identity.id, StateBase::Queued, None))
        }
    }
    let fake = Fake {
        queues: RefCell::new(Vec::new()),
        jobs: RefCell::new(Vec::new()),
    };
    let mut ledger = Ledger::default();
    for id in [42, 43, 44] {
        register(&mut ledger, identity(id)).unwrap();
    }
    let observation = sample(&fake, ledger.tracker.pending().cloned().collect());
    assert_eq!(*fake.queues.borrow(), ["Study"]);
    assert_eq!(
        *fake.jobs.borrow(),
        [identity(42), identity(43), identity(44)]
    );
    assert_eq!(observation.printers.len(), 1);
    assert_eq!(ledger.accept(observation).len(), 3);
    sample(&fake, Vec::new());
    assert_eq!(
        fake.queues.borrow().len(),
        1,
        "idle never scans queues or history"
    );
}

#[test]
fn one_inflight_batch_coalesces_repeated_polls_and_outages_back_off_without_sleeping() {
    let (orders, requests) = mpsc::sync_channel(1);
    let (send, answers) = mpsc::sync_channel(1);
    let mut monitor = Monitor {
        orders,
        answers,
        in_flight: false,
        admissions: BTreeMap::new(),
        verifying: BTreeSet::new(),
        cursor: None,
        more: false,
        prefer_verification: true,
        next: None,
        backoff: SAMPLE,
    };
    let now = seeddesk_core::clock::behaviour();
    let mut ledger = Ledger::default();
    assert!(monitor.poll(now, &ledger).unwrap().is_none());
    assert!(requests.try_recv().is_err());
    assert_eq!(monitor.wake_after(now, &ledger), None);
    register(&mut ledger, identity(42)).unwrap();
    monitor.poll(now, &ledger).unwrap();
    assert_eq!(
        requests.try_recv().unwrap(),
        Work::Sample(vec![identity(42)])
    );
    register(&mut ledger, identity(43)).unwrap();
    for _ in 0..100 {
        monitor.poll(now + MAX_BACKOFF, &ledger).unwrap();
    }
    assert!(
        requests.try_recv().is_err(),
        "the first batch still owns the worker"
    );
    send.send(reading(Err(Error::Unavailable), Err(Error::Unavailable)))
        .unwrap();
    let observation = monitor.poll(now, &ledger).unwrap().unwrap();
    ledger.accept(observation);
    assert_eq!(monitor.wake_after(now, &ledger), Some(SAMPLE * 2));
    monitor.poll(now + SAMPLE, &ledger).unwrap();
    assert!(requests.try_recv().is_err());
    monitor.poll(now + SAMPLE * 2, &ledger).unwrap();
    assert_eq!(
        requests.try_recv().unwrap(),
        Work::Sample(vec![identity(42), identity(43)])
    );
    // No retired identity is held by the worker after its finite answer.
    let observation = Observation {
        admissions: Vec::new(),
        jobs: [
            (identity(42), Err(Error::Gone)),
            (identity(43), Err(Error::Gone)),
        ]
        .into(),
        printers: BTreeMap::new(),
    };
    send.send(observation).unwrap();
    ledger.accept(monitor.poll(now + SAMPLE * 2, &ledger).unwrap().unwrap());
    assert!(ledger.is_idle());
    monitor.poll(now + MAX_BACKOFF, &ledger).unwrap();
    assert!(requests.try_recv().is_err());
    assert_eq!(monitor.wake_after(now, &ledger), None);
}

#[test]
fn attention_words_are_localized_without_translating_the_scheduler_title() {
    MESSAGES.validate().unwrap();
    use seeddesk_locale::Language::{English, German};
    assert_eq!(display_name("unavailable", 42, German), "unavailable");
    assert_eq!(display_name("", 42, German), "Druckauftrag 42");
    assert_eq!(display_name("", 42, English), "Print job 42");
    let failed = StatePresentation {
        base: StateBase::Failed,
        reason: Some(StateReason::Failed),
    };
    assert!(attention_status(failed, German).starts_with("Fehlgeschlagen."));
    assert!(attention_status(failed, English).starts_with("Failed."));
    assert!(!unavailable_status(English).contains("Failed"));
}

fn validation_monitor() -> (mpsc::Receiver<Work>, mpsc::SyncSender<Observation>) {
    let (orders, requests) = mpsc::sync_channel(1);
    let (results, answers) = mpsc::sync_channel(1);
    let monitor = Monitor {
        orders,
        answers,
        in_flight: false,
        admissions: BTreeMap::new(),
        verifying: BTreeSet::new(),
        cursor: None,
        more: false,
        prefer_verification: true,
        next: None,
        backoff: SAMPLE,
    };
    HOST.with(|host| {
        *host.borrow_mut() = Host {
            enabled: true,
            user: "fixture-account".into(),
            monitor: Some(monitor),
            retry: None,
        }
    });
    (requests, results)
}

fn verified(identity: JobIdentity, result: Result<Job, Error>) -> Admission {
    Admission {
        requests: Vec::new(),
        identity,
        result,
    }
}

#[test]
fn unverified_ids_never_enter_the_ledger_or_leave_recurring_work() {
    let (requests, results) = validation_monitor();
    let mut ledger = Ledger::default();
    let now = seeddesk_core::clock::behaviour();
    for result in [
        Err(Error::Gone),
        Err(Error::Unauthorized),
        Err(Error::Unavailable),
        Ok(job(42, StateBase::Completed, None)),
        Ok(job(43, StateBase::Queued, None)),
    ] {
        assert_eq!(registration(&ledger, 101, &body(42), false), None);
        assert!(ledger.is_idle(), "queued lookup is not admission");
        assert!(poll(now, &ledger).is_none());
        assert_eq!(
            requests.try_recv().unwrap(),
            Work::Verify(vec![identity(42)])
        );
        results
            .send(Observation {
                admissions: vec![verified(identity(42), result)],
                ..Observation::default()
            })
            .unwrap();
        assert_eq!(
            ledger.accept(poll(now, &ledger).unwrap()),
            [Event::Registration {
                request: 101,
                registered: false
            }]
        );
        assert!(ledger.is_idle());
        assert_eq!(wake_after(now, &ledger), None);
        assert!(requests.try_recv().is_err());
    }
    HOST.with(|host| *host.borrow_mut() = Host::default());
}

#[test]
fn concurrent_valid_registrations_queue_and_duplicates_share_lookup_without_losing_tracking() {
    let (requests, results) = validation_monitor();
    let mut ledger = Ledger::default();
    let now = seeddesk_core::clock::behaviour();
    for (request, id) in [(101, 42), (102, 43), (103, 42)] {
        assert_eq!(registration(&ledger, request, &body(id), false), None);
    }
    assert!(poll(now, &ledger).is_none());
    assert_eq!(
        requests.try_recv().unwrap(),
        Work::Verify(vec![identity(42), identity(43)])
    );
    assert_eq!(registration(&ledger, 104, &body(42), false), None);
    request_closed(103);
    results
        .send(Observation {
            admissions: vec![
                verified(identity(42), Ok(queued())),
                verified(identity(43), Ok(job(43, StateBase::Queued, None))),
            ],
            ..Observation::default()
        })
        .unwrap();
    assert_eq!(
        ledger.accept(poll(now, &ledger).unwrap()),
        [
            Event::Registration {
                request: 101,
                registered: true
            },
            Event::Registration {
                request: 104,
                registered: true
            },
            Event::Registration {
                request: 102,
                registered: true
            },
        ]
    );
    assert_eq!(ledger.tracker.pending().count(), 2);
    assert_eq!(
        registration(&ledger, 105, &body(42), false),
        Some(registration_reply(true))
    );
    assert!(requests.try_recv().is_err());
    assert_eq!(registration(&ledger, 106, &body(44), false), None);
    request_closed(106);
    HOST.with(|host| {
        assert!(host
            .borrow()
            .monitor
            .as_ref()
            .unwrap()
            .admissions
            .is_empty())
    });
    // A lost worker answers all queued callers, retaining jobs already admitted.
    for (request, id) in [(107, 45), (108, 46)] {
        assert_eq!(registration(&ledger, request, &body(id), false), None);
    }
    drop(results);
    let events = ledger.accept(poll(now, &ledger).unwrap());
    assert!(events.contains(&Event::Registration {
        request: 107,
        registered: false
    }));
    assert!(events.contains(&Event::Registration {
        request: 108,
        registered: false
    }));
    assert_eq!(ledger.tracker.pending().count(), 2);
    HOST.with(|host| *host.borrow_mut() = Host::default());
}

#[test]
fn polling_pages_all_real_jobs_without_copying_the_full_inventory_or_losing_a_removed_cursor() {
    let (orders, requests) = mpsc::sync_channel(1);
    let (results, answers) = mpsc::sync_channel(1);
    let mut monitor = Monitor {
        orders,
        answers,
        in_flight: false,
        admissions: BTreeMap::new(),
        verifying: BTreeSet::new(),
        cursor: None,
        more: false,
        prefer_verification: true,
        next: None,
        backoff: SAMPLE,
    };
    let mut ledger = Ledger::default();
    for id in 1..=(POLL_BATCH * 3 + 1) as u32 {
        register(&mut ledger, identity(id)).unwrap();
    }
    let now = seeddesk_core::clock::behaviour();
    let mut seen = Vec::new();
    for _ in 0..4 {
        monitor.poll(now, &ledger).unwrap();
        let Work::Sample(batch) = requests.try_recv().unwrap() else {
            panic!("polling batch")
        };
        assert!(batch.len() <= POLL_BATCH);
        seen.extend(batch.iter().map(|identity| identity.id));
        let observation = Observation {
            jobs: batch.into_iter().map(|id| (id, Err(Error::Gone))).collect(),
            ..Observation::default()
        };
        results.send(observation).unwrap();
        ledger.accept(monitor.poll(now, &ledger).unwrap().unwrap());
    }
    assert_eq!(seen, (1..=(POLL_BATCH * 3 + 1) as u32).collect::<Vec<_>>());
    assert!(ledger.is_idle());
    monitor.poll(now, &ledger).unwrap();
    assert_eq!(monitor.wake_after(now, &ledger), None);
}

#[test]
fn ongoing_validation_and_large_status_sweeps_take_turns_without_worker_timing_assumptions() {
    let (orders, requests) = mpsc::sync_channel(1);
    let (results, answers) = mpsc::sync_channel(1);
    let mut monitor = Monitor {
        orders,
        answers,
        in_flight: false,
        admissions: BTreeMap::new(),
        verifying: BTreeSet::new(),
        cursor: None,
        more: false,
        prefer_verification: true,
        next: None,
        backoff: SAMPLE,
    };
    let mut ledger = Ledger::default();
    for id in 1..=(POLL_BATCH * 2) as u32 {
        register(&mut ledger, identity(id)).unwrap();
    }
    let now = seeddesk_core::clock::behaviour();
    for (request, candidate) in [(101, 1001), (102, 1002)] {
        monitor.verify(request, identity(candidate));
        monitor.poll(now, &ledger).unwrap();
        assert_eq!(
            requests.try_recv().unwrap(),
            Work::Verify(vec![identity(candidate)])
        );
        results
            .send(Observation {
                admissions: vec![verified(identity(candidate), Err(Error::Gone))],
                ..Observation::default()
            })
            .unwrap();
        ledger.accept(monitor.poll(now, &ledger).unwrap().unwrap());
        // Another candidate is already waiting when the fast reply returns.
        monitor.verify(request + 100, identity(candidate + 100));
        monitor.poll(now, &ledger).unwrap();
        let Work::Sample(batch) = requests.try_recv().unwrap() else {
            panic!("status read must get its turn")
        };
        assert_eq!(batch.len(), POLL_BATCH);
        monitor.request_closed(request + 100);
        results
            .send(Observation {
                jobs: batch.into_iter().map(|id| (id, Err(Error::Gone))).collect(),
                ..Observation::default()
            })
            .unwrap();
        ledger.accept(monitor.poll(now, &ledger).unwrap().unwrap());
    }
    assert!(ledger.is_idle());
}
