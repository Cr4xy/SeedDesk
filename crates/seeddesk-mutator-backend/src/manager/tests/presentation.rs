use super::*;
use seeddesk_core::journal_writers::SeedDeskJournalWriters;
use seeddesk_workflow::{live_gate, sdscheduler_ipc::OverallStatus};

#[test]
fn a_stopped_validation_event_names_the_new_attempt_without_discarding_proofs() {
    let event = ManagerEventKind::ValidationCancelled {
        oid: "0123456789abcdef0123456789abcdef01234567".to_owned(),
        attempt: 3,
        output_path: PathBuf::from("retained-output.log"),
    };
    assert_eq!(
        manager_event_summary(&event),
        "Validation of 0123456789 (attempt 3) was stopped; a new attempt checks it again"
    );
}

#[test]
fn a_raw_journal_window_can_be_hung_from_an_instant_that_has_passed() {
    seeddesk_test_seal::seal_test!();
    let temporary = tempfile::tempdir().unwrap();
    let clock = seeddesk_core::clock::harness::HarnessClock::install(temporary.path());
    let frozen_now_ms = 1_780_000_000_000_u64;
    clock.advance(std::time::Duration::from_millis(
        frozen_now_ms - now_unix_ms(),
    ));
    let now_seconds = frozen_now_ms / 1000;
    assert_eq!(
        parse_diagnostic_window_end(&[], frozen_now_ms).unwrap(),
        DiagnosticWindowEnd::Now {}
    );
    assert_eq!(
        parse_diagnostic_window_end(&["--ending-seconds-ago=600".to_owned()], frozen_now_ms)
            .unwrap(),
        DiagnosticWindowEnd::At {
            unix_seconds: now_seconds - 600
        }
    );

    assert!(parse_diagnostic_window_end(&["--ending=600".to_owned()], frozen_now_ms).is_err());
    assert!(
        parse_diagnostic_window_end(&["--ending-seconds-ago=0".to_owned()], frozen_now_ms).is_err()
    );
    assert!(parse_diagnostic_window_end(
        &[
            "--ending-seconds-ago=600".to_owned(),
            "--ending-seconds-ago=60".to_owned()
        ],
        frozen_now_ms
    )
    .is_err());

    let ended = |unix_seconds| DiagnosticWindowEnd::At { unix_seconds };
    assert!(validate_diagnostic_window_end(120, ended(now_seconds), frozen_now_ms).is_ok());
    assert!(validate_diagnostic_window_end(120, ended(now_seconds + 1), frozen_now_ms).is_err());
    assert!(validate_diagnostic_window_end(120, ended(60), frozen_now_ms).is_err());
    assert!(validate_diagnostic_window_end(
        120,
        ended(now_seconds - DIAGNOSTIC_RAW_MAX_WINDOW_AGE_SECONDS),
        frozen_now_ms
    )
    .is_ok());
    assert!(validate_diagnostic_window_end(
        120,
        ended(now_seconds - DIAGNOSTIC_RAW_MAX_WINDOW_AGE_SECONDS - 1),
        frozen_now_ms
    )
    .is_err());
    assert!(parse_diagnostic_client_arguments(&[
        "journal".to_owned(),
        "901".to_owned(),
        "4096".to_owned(),
        "too broad, even ten minutes back".to_owned(),
        "--ending-seconds-ago=600".to_owned(),
    ])
    .is_err());
    assert!(parse_diagnostic_client_arguments(&[
        "journal".to_owned(),
        "120".to_owned(),
        "4096".to_owned(),
        "an end that has not happened yet".to_owned(),
        "--ending-local=2999-01-01 00:00:00".to_owned(),
    ])
    .is_err());
    clock.advance(std::time::Duration::from_millis(1_100));
    let parser_now_seconds = now_unix_ms() / 1000;
    let parsed = parse_diagnostic_client_arguments(&[
        "journal".to_owned(),
        "120".to_owned(),
        "4096".to_owned(),
        "Reconstruct the browser that died".to_owned(),
        "--ending-seconds-ago=600".to_owned(),
    ])
    .unwrap();
    let DiagnosticSourceRequest::Journal {
        since_seconds,
        window_end: DiagnosticWindowEnd::At { unix_seconds },
        ..
    } = parsed
    else {
        panic!("a named window end did not reach the request: {parsed:?}");
    };
    assert_eq!(since_seconds, 120);
    assert_eq!(unix_seconds, parser_now_seconds - 600);

    let writers = SeedDeskJournalWriters::new(1000, Some("seedtest"), "");
    let matches = writers.match_arguments();
    let recent = ResolvedDiagnosticWindow::resolve(30, DiagnosticWindowEnd::Now {}, frozen_now_ms);
    let mut expected = vec![
        "--since=-30s".to_owned(),
        "--lines=4096".to_owned(),
        "--output=short-iso-precise".to_owned(),
        "--no-pager".to_owned(),
    ];
    expected.extend(matches.clone());
    assert_eq!(recent.journal_arguments(&writers), expected);
    let past = ResolvedDiagnosticWindow::resolve(120, ended(now_seconds - 600), frozen_now_ms);
    let mut expected = vec![
        format!("--since=@{}", now_seconds - 720),
        format!("--until=@{}", now_seconds - 600),
        "--lines=4096".to_owned(),
        "--output=short-iso-precise".to_owned(),
        "--no-pager".to_owned(),
    ];
    expected.extend(matches.clone());
    assert_eq!(past.journal_arguments(&writers), expected);
    // Leaving texts out asks the same window newest first, so the line limit
    // counts only the entries that remain.
    let mut expected = vec![
        format!("--since=@{}", now_seconds - 720),
        format!("--until=@{}", now_seconds - 600),
        "--lines=4096".to_owned(),
        "--output=short-iso-precise".to_owned(),
        "--no-pager".to_owned(),
        "--reverse".to_owned(),
        "--quiet".to_owned(),
        "--case-sensitive=true".to_owned(),
        "--grep=(?s)^(?!.*(?:mutator_pointer_axis))".to_owned(),
    ];
    expected.extend(matches);
    assert_eq!(
        past.filtered_journal_arguments(&writers, &[], &["mutator_pointer_axis".to_owned()]),
        expected
    );
}

