use super::super::{safe_diagnostic_feed_with_coverage, safe_mutator_journal_message};
use super::*;
use seeddesk_core::session_provenance::Executable;

const START: u64 = 1_780_000_000_000;

fn moment(offset_ms: u64) -> Moment {
    Moment {
        unix_ms: START + offset_ms,
        monotonic_us: (offset_ms + 1_000) * 1_000,
    }
}

/// The account layout the fixture sessions were recorded in. Decoding reads
/// only its paths and account, so nothing is created on disk.
fn layout() -> seeddesk_core::locations::RuntimeLocations {
    seeddesk_core::locations::RuntimeLocations::test_account_at(
        1000,
        std::path::Path::new("/home/seedtest"),
        std::path::Path::new("/run/user/1000/seeddesk"),
    )
}

fn applications() -> std::path::PathBuf {
    layout().resolve(seeddesk_core::locations::ACTIVE_APPLICATIONS_DIRECTORY)
}

fn session() -> Session {
    Session {
        account_uid: Some(1000),
        boot_id: "1".repeat(32),
        invocation_id: "2".repeat(32),
        broker_pid: 41,
        broker_start_ticks: 100,
        started: moment(0),
        observed: moment(1_200_000),
        login: Some(seeddesk_core::session_provenance::Login {
            uid: 1000,
            unit: "session-fixture.scope".into(),
            invocation_id: Some("7".repeat(32)),
        }),
        ended: true,
        executables_complete: true,
        executables: vec![Executable {
            path: format!(
                "{}/generation-fixture/seeddesk-mutator",
                applications().display()
            ),
            device: 1,
            inode: 2,
            observed: moment(1),
        }],
    }
}

fn window() -> ResolvedDiagnosticWindow {
    ResolvedDiagnosticWindow::resolve(
        DIAGNOSTIC_SAFE_WINDOW_SECONDS,
        DiagnosticWindowEnd::At {
            unix_seconds: (START + 1_000_000) / 1000,
        },
        START + 9_000_000,
    )
}

fn ledger_bytes(sessions: &[Session]) -> Vec<u8> {
    serde_json::to_vec(&json!({"schema": 1, "sessions": sessions})).unwrap()
}

fn ledger(sessions: Vec<Session>) -> Ledger {
    decode_fixture(&ledger_bytes(&sessions)).unwrap()
}

fn decode_fixture(bytes: &[u8]) -> anyhow::Result<Ledger> {
    Ledger::decode_for_layout(bytes, &layout())
}

#[track_caller]
fn assert_unauthenticated_mutations(
    valid: &Value,
    session: &Session,
    source: Source,
    mutations: &[(&str, Value)],
) {
    for (field, value) in mutations {
        let mut forged = valid.clone();
        forged[*field] = value.clone();
        assert!(
            !authenticated(&forged, session, source, window()),
            "{field}"
        );
    }
}

fn record(source: Source, session: &Session, cursor: &str) -> Value {
    let unit = session.login.as_ref().map(|login| login.unit.clone());
    let mut entry = json!({
        "_TRANSPORT": "journal",
        "_BOOT_ID": session.boot_id, "_SYSTEMD_INVOCATION_ID": session.invocation_id,
        "_SYSTEMD_UNIT": unit, "_PID": session.broker_pid.to_string(),
        "_UID": session.account_uid.unwrap().to_string(),
        "_EXE": session.executables[0].path, "__CURSOR": cursor,
        "__MONOTONIC_TIMESTAMP": "201000000", "__REALTIME_TIMESTAMP": (START * 1000 + 200_000_000).to_string(),
        "PRIORITY": "6",
        "MESSAGE": match source {
            Source::Broker => json!({"fields":{"event":"ready", "private":"never return this"}}).to_string(),
            Source::Mutator => "mutator_agent_ready elapsed_ms=12 chat=private-token".into(),
        },
    });
    if matches!(source, Source::Mutator) {
        let login = session.login.as_ref().unwrap();
        entry["_SYSTEMD_UNIT"] = json!(login.unit);
        entry["_UID"] = json!(login.uid.to_string());
        entry["_PID"] = json!("51");
        if let Some(invocation) = &login.invocation_id {
            entry["_SYSTEMD_INVOCATION_ID"] = json!(invocation);
        } else {
            entry
                .as_object_mut()
                .unwrap()
                .remove("_SYSTEMD_INVOCATION_ID");
        }
    }
    entry
}

fn fixture_feed(ledger: Option<&Ledger>, broker: &[u8], mutator: &[u8]) -> Value {
    let selection = select(ledger, window(), moment(9_000_000), None);
    let mut broker_journal = Journal::default();
    let mut mutator_journal = Journal::default();
    for session in selection.sessions {
        broker_journal.append(broker, &session, Source::Broker, window());
        mutator_journal.append(mutator, &session, Source::Mutator, window());
    }
    let omitted = broker_journal.omitted + mutator_journal.omitted;
    let text = safe_diagnostic_feed_with_coverage(
        &broker_journal.bytes(),
        &mutator_journal.bytes(),
        window(),
        &selection.coverage,
        omitted,
    )
    .unwrap();
    assert!(!text.contains("private-token"));
    assert!(!text.contains("never return this"));
    assert!(!text.contains("generation-fixture"));
    serde_json::from_str(&text).unwrap()
}

#[test]
fn a_past_session_includes_authenticated_lines_and_excludes_app_lookalikes() {
    let session = session();
    let broker = record(Source::Broker, &session, "broker");
    let mut impostor = broker.clone();
    impostor["_PID"] = json!("42");
    impostor["SYSLOG_PID"] = json!("41");
    impostor["__CURSOR"] = json!("app-broker");
    let mut inherited_stream = broker.clone();
    inherited_stream["_TRANSPORT"] = json!("stdout");
    inherited_stream["__CURSOR"] = json!("inherited-stream");
    let mutator = record(Source::Mutator, &session, "mutator");
    let mut fake_timing = mutator.clone();
    fake_timing["_EXE"] = json!("/home/fixture/lookalike");
    fake_timing["__CURSOR"] = json!("app-mutator");
    let feed = fixture_feed(
        Some(&ledger(vec![session])),
        format!("{broker}\n{impostor}\n{inherited_stream}\n").as_bytes(),
        format!("{mutator}\n{fake_timing}\n").as_bytes(),
    );
    assert_eq!(feed["events"].as_array().unwrap().len(), 2);
    assert_eq!(feed["omitted_records"], 3);
    assert_eq!(feed["events"][0]["event"], "ready");
    assert_eq!(feed["events"][1]["metrics"]["elapsed_ms"], 12);
    assert_eq!(feed["window_has_uncovered_intervals"], false);
    assert!(feed.get("coverage_notice").is_none());
}

#[test]
fn absent_or_corrupt_ledgers_mean_not_covered_even_with_event_looking_input() {
    let input = record(Source::Broker, &session(), "broker").to_string();
    for bytes in [
        b"corrupt".as_slice(),
        b"{\"schema\":99,\"sessions\":[]}",
        b"",
    ] {
        let decoded = decode_fixture(bytes).ok();
        let feed = fixture_feed(decoded.as_ref(), input.as_bytes(), b"");
        assert_eq!(feed["events"], json!([]));
        assert_eq!(feed["coverage_start_unix_ms"], Value::Null);
        assert_eq!(feed["window_has_uncovered_intervals"], true);
        assert!(feed["coverage_notice"]
            .as_str()
            .unwrap()
            .contains("not covered"));
        assert!(feed["coverage_notice"]
            .as_str()
            .unwrap()
            .contains("Share once"));
    }
}