#[test]
fn local_diagnostic_window_ends_round_trip_through_the_system_timezone() {
    // The wall clock a person reads off a screen means whatever this
    // system's timezone database says it means, so the round trip is what
    // states that rather than any fixed offset.
    let civil_instant = 1_781_000_000_u64;
    let broken_down = local_broken_down_time(civil_instant * 1000).unwrap();
    let civil = format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02}",
        broken_down.tm_year + 1900,
        broken_down.tm_mon + 1,
        broken_down.tm_mday,
        broken_down.tm_hour,
        broken_down.tm_min,
        broken_down.tm_sec
    );
    assert_eq!(
        local_civil_time_to_unix_seconds(&civil).unwrap(),
        civil_instant
    );
    assert_eq!(
        local_civil_time_to_unix_seconds(&civil.replace(' ', "T")).unwrap(),
        civil_instant
    );
    for malformed in [
        "2026-08-26",
        "2026-08-26 17:27",
        "26.08.26 17:27:00",
        "2026-8-26 17:27:00",
        "2026-13-01 00:00:00",
        "2026-08-26 24:00:00",
        "2026-02-31 12:00:00",
        "2026-08-26 17:27:00 UTC",
    ] {
        assert!(
            local_civil_time_to_unix_seconds(malformed).is_err(),
            "{malformed} was read as a local instant"
        );
    }
}

#[test]
fn a_diagnostic_panel_names_the_window_it_is_about_to_share() {
    let today = now_unix_ms() / 1000;
    let broken_down = local_broken_down_time(today * 1000).unwrap();
    let local_midday = today
        - u64::try_from(broken_down.tm_hour).unwrap() * 3600
        - u64::try_from(broken_down.tm_min).unwrap() * 60
        - u64::try_from(broken_down.tm_sec).unwrap()
        + 12 * 3600;
    let bounds = diagnostic_window_bounds_label(local_midday * 1000, (local_midday + 120) * 1000);
    let (start, end) = bounds.split_once(" to ").unwrap();
    assert_eq!(start, manager_event_timestamp(local_midday * 1000));
    assert_eq!(
        end,
        manager_event_timestamp((local_midday + 120) * 1000)
            .split_once(' ')
            .unwrap()
            .1
    );
    let across_midnight =
        diagnostic_window_bounds_label(local_midday * 1000, (local_midday + 86_400) * 1000);
    assert_eq!(
        across_midnight,
        format!(
            "{} to {}",
            manager_event_timestamp(local_midday * 1000),
            manager_event_timestamp((local_midday + 86_400) * 1000)
        )
    );

    assert_eq!(diagnostic_window_age_phrase(0), "a second ago");
    assert_eq!(diagnostic_window_age_phrase(45), "45 seconds ago");
    assert_eq!(diagnostic_window_age_phrase(90), "a minute ago");
    assert_eq!(diagnostic_window_age_phrase(600), "10 minutes ago");
    assert_eq!(diagnostic_window_age_phrase(4000), "an hour ago");
    assert_eq!(diagnostic_window_age_phrase(4 * 3600), "4 hours ago");
    assert_eq!(diagnostic_window_age_phrase(36 * 3600), "a day ago");
    assert_eq!(diagnostic_window_age_phrase(9 * 86_400), "9 days ago");

    // A window aimed at the past must never be described to the person
    // approving it as output from the moment they are reading.
    let frozen_now_ms = 1_780_000_000_000_u64;
    let recent = ResolvedDiagnosticWindow::resolve(30, DiagnosticWindowEnd::Now {}, frozen_now_ms)
        .scope_label(4096, frozen_now_ms);
    assert!(
        recent.starts_with("the previous 30 seconds (")
            && recent.ends_with("), at most 4096 bytes"),
        "{recent}"
    );
    let past = ResolvedDiagnosticWindow::resolve(
        120,
        DiagnosticWindowEnd::At {
            unix_seconds: frozen_now_ms / 1000 - 600,
        },
        frozen_now_ms,
    )
    .scope_label(4096, frozen_now_ms);
    assert!(
        past.starts_with("the 120 seconds ending 10 minutes ago (")
            && past.ends_with("), at most 4096 bytes"),
        "{past}"
    );
    assert!(!past.contains("previous"), "{past}");
}