#[test]
fn authentication_rechecks_boot_invocation_monotonic_lifetime_and_trusted_fields() {
    let session = session();
    let login = session.login.as_ref().unwrap();
    for source in [Source::Broker, Source::Mutator] {
        let valid = record(source, &session, "cursor");
        assert!(authenticated(&valid, &session, source, window()));
        assert_unauthenticated_mutations(
            &valid,
            &session,
            source,
            &[
                ("_TRANSPORT", json!("stdout")),
                ("_TRANSPORT", json!(["journal"])),
                ("_BOOT_ID", json!("3".repeat(32))),
                ("__MONOTONIC_TIMESTAMP", json!("999999")),
                ("__MONOTONIC_TIMESTAMP", json!("1201000001")),
                ("__REALTIME_TIMESTAMP", json!("0")),
                ("_BOOT_ID", json!([session.boot_id])),
            ],
        );
        let args = journal_arguments(&session, source, window());
        assert!(args.contains(&format!("_BOOT_ID={}", session.boot_id)));
        assert!(args.contains(&format!("_SYSTEMD_UNIT={}", login.unit)));
        if matches!(source, Source::Broker) {
            assert!(args.contains(&format!("_PID={}", session.broker_pid)));
            assert!(args.contains(&"_UID=1000".to_owned()));
            assert_unauthenticated_mutations(
                &valid,
                &session,
                source,
                &[
                    ("_UID", json!("0")),
                    ("_PID", json!("42")),
                    ("_SYSTEMD_UNIT", json!("seeddesk.service")),
                    ("_SYSTEMD_UNIT", json!("other.service")),
                ],
            );
        } else {
            assert!(args.contains(&format!("_UID={}", login.uid)));
            assert!(args.contains(&format!(
                "_SYSTEMD_INVOCATION_ID={}",
                login.invocation_id.as_ref().unwrap()
            )));
            assert_unauthenticated_mutations(
                &valid,
                &session,
                source,
                &[
                    ("_UID", json!("0")),
                    ("_UID", json!("1001")),
                    ("_SYSTEMD_UNIT", json!("seeddesk.service")),
                    ("_SYSTEMD_UNIT", json!("session-other.scope")),
                    ("_SYSTEMD_INVOCATION_ID", json!("4".repeat(32))),
                    ("_SYSTEMD_INVOCATION_ID", Value::Null),
                ],
            );
        }
        assert!(args.contains(&"_TRANSPORT=journal".to_owned()));
        assert!(args.iter().any(|arg| arg.starts_with("--grep=")));
        assert!(args.iter().any(|arg| arg.starts_with("--output-fields=")));
        assert!(!args.iter().any(|arg| arg.starts_with("--lines=")));
    }
    assert_unauthenticated_mutations(
        &record(Source::Broker, &session, "other"),
        &session,
        Source::Broker,
        &[("_UID", json!("1001"))],
    );
    let mut stale = session.clone();
    stale.executables[0].observed.monotonic_us = 201_000_001;
    assert!(!authenticated(
        &record(Source::Mutator, &session, "early"),
        &stale,
        Source::Mutator,
        window()
    ));
}

#[test]
fn hot_reload_paths_merge_with_old_paths_and_duplicate_records_do_not_repeat() {
    let mut session = session();
    session.executables.push(Executable {
        path: format!(
            "{}/generation-reload/seeddesk-mutator",
            applications().display()
        ),
        inode: 3,
        ..session.executables[0].clone()
    });
    let old = record(Source::Mutator, &session, "old");
    let mut new = old.clone();
    new["_EXE"] = json!(session.executables[1].path);
    new["__CURSOR"] = json!("new");
    let args = journal_arguments(&session, Source::Mutator, window());
    for exe in &session.executables {
        assert!(args.contains(&format!("_EXE={}", exe.path)));
    }
    let feed = fixture_feed(
        Some(&ledger(vec![session])),
        b"",
        format!("{old}\n{new}\n{old}").as_bytes(),
    );
    assert_eq!(feed["events"].as_array().unwrap().len(), 2);
}