#[test]
fn a_repair_with_its_chat_names_the_model_working_on_it() {
    let mut model = MergeManagerModel::default();
    model.apply_event(&test_phase_change(
        1,
        1_725_000_000_000,
        test_repairing_phase(),
    ));
    assert_eq!(
        model.phase_line(1_725_000_305_000),
        "Repairing the candidate in a chat"
    );
    let detail = manager_phase_detail(&test_manager_snapshot(test_repairing_phase()));
    assert!(
        detail.contains("Claude Opus 5 is working on it in a chat the Mutator is opening for it"),
        "{detail}"
    );

    let ManagerPhase::RepairingInChat {
        operation_id,
        operation,
        proposal_id,
        base_oid,
        incoming_oid,
        validation_output_path,
        model: repair_model,
        attempt,
        ..
    } = test_repairing_phase()
    else {
        unreachable!()
    };
    let unpublished = ManagerPhase::RepairingInChat {
        repositories: Vec::new(),
        operation_id,
        operation,
        proposal_id,
        base_oid,
        incoming_oid,
        validation_output_path,
        model: repair_model,
        attempt,
        instruction_id: None,
        notice: Some("the commit did not descend from its base".to_owned()),
        repair_chat: None,
    };
    let detail = manager_phase_detail(&test_manager_snapshot(unpublished));
    assert!(detail.contains("is being checked"), "{detail}");
    assert!(
        detail.contains("last result not taken: the commit did not descend"),
        "{detail}"
    );
}

#[test]
fn broken_down_time_reads_as_a_civil_clock_label() {
    let mut tm = unsafe { mem::zeroed::<libc::tm>() };
    tm.tm_year = 126;
    tm.tm_mon = 7;
    tm.tm_mday = 5;
    tm.tm_hour = 14;
    tm.tm_min = 32;
    tm.tm_sec = 7;
    assert_eq!(
        civil_timestamp_label(&tm).as_deref(),
        Some("05.08.26 14:32:07")
    );

    tm.tm_sec = 60;
    assert_eq!(
        civil_timestamp_label(&tm).as_deref(),
        Some("05.08.26 14:32:60"),
        "a leap second stays visible instead of being clamped"
    );
}

#[test]
fn manager_events_are_stamped_in_local_civil_time() {
    let mut model = MergeManagerModel::default();
    model.apply_event(&ManagerEvent {
        event_id: 3,
        timestamp_unix_ms: 1_725_000_000_123,
        kind: ManagerEventKind::Started,
    });

    // Every timezone the test machine may hold names this instant, so the
    // label's shape is asserted rather than one zone's exact reading.
    let stamp = &model.entries[0].timestamp;
    assert!(
        !stamp.contains("unix"),
        "the log must not fall back to a raw Unix stamp: {stamp}"
    );
    let civil: Vec<char> = stamp.chars().collect();
    assert_eq!(civil.len(), 17, "DD.MM.YY HH:MM:SS reading: {stamp}");
    for (position, (character, shape)) in civil.iter().zip("00.00.00 00:00:00".chars()).enumerate()
    {
        if shape == '0' {
            assert!(
                character.is_ascii_digit(),
                "digit at position {position}: {stamp}"
            );
        } else {
            assert_eq!(
                *character, shape,
                "separator at position {position}: {stamp}"
            );
        }
    }
}

#[test]
fn waiting_for_clean_checkout_does_not_claim_unvalidated_revision_is_validated() {
    let snapshot = test_manager_snapshot(ManagerPhase::WaitingForCleanCheckout {
        integration_oid: "a".repeat(40),
    });
    assert_eq!(snapshot.integration.validated_oid, None);

    let detail = manager_phase_detail(&snapshot);
    assert!(detail.contains("must become clean"));
    assert!(detail.contains("aaaaaaaaaa"));
    assert!(!detail.to_ascii_lowercase().contains("validated"));
    assert!(
        detail.contains("no merges left"),
        "every phase detail names how many merges remain: {detail}"
    );
}

/// The merge manager's live line says how often its gate has failed since
/// work was last merged in, which is what tells an automatic repair that
/// is converging from one going round in circles.
#[test]
fn merge_manager_names_how_often_its_running_gate_has_failed() {
    let started_unix_ms = 1_725_000_000_123;
    let finish = started_unix_ms + 1_800_000;
    let validating = |failures_since_merge| ManagerPhase::Validating {
        oid: "a".repeat(40),
        attempt: 4,
        started_unix_ms,
        output_path: PathBuf::from("/logs/validation.log"),
        failures_since_merge,
    };
    let line = |failures_since_merge, eta: Option<u64>| {
        let mut model = MergeManagerModel::default();
        let snapshot = test_manager_snapshot(validating(failures_since_merge));
        model.apply_snapshot(&snapshot);
        if let Some(eta) = eta {
            model.observe_scheduler(&scheduler_showing(
                4,
                serde_json::json!({"eta_unix_ms": eta}),
            ));
        }
        model.phase_line(started_unix_ms + 60_000)
    };

    assert_eq!(
        line(0, None),
        "Building and testing (failed 0 times)",
        "a candidate nothing has rejected yet says so outright"
    );
    assert_eq!(line(1, None), "Building and testing (failed 1 time)");
    assert_eq!(line(6, None), "Building and testing (failed 6 times)");

    assert_eq!(
        line(6, Some(finish)),
        format!(
            "Building and testing (ETA: {}, failed 6 times)",
            clock_of(finish)
        )
    );

    let mut model = MergeManagerModel::default();
    let mut snapshot = test_manager_snapshot(validating(6));
    snapshot.proposals = vec![test_proposal("chat-queued", ProposalStatus::Queued)];
    model.apply_snapshot(&snapshot);
    assert_eq!(
        model.sidebar_status(started_unix_ms + 60_000),
        "Building and testing (failed 6 times); 1 merge left"
    );
}

fn scheduler_showing(attempt: u32, mut record: serde_json::Value) -> OverallStatus {
    record["attempt_id"] = serde_json::json!(live_gate::manager_attempt(&"a".repeat(40), attempt));
    serde_json::from_value(serde_json::json!({ "attempts": [record] })).unwrap()
}

#[test]
fn a_manager_gate_is_named_by_its_job_counts() {
    let started = 1_725_000_000_123;
    let snapshot = test_manager_snapshot(validating_attempt(4, started));
    let mut model = MergeManagerModel::default();
    model.apply_snapshot(&snapshot);
    assert!(model.observe_scheduler(&scheduler_showing(
        4,
        serde_json::json!({
            "eta_unix_ms": started + 600_000,
            "jobs": {"pending": 5, "running": 2, "passed": 12, "proven": 30, "failed": 0},
        }),
    )));
    assert_eq!(
        model.phase_line(started + 60_000),
        format!(
            "Building and testing (12 of 19 jobs passed, 2 running, 30 proven earlier, \
             ETA: {}, failed 0 times)",
            clock_of(started + 600_000)
        )
    );
    model.observe_scheduler(&scheduler_showing(
        4,
        serde_json::json!({"eta_unix_ms": started + 600_000, "jobs": {"proven": 4}}),
    ));
    assert!(
        model
            .phase_line(started + 60_000)
            .starts_with("Building and testing (no jobs to run, 4 proven earlier, "),
        "{}",
        model.phase_line(started + 60_000)
    );
    let assembling = serde_json::json!({
        "phase": "assembling_runtime",
        "jobs": {"pending": 8, "running": 0, "passed": 12, "proven": 0, "failed": 0},
    });
    let mut estimated = assembling.clone();
    estimated["eta_unix_ms"] = serde_json::json!(started + 600_000);
    model.observe_scheduler(&scheduler_showing(4, estimated));
    assert_eq!(
        model.phase_line(started + 60_000),
        format!(
            "Building and testing (Assembling runtime, 12 of 20 jobs passed, ETA: {}, failed 0 times)",
            clock_of(started + 600_000)
        )
    );
    model.observe_scheduler(&scheduler_showing(4, assembling));
    assert_eq!(
        model.phase_line(started + 60_000),
        "Building and testing (Assembling runtime, 12 of 20 jobs passed, Estimating…, failed 0 times)"
    );
    assert!(!model.observe_scheduler(&scheduler_showing(
        3,
        serde_json::json!({"eta_unix_ms": started + 900_000}),
    )));
}