#[test]
fn gaps_and_unclosed_historical_sessions_remain_explicit() {
    let mut first = session();
    first.observed = moment(400_000);
    first.ended = false;
    let mut second = session();
    second.broker_pid = 99;
    second.broker_start_ticks = 500;
    second.invocation_id = "3".repeat(32);
    second.started = moment(600_000);
    second.executables[0].observed = second.started;
    let ledger = ledger(vec![first, second]);
    let selected = select(
        Some(&ledger),
        window(),
        moment(9_000_000),
        Some((&"1".repeat(32), 41, 101)),
    );
    assert_eq!(
        selected.sessions[0].observed.unix_ms,
        START + 400_000,
        "reused PID cannot extend the old lifetime"
    );
    assert!(selected.coverage.incomplete);
    assert_eq!(selected.coverage.intervals.len(), 2);
    let feed = fixture_feed(Some(&ledger), b"", b"");
    assert!(feed["coverage_notice"]
        .as_str()
        .unwrap()
        .contains("not covered"));
}

#[test]
fn only_the_exact_live_broker_birth_extends_a_recorded_session() {
    let mut current = session();
    current.ended = false;
    current.observed = moment(400_000);
    let records = ledger(vec![current]);
    let now = moment(1_100_000);
    let live = ("1".repeat(32), 41, 100);
    let selected = select(
        Some(&records),
        window(),
        now,
        Some((&live.0, live.1, live.2)),
    );
    assert_eq!(selected.sessions[0].observed, now);
    assert!(!selected.coverage.incomplete);
    for birth in [
        ("9".repeat(32), 41, 100),
        (live.0.clone(), 42, 100),
        (live.0.clone(), 41, 101),
    ] {
        let selected = select(
            Some(&records),
            window(),
            now,
            Some((&birth.0, birth.1, birth.2)),
        );
        assert!(selected.coverage.incomplete);
        assert_eq!(selected.sessions[0].observed.unix_ms, START + 400_000);
    }
    let mut invalid = records;
    invalid.sessions[0].broker_start_ticks = 0;
    let decoded = decode_fixture(&serde_json::to_vec(&invalid).unwrap()).ok();
    assert!(
        decoded.is_none(),
        "invalid provenance is refused before selection"
    );
    let feed = fixture_feed(decoded.as_ref(), b"", b"");
    assert_eq!(feed["coverage_start_unix_ms"], Value::Null);
    assert_eq!(feed["window_has_uncovered_intervals"], true);
}

#[test]
fn expired_records_and_executable_bound_losses_are_not_full_coverage() {
    let mut recorded = session();
    let records = ledger(vec![recorded.clone()]);
    let now = Moment {
        unix_ms: recorded.observed.unix_ms + seeddesk_core::session_provenance::RETENTION_MS + 1,
        monotonic_us: 99_000_000_000,
    };
    assert!(select(Some(&records), window(), now, None)
        .sessions
        .is_empty());
    recorded.executables_complete = false;
    assert!(
        select(
            Some(&ledger(vec![recorded])),
            window(),
            moment(9_000_000),
            None
        )
        .coverage
        .incomplete
    );
}