#[test]
fn live_work_estimates_refresh_the_manager_and_clear_with_the_attempt() {
    let started = 1_725_000_000_123;
    let mut snapshot = test_manager_snapshot(validating_attempt(4, started));
    let mut model = MergeManagerModel::default();
    model.apply_snapshot(&snapshot);
    assert_eq!(
        model.phase_line(started),
        "Building and testing (failed 0 times)",
        "nothing names a finish before the attempt's record does"
    );
    model.observe_scheduler(&scheduler_showing(
        4,
        serde_json::json!({"eta_unix_ms": started + 900_000}),
    ));
    assert!(model
        .phase_line(started)
        .contains(&clock_of(started + 900_000)));
    model.observe_scheduler(&scheduler_showing(
        4,
        serde_json::json!({"eta_unix_ms": started + 1_200_000}),
    ));
    assert!(model
        .phase_line(started)
        .contains(&clock_of(started + 1_200_000)));
    model.observe_scheduler(&scheduler_showing(4, serde_json::json!({})));
    assert_eq!(
        model.phase_line(started),
        "Building and testing (Estimating…, failed 0 times)"
    );
    snapshot.phase = ManagerPhase::Idle;
    snapshot.newest_event_id += 1;
    model.apply_snapshot(&snapshot);
    assert_eq!(model.phase_line(started), "Idle");
    assert_eq!(model.validation_attempt(), None);
}

fn validating_attempt(attempt: u32, started_unix_ms: u64) -> ManagerPhase {
    ManagerPhase::Validating {
        oid: "a".repeat(40),
        attempt,
        started_unix_ms,
        output_path: PathBuf::from("/logs/validation.log"),
        failures_since_merge: 0,
    }
}

#[test]
fn an_unestimated_manager_gate_says_so_and_where_it_has_got_to() {
    let started = 1_725_000_000_123;
    let line = |record: serde_json::Value| {
        let snapshot = test_manager_snapshot(validating_attempt(4, started));
        let mut model = MergeManagerModel::default();
        model.apply_snapshot(&snapshot);
        model.observe_scheduler(&scheduler_showing(4, record));
        model.phase_line(started + 60_000)
    };
    assert_eq!(
        line(serde_json::json!({
            "phase": "Upgrade test repetitions", "repetition": 2, "repetitions": 5,
        })),
        "Building and testing (Estimating…, \
         Upgrade test repetitions: repetition 2 of 5, failed 0 times)"
    );
    assert_eq!(
        line(serde_json::json!({"phase": "complete non-VM work"})),
        "Building and testing (Estimating…, Complete non-VM work, failed 0 times)",
        "a phase is named in the words a sentence starts with"
    );
    assert_eq!(
        line(serde_json::json!({"repetition": 3})),
        "Building and testing (Estimating…, repetition 3, failed 0 times)",
        "a repetition whose plan declared no count says only which one it is"
    );
    assert_eq!(
        line(serde_json::json!({"queued": true, "eta_unix_ms": started + 600_000})),
        "Building and testing (queued, failed 0 times)",
        "a queued gate has begun nothing to estimate"
    );
    assert_eq!(
        line(serde_json::json!({"failed_checks": 2})),
        "Building and testing (Estimating…, 2 checks have already failed, failed 0 times)"
    );
    assert_eq!(
        line(serde_json::json!({})),
        "Building and testing (Estimating…, failed 0 times)"
    );
}

/// Once an attempt's scheduler record has spoken, stale statuses or racing phase events must not
/// overwrite it; a new attempt starts fresh with no prior observation.
#[test]
fn an_estimate_still_being_made_survives_every_fallback_for_its_attempt() {
    let started = 1_725_000_000_123;
    let now = started + 60_000;
    let estimating = "Building and testing (Estimating…, \
                      Upgrade test repetitions: repetition 1 of 5, failed 0 times)";
    let snapshot = test_manager_snapshot(validating_attempt(4, started));
    let mut model = MergeManagerModel::default();
    model.apply_snapshot(&snapshot);
    model.observe_scheduler(&scheduler_showing(
        4,
        serde_json::json!({
            "phase": "Upgrade test repetitions", "repetition": 1, "repetitions": 5,
        }),
    ));
    assert_eq!(model.phase_line(now), estimating);

    assert!(!model.observe_scheduler(&OverallStatus::default()));
    assert_eq!(
        model.phase_line(now),
        estimating,
        "a status without this attempt's record keeps what it last said"
    );

    model.apply_event(&test_phase_change(
        snapshot.newest_event_id + 1,
        started,
        validating_attempt(4, started),
    ));
    assert_eq!(
        model.phase_line(now),
        estimating,
        "a phase event for the same attempt keeps it too"
    );

    model.observe_scheduler(&scheduler_showing(
        4,
        serde_json::json!({"eta_unix_ms": started + 600_000}),
    ));
    assert_eq!(
        model.phase_line(now),
        format!(
            "Building and testing (ETA: {}, failed 0 times)",
            clock_of(started + 600_000)
        )
    );

    let next = started + 120_000;
    model.apply_event(&test_phase_change(
        snapshot.newest_event_id + 2,
        next,
        validating_attempt(5, next),
    ));
    assert_eq!(
        model.phase_line(next),
        "Building and testing (failed 0 times)",
        "until its own record arrives, a new attempt names no finish"
    );
}