#[test]
fn over_budget_journal_stream_keeps_newest_entries_and_counts_omissions() {
    let session = session();
    let mut input = Vec::new();
    // Deliberately deliver entries out of timestamp order. The newest survives
    // by its trusted timestamp, not by pipe-chunk or per-session query order.
    for index in [3, 1, 2, 0] {
        let mut line = record(Source::Broker, &session, &index.to_string());
        line["__REALTIME_TIMESTAMP"] =
            json!((START * 1000 + 200_000_000 + index * 1000).to_string());
        line["EXTRA"] = json!("x".repeat(DIAGNOSTIC_CAPTURE_MAX_BYTES / 2));
        input.extend_from_slice(format!("{line}\n").as_bytes());
    }
    assert!(input.len() > DIAGNOSTIC_CAPTURE_MAX_BYTES);
    let mut stream = JournalStream::new(&session, Source::Broker, window());
    for chunk in input.chunks(65521) {
        stream.append(chunk);
    }
    let journal = stream.finish();
    assert_eq!(journal.lines.len(), 1);
    assert_eq!(journal.omitted, 3);
    let omitted = journal.omitted;
    let bytes = journal.bytes();
    assert!(bytes.len() <= DIAGNOSTIC_CAPTURE_MAX_BYTES);
    assert_eq!(
        serde_json::from_slice::<Value>(bytes.trim_ascii_end()).unwrap()["__CURSOR"],
        "3"
    );
    let feed: Value = serde_json::from_str(
        &safe_diagnostic_feed_with_coverage(
            &bytes,
            b"",
            window(),
            &Coverage {
                start_unix_ms: Some(START),
                intervals: vec![(window().start_unix_ms, window().end_unix_ms)],
                incomplete: false,
            },
            omitted,
        )
        .unwrap(),
    )
    .unwrap();
    assert_eq!(feed["omitted_records"], 3);
    assert_eq!(feed["events"].as_array().unwrap().len(), 1);
    assert_eq!(feed["events"][0]["timestamp_unix_ms"], START + 200_003);
}

#[test]
fn oversized_lines_are_discarded_whole_and_final_unterminated_lines_are_kept() {
    let session = session();
    let mut stream = JournalStream::new(&session, Source::Broker, window());
    for _ in 0..65 {
        stream.append(&vec![b'x'; 65536]);
    }
    stream.append(b"discard this tail\n\n");
    let valid = record(Source::Broker, &session, "last").to_string();
    for byte in valid.as_bytes() {
        stream.append(std::slice::from_ref(byte));
    }
    let journal = stream.finish();
    assert_eq!(journal.omitted, 1);
    assert_eq!(journal.lines.len(), 1);
    assert_eq!(journal.bytes(), format!("{valid}\n").into_bytes());
}

#[test]
fn older_ledgers_without_login_metadata_grant_no_mutator_coverage() {
    let mut session = session();
    let valid = record(Source::Mutator, &session, "mutator");
    session.login = None;
    assert!(!authenticated(&valid, &session, Source::Mutator, window()));
    let mut encoded = serde_json::to_value(&session).unwrap();
    encoded.as_object_mut().unwrap().remove("login");
    let old =
        decode_fixture(&serde_json::to_vec(&json!({"schema":1,"sessions":[encoded]})).unwrap())
            .unwrap();
    let feed = fixture_feed(Some(&old), b"", valid.to_string().as_bytes());
    assert_eq!(feed["schema"], 2);
    assert_eq!(feed["events"], json!([]));
    assert_eq!(feed["window_has_uncovered_intervals"], true);
}

#[test]
fn a_login_without_an_invocation_marker_still_requires_its_exact_unit_and_uid() {
    let mut session = session();
    session.login.as_mut().unwrap().invocation_id = None;
    let entry = record(Source::Mutator, &session, "mutator");
    assert!(authenticated(&entry, &session, Source::Mutator, window()));
    let args = journal_arguments(&session, Source::Mutator, window());
    assert!(!args
        .iter()
        .any(|a| a.starts_with("_SYSTEMD_INVOCATION_ID=")));
    let mut wrong = entry;
    wrong["_SYSTEMD_UNIT"] = json!("session-other.scope");
    assert!(!authenticated(&wrong, &session, Source::Mutator, window()));
}

#[test]
fn native_timing_writer_projects_only_the_existing_content_free_contract() {
    for (input, expected, priority) in [
        (
            "mutator_guardian_recovery_failed elapsed_ms=2003 outcome=host_missing chat=private reason=private-path",
            "mutator_guardian_recovery_failed elapsed_ms=2003 outcome=host_missing",
            3,
        ),
        (
            "mutator_agent_sandbox_catalog_built elapsed_ms=14 chat_logs=31 worktree_storages=20 path=private",
            "mutator_agent_sandbox_catalog_built elapsed_ms=14 chat_logs=31 worktree_storages=20",
            6,
        ),
    ] {
        assert_eq!(
            safe_mutator_journal_message(input),
            Some((expected.to_owned(), priority))
        );
    }
    for input in [
        "not_allowlisted elapsed_ms=1",
        "mutator_agent_ready elapsed_ms=2 elapsed_ms=3",
        "mutator_preview_finished elapsed_ms=4 outcome=private",
    ] {
        assert!(safe_mutator_journal_message(input).is_none());
    }
}