#[test]
fn merge_manager_counts_only_unfinished_merges_as_still_left() {
    let mut snapshot = test_manager_snapshot(ManagerPhase::Validating {
        oid: "a".repeat(40),
        attempt: 1,
        started_unix_ms: 1_000,
        output_path: PathBuf::from("/logs/validation.log"),
        failures_since_merge: 0,
    });
    snapshot.proposals = vec![
        test_proposal("chat-queued", ProposalStatus::Queued),
        test_proposal("chat-integrating", ProposalStatus::Integrating),
        test_proposal(
            "chat-conflict",
            ProposalStatus::Conflict {
                repositories: Vec::new(),
                operation_id: "11111111-2222-4333-8444-555555555555".to_owned(),
                integration_oid: "c".repeat(40),
                notice: None,
            },
        ),
        test_proposal(
            "chat-integrated",
            ProposalStatus::Integrated {
                integration_oid: "i".repeat(40),
            },
        ),
        test_proposal(
            "chat-landed",
            ProposalStatus::Landed {
                canonical_oid: "d".repeat(40),
            },
        ),
        test_proposal("chat-withdrawn", ProposalStatus::Withdrawn),
        test_proposal("chat-awaiting", ProposalStatus::AwaitingApproval),
        test_proposal(
            "chat-blocked",
            ProposalStatus::Blocked {
                reason: "broken".to_owned(),
            },
        ),
    ];
    // Give each record a distinct id so the filter is by status, not identity.
    for (index, proposal) in snapshot.proposals.iter_mut().enumerate() {
        proposal.proposal_id = format!("proposal-{index}");
    }

    let dispatches = proposal_conflict_dispatches(&snapshot);
    assert_eq!(dispatches.len(), 1);
    assert_eq!(dispatches[0].proposal_id, "proposal-2");
    assert_eq!(dispatches[0].chat_id, "chat-conflict");
    assert_eq!(dispatches[0].proposal_model, RepairModel::ClaudeOpus);
    assert_eq!(
        dispatches[0].operation_id,
        "11111111-2222-4333-8444-555555555555"
    );
    assert_eq!(dispatches[0].proposal_oid, "c".repeat(40));
    assert_eq!(dispatches[0].integration_oid, "c".repeat(40));

    assert_eq!(count_remaining_merges(&snapshot.proposals), 4);
    assert_eq!(remaining_merges_label(4), "4 merges left");
    assert_eq!(remaining_merges_label(1), "1 merge left");
    assert_eq!(remaining_merges_label(0), "no merges left");
    assert_eq!(remaining_merges_count(4), "4 merges");
    assert_eq!(remaining_merges_count(1), "1 merge");
    assert_eq!(remaining_merges_count(0), "no merges");

    let detail = manager_phase_detail(&snapshot);
    assert!(
        detail.contains("4 merges left"),
        "busy-phase detail keeps the remaining count visible: {detail}"
    );

    let mut model = MergeManagerModel::default();
    model.apply_snapshot(&snapshot);
    assert_eq!(model.remaining_merges(), Some(4));
    assert_eq!(
        model.sidebar_status(1_725_000_000_123),
        "Building and testing (failed 0 times); 4 merges left",
        "how the work is going is said even where no mode was published"
    );
    assert_eq!(
        model.sidebar_status_short(1_725_000_000_123),
        "Building and testing (failed 0 times)",
        "a narrow button keeps the phase and leaves the count to the panel"
    );

    model.apply_event(&ManagerEvent {
        event_id: 1,
        timestamp_unix_ms: 1,
        kind: ManagerEventKind::ProposalStatusChanged {
            proposal_id: "proposal-0".to_owned(),
            status: ProposalStatus::Landed {
                canonical_oid: "d".repeat(40),
            },
        },
    });
    assert_eq!(model.remaining_merges(), Some(3));
    assert!(
        model.detail().contains("3 merges left"),
        "a status change refreshes the remaining count immediately: {}",
        model.detail()
    );

    snapshot.phase = ManagerPhase::Idle;
    snapshot.proposals.retain(|proposal| {
        matches!(
            proposal.status,
            ProposalStatus::Landed { .. } | ProposalStatus::Withdrawn
        )
    });
    snapshot.newest_event_id = 2;
    model.apply_snapshot(&snapshot);
    assert_eq!(model.sidebar_status(1_725_000_000_123), "no merges left");
    assert_eq!(model.sidebar_status_short(1_725_000_000_123), "no merges");
    assert!(manager_phase_detail(&snapshot).starts_with("no merges left;"));
}

#[test]
fn archived_workspace_cleanup_waits_for_every_kind_of_manager_work() {
    let identity = "0000000000000000000000000000000d";
    let chat_id = format!("mutator/{identity}/chat-7");
    for status in [
        ProposalStatus::Queued,
        ProposalStatus::Integrating,
        ProposalStatus::Conflict {
            repositories: Vec::new(),
            operation_id: "11111111-2222-4333-8444-555555555555".to_owned(),
            integration_oid: "d".repeat(40),
            notice: None,
        },
        ProposalStatus::AwaitingConflictRepair {
            operation_id: "conflict".to_owned(),
        },
        ProposalStatus::AwaitingRepairApproval {
            operation_id: "repair".to_owned(),
            repaired_oid: "a".repeat(40),
        },
        ProposalStatus::Integrated {
            integration_oid: "b".repeat(40),
        },
    ] {
        let mut snapshot = test_manager_snapshot(ManagerPhase::Idle);
        snapshot.proposals.push(test_proposal(&chat_id, status));
        assert!(chat_has_pending_manager_work(&snapshot, identity));
    }
    for status in [
        ProposalStatus::AwaitingApproval,
        ProposalStatus::Landed {
            canonical_oid: "c".repeat(40),
        },
        ProposalStatus::Withdrawn,
        ProposalStatus::Blocked {
            reason: "terminal".to_owned(),
        },
    ] {
        let mut snapshot = test_manager_snapshot(ManagerPhase::Idle);
        snapshot.proposals.push(test_proposal(&chat_id, status));
        assert!(!chat_has_pending_manager_work(&snapshot, identity));
    }

    let ManagerPhase::RepairingInChat {
        operation_id,
        operation,
        proposal_id,
        base_oid,
        incoming_oid,
        validation_output_path,
        model,
        attempt,
        instruction_id,
        notice,
        ..
    } = test_repairing_phase()
    else {
        unreachable!()
    };
    let snapshot = test_manager_snapshot(ManagerPhase::RepairingInChat {
        repositories: Vec::new(),
        operation_id,
        operation,
        proposal_id,
        base_oid,
        incoming_oid,
        validation_output_path,
        model,
        attempt,
        instruction_id,
        notice,
        repair_chat: Some(
            seeddesk_workflow::merge_manager_protocol::RepairChatBinding {
                repositories: Vec::new(),
                chat_id,
                worktree: PathBuf::from("/worktrees/repair"),
                base_oid: "a".repeat(40),
            },
        ),
    });
    assert!(chat_has_pending_manager_work(&snapshot, identity));
    assert!(!chat_has_pending_manager_work(
        &snapshot,
        "0000000000000000000000000000000e"
    ));
}

#[test]
fn only_a_queued_proposal_can_be_taken_back() {
    let identity = "0000000000000000000000000000000f";
    let chat_id = format!("mutator/{identity}/chat-3");
    let mut snapshot = test_manager_snapshot(ManagerPhase::Idle);
    snapshot.proposals = vec![
        test_proposal(
            &chat_id,
            ProposalStatus::Integrated {
                integration_oid: "b".repeat(40),
            },
        ),
        test_proposal(&chat_id, ProposalStatus::Queued),
    ];
    snapshot.proposals[1].proposal_id = "proposal-queued".to_owned();
    assert_eq!(
        withdrawable_queued_proposal_id(&snapshot, identity),
        Some("proposal-queued")
    );
    assert!(chat_has_withdrawable_queued_proposal(&snapshot, identity));
    assert!(!chat_has_withdrawable_queued_proposal(
        &snapshot,
        "00000000000000000000000000000010"
    ));

    for status in [
        ProposalStatus::Integrating,
        ProposalStatus::AwaitingConflictRepair {
            operation_id: "conflict".to_owned(),
        },
        ProposalStatus::Integrated {
            integration_oid: "b".repeat(40),
        },
        ProposalStatus::Landed {
            canonical_oid: "c".repeat(40),
        },
        ProposalStatus::Withdrawn,
        ProposalStatus::Conflict {
            repositories: Vec::new(),
            operation_id: "11111111-2222-4333-8444-555555555555".to_owned(),
            integration_oid: "d".repeat(40),
            notice: None,
        },
    ] {
        snapshot.proposals = vec![test_proposal(&chat_id, status)];
        assert!(
            withdrawable_queued_proposal_id(&snapshot, identity).is_none(),
            "{:?} is past the point a person can take the work back",
            snapshot.proposals[0].status
        );
    }
}