/// The lines that show a chat being woken or restarted over and over keep
/// only fixed classes and counts: never the chat, its text or a free reason.
#[test]
fn wake_and_restart_lines_keep_only_their_classes_and_counts() {
    for (input, expected, priority) in [
        (
            "mutator_wait_ended elapsed_ms=12000 outcome=question_notice wait=children chat=private",
            "mutator_wait_ended elapsed_ms=12000 outcome=question_notice wait=children",
            6,
        ),
        (
            "mutator_wait_ended_without_news elapsed_ms=36000 outcome=chat_message wait=landing repeats=3 chat=private",
            "mutator_wait_ended_without_news elapsed_ms=36000 outcome=chat_message wait=landing repeats=3",
            3,
        ),
        (
            "mutator_question_routing_deferred elapsed_ms=0 outcome=handover_queued chat=private",
            "mutator_question_routing_deferred elapsed_ms=0 outcome=handover_queued",
            4,
        ),
        (
            "mutator_lock_provenance_crowded elapsed_ms=1 outcome=nearly_full records=192 limit=256 purpose=chat_process_presence",
            "mutator_lock_provenance_crowded elapsed_ms=1 outcome=nearly_full records=192",
            4,
        ),
        (
            "mutator_lock_provenance_crowded elapsed_ms=1 outcome=full records=256",
            "mutator_lock_provenance_crowded elapsed_ms=1 outcome=full records=256",
            3,
        ),
        (
            "mutator_agent_process_started chat=private elapsed_ms=900 starts=255 recent_starts=20",
            "mutator_agent_process_started elapsed_ms=900 starts=255 recent_starts=20",
            6,
        ),
        (
            "mutator_agent_process_started chat=private elapsed_ms=900",
            "mutator_agent_process_started elapsed_ms=900",
            6,
        ),
        (
            "mutator_agent_restarts_repeated elapsed_ms=240000 recent_starts=20 starts=255 chat=private",
            "mutator_agent_restarts_repeated elapsed_ms=240000 starts=255 recent_starts=20",
            4,
        ),
    ] {
        assert_eq!(
            safe_mutator_journal_message(input),
            Some((expected.to_owned(), priority)),
            "{input}"
        );
    }
    for input in [
        "mutator_wait_ended elapsed_ms=1 outcome=question_notice",
        "mutator_wait_ended elapsed_ms=1 outcome=private wait=children",
        "mutator_wait_ended elapsed_ms=1 outcome=person wait=private",
        "mutator_wait_ended_without_news elapsed_ms=1 outcome=person wait=gate",
        "mutator_question_routing_deferred elapsed_ms=0 outcome=another_reason",
        "mutator_lock_provenance_crowded elapsed_ms=1 outcome=full",
        "mutator_agent_ready elapsed_ms=1 starts=2",
        "mutator_agent_process_started elapsed_ms=1 starts=2 starts=3",
    ] {
        assert!(safe_mutator_journal_message(input).is_none(), "{input}");
    }
}