#[test]
fn automatic_retries_stop_for_carried_work_and_a_judged_preview_but_not_a_landing() {
    for previewing in [false, true] {
        assert!(usage_limit_automatic_retry_allowed(true, None, previewing));
        assert!(usage_limit_automatic_retry_allowed(
            true,
            Some(ChatMergeIndicator::Conflict),
            previewing
        ));
        assert!(
            usage_limit_automatic_retry_allowed(true, Some(ChatMergeIndicator::Canon), previewing),
            "a landing describes earlier work, not the work a later wait interrupted"
        );
        for stage in [ChatMergeIndicator::Queued, ChatMergeIndicator::Merged] {
            assert!(
                !usage_limit_automatic_retry_allowed(true, Some(stage), previewing),
                "{stage:?} work is the merge manager's to carry"
            );
        }
        assert!(
            !usage_limit_automatic_retry_allowed(false, None, previewing),
            "a guardian probe or unread manager state cannot authorize a retry"
        );
    }
    assert!(
        usage_limit_automatic_retry_allowed(true, Some(ChatMergeIndicator::Active), false),
        "a landed commit the desktop runs is a landing like Canon"
    );
    assert!(
        !usage_limit_automatic_retry_allowed(true, Some(ChatMergeIndicator::Active), true),
        "the person is judging a preview of this chat's commit"
    );
}

/// One broken-down local time, filled exactly as `localtime_r` fills it:
/// years since 1900, months counted from zero, and the offset in seconds
/// east of UTC.
fn broken_down_time(
    year: libc::c_int,
    month: libc::c_int,
    day: libc::c_int,
    hour: libc::c_int,
    minute: libc::c_int,
    second: libc::c_int,
    gmtoff: libc::c_long,
) -> libc::tm {
    let mut tm = unsafe { mem::zeroed::<libc::tm>() };
    tm.tm_year = year - 1900;
    tm.tm_mon = month - 1;
    tm.tm_mday = day;
    tm.tm_hour = hour;
    tm.tm_min = minute;
    tm.tm_sec = second;
    tm.tm_gmtoff = gmtoff;
    tm
}

/// Send timestamps must be self-contained and unambiguous (ISO date, seconds, active UTC offset)
/// because agents match them against logs on machines whose timezone may later change.
#[test]
fn a_send_time_names_its_date_and_its_offset_unambiguously() {
    assert_eq!(
        civil_send_time_label(&broken_down_time(2026, 8, 5, 14, 32, 7, 2 * 3600)).as_deref(),
        Some("2026-08-05 14:32:07 +02:00")
    );
    assert_eq!(
        civil_send_time_label(&broken_down_time(2026, 12, 31, 9, 5, 60, -4 * 3600)).as_deref(),
        Some("2026-12-31 09:05:60 -04:00"),
        "a leap second stays visible, and a zone behind UTC says so"
    );
    assert_eq!(
        civil_send_time_label(&broken_down_time(2026, 1, 2, 0, 0, 0, 19_800)).as_deref(),
        Some("2026-01-02 00:00:00 +05:30"),
        "an offset that is not a whole hour keeps its minutes"
    );
    assert_eq!(
        civil_send_time_label(&broken_down_time(2026, 1, 2, 23, 59, 59, 0)).as_deref(),
        Some("2026-01-02 23:59:59 +00:00"),
        "UTC is written as an offset like any other, never left out"
    );
}

/// Every timezone the test machine may hold names this instant, so the
/// label's shape is asserted rather than one zone's exact reading.
#[test]
fn a_send_time_is_read_in_the_timezone_the_user_lives_in() {
    let stamp = send_time_label(SENT_AT);
    assert!(
        !stamp.contains("unix"),
        "an ordinary instant must not fall back to a raw Unix stamp: {stamp}"
    );
    for (position, (character, shape)) in stamp
        .chars()
        .zip("0000-00-00 00:00:00 +00:00".chars())
        .enumerate()
    {
        if shape == '0' {
            assert!(
                character.is_ascii_digit(),
                "digit at position {position}: {stamp}"
            );
        } else if shape == '+' {
            assert!(
                character == '+' || character == '-',
                "signed offset at position {position}: {stamp}"
            );
        } else {
            assert_eq!(
                character, shape,
                "separator at position {position}: {stamp}"
            );
        }
    }
    assert_eq!(
        stamp.chars().count(),
        "0000-00-00 00:00:00 +00:00".chars().count(),
        "a send time reads to the second and to the offset: {stamp}"
    );
}

/// Unrepresentable civil dates must be refused rather than wrapped: a wrong-year stamp misleads an
/// agent, whereas the raw-instant fallback in `send_time_label` is visibly raw.
#[test]
fn a_time_no_calendar_can_name_is_refused_rather_than_wrapped() {
    let mut tm = broken_down_time(2026, 8, 5, 14, 32, 7, 3600);
    tm.tm_year = libc::c_int::MAX;
    assert_eq!(civil_send_time_label(&tm), None);
}

#[test]
fn an_estimated_finish_is_a_bare_wall_clock() {
    let mut tm: libc::tm = unsafe { mem::zeroed() };
    tm.tm_hour = 18;
    tm.tm_min = 39;
    tm.tm_sec = 11;
    assert_eq!(civil_clock_label(&tm), "18:39:11");
    tm.tm_hour = 1;
    tm.tm_min = 2;
    tm.tm_sec = 3;
    assert_eq!(civil_clock_label(&tm), "01:02:03");
}