#[test]
fn account_broker_journal_is_bound_to_its_login_uid_pid_and_the_same_allowlist() {
    let mut session = session();
    session.account_uid = Some(1000);
    let mut entry = record(Source::Broker, &session, "account-cursor");
    entry["_UID"] = json!("1000");
    entry["_SYSTEMD_UNIT"] = json!("session-fixture.scope");
    entry
        .as_object_mut()
        .unwrap()
        .remove("_SYSTEMD_INVOCATION_ID");
    assert!(authenticated(&entry, &session, Source::Broker, window()));
    let args = journal_arguments(&session, Source::Broker, window());
    assert!(args.contains(&"_UID=1000".into()));
    assert!(args.contains(&"_SYSTEMD_UNIT=session-fixture.scope".into()));
    assert!(!args
        .iter()
        .any(|arg| arg.starts_with("_SYSTEMD_INVOCATION_ID=")));
    assert!(args.iter().any(|arg| arg.contains("--grep=")));
    assert_unauthenticated_mutations(
        &entry,
        &session,
        Source::Broker,
        &[
            ("_UID", json!("1001")),
            ("_PID", json!("42")),
            ("_SYSTEMD_UNIT", json!("session-other.scope")),
        ],
    );
}

#[test]
fn account_layout_paths_retain_authenticated_broker_and_mutator_coverage() {
    let home = tempfile::tempdir().unwrap();
    let uid = unsafe { libc::geteuid() };
    let layout = seeddesk_core::locations::RuntimeLocations::for_account(uid, home.path()).unwrap();
    let mut session = session();
    session.account_uid = Some(uid);
    session.login.as_mut().unwrap().uid = uid;
    session.executables[0].path = layout
        .resolve(seeddesk_core::locations::ACTIVE_APPLICATIONS_DIRECTORY)
        .join("generation-fixture/seeddesk-mutator")
        .to_str()
        .unwrap()
        .to_owned();
    let bytes = ledger_bytes(std::slice::from_ref(&session));
    assert!(
        decode_fixture(&bytes).is_err(),
        "another account's layout refuses this ledger"
    );
    let records = Ledger::decode_for_layout(&bytes, &layout).unwrap();
    let mut broker = record(Source::Broker, &session, "account-broker");
    broker["_UID"] = json!(uid.to_string());
    broker["_SYSTEMD_UNIT"] = json!(session.login.as_ref().unwrap().unit);
    let mutator = record(Source::Mutator, &session, "account-mutator");
    let feed = fixture_feed(
        Some(&records),
        broker.to_string().as_bytes(),
        mutator.to_string().as_bytes(),
    );
    assert_eq!(feed["events"].as_array().unwrap().len(), 2);
    assert_eq!(feed["window_has_uncovered_intervals"], false);
    assert_eq!(feed["omitted_records"], 0);

    for violation in 0..4 {
        let mut invalid = session.clone();
        match violation {
            0 => invalid.broker_start_ticks = 0,
            1 => invalid.observed.monotonic_us = invalid.started.monotonic_us - 1,
            2 => invalid.executables[0].path = self::session().executables[0].path.clone(),
            _ => {
                invalid.account_uid = Some(uid.wrapping_add(1));
                invalid.login.as_mut().unwrap().uid = uid.wrapping_add(1);
            }
        }
        let bytes = ledger_bytes(&[invalid]);
        assert!(Ledger::decode_for_layout(&bytes, &layout).is_err());
    }
}

#[test]
fn coordination_delivery_metrics_expose_only_fixed_classes_and_counts() {
    for event in [
        "mutator_updates_queued",
        "mutator_updates_coalesced",
        "mutator_updates_attached",
        "mutator_updates_delivered",
    ] {
        let input =
            format!("{event} elapsed_ms=0 records=7 text=private chat=private subject=private");
        let (line, _) = safe_mutator_journal_message(&input).unwrap();
        assert_eq!(line, format!("{event} elapsed_ms=0 records=7"));
        assert!(safe_mutator_journal_message(&format!("{event} elapsed_ms=0")).is_none());
    }
    let (line, _) = safe_mutator_journal_message(
        "mutator_wake_repark elapsed_ms=42 outcome=chat_message wait=diagnostic records=1 chat=private text=private",
    )
    .unwrap();
    assert_eq!(
        line,
        "mutator_wake_repark elapsed_ms=42 outcome=chat_message wait=diagnostic records=1"
    );
    assert!(safe_mutator_journal_message(
        "mutator_wake_repark elapsed_ms=42 outcome=private wait=diagnostic records=1"
    )
    .is_none());
}
