use super::{
    graph::{parses_works_when_idle, Graph, NodeProperties, SyncBarrier},
    pipewire::{ends_watcher, OutputPlan, Report},
    watcher::{self, WATCHER_RESTART},
    *,
};
use std::{
    collections::VecDeque,
    io,
    os::unix::net::UnixStream,
    process::Command,
    sync::{mpsc, Mutex},
};

const TEST_GUARD: Duration = Duration::from_secs(10);

fn camera(serial: u64, client: u32) -> NodeProperties {
    NodeProperties {
        object_serial: Some(serial),
        camera_role: Some(true),
        owner: CameraOwner {
            client_id: Some(client),
            application_id: Some(format!("fixture.{client}")),
            ..CameraOwner::default()
        },
        ..NodeProperties::default()
    }
}

fn observed_snapshot(connection: u64, running: Vec<RunningCameraNode>) -> CameraSnapshot {
    CameraSnapshot {
        coverage: CameraCoverage::Observed,
        server: Some(CameraServer {
            connection,
            cookie: 42,
        }),
        running,
        unreadable_nodes: 0,
        recent: false,
        microphones: MicrophoneUse::default(),
    }
}

fn json_line(report: &Report) -> String {
    let mut text = serde_json::to_string(report).unwrap();
    text.push('\n');
    text
}

/// Stand-in watcher program: prints `SEEDDESK_LINES` and then reads stdin until
/// EOF, with no subprocesses, so closing the socket ends it deterministically.
fn stand_in_watcher(lines: String) -> Command {
    let mut command = Command::new("/bin/sh");
    command
        .args([
            "-c",
            "printf '%s' \"$SEEDDESK_LINES\"; while IFS= read -r _; do :; done",
        ])
        .env("SEEDDESK_LINES", lines);
    command
}

fn wait_mailbox(mailbox: &Mailbox, mut condition: impl FnMut(&Published) -> bool) {
    let deadline = seeddesk_test_seal::hang_guard::deadline(TEST_GUARD);
    let bound = || seeddesk_test_seal::hang_guard::remaining(deadline);
    assert!(
        mailbox.held.wait_until(&bound, &mut condition).is_some(),
        "timed out waiting for mailbox state"
    );
}

#[test]
fn initial_sync_and_missing_node_info_never_imply_camera_off() {
    let mut graph = Graph::new(1);
    assert_eq!(graph.snapshot().coverage, CameraCoverage::Syncing);
    graph.server(22);
    graph.add(40, camera(400, 4));
    graph.set_synced(true);
    let snapshot = graph.snapshot();
    assert_eq!(snapshot.coverage, CameraCoverage::Observed);
    assert_eq!(snapshot.unreadable_nodes, 1);
    assert!(snapshot.running.is_empty());
    graph.server(23);
    assert_eq!(graph.snapshot().coverage, CameraCoverage::Syncing);
    assert_eq!(graph.snapshot().unreadable_nodes, 0);
}

#[test]
fn role_and_running_state_are_both_required_and_owner_facts_survive() {
    let mut graph = Graph::new(3);
    graph.server(12);
    let node = graph.add(9, camera(90, 5));
    for state in [-1, 0, 1, 2, 99] {
        graph.info(node, Some(state), None);
        assert!(graph.snapshot().running.is_empty());
        assert_eq!(graph.snapshot().unreadable_nodes, usize::from(state == 99));
    }
    graph.info(node, Some(3), None);
    let snapshot = graph.snapshot();
    assert_eq!(snapshot.running[0].owner.client_id, Some(5));
    assert_eq!(snapshot.running[0].identity.object_serial, Some(90));
    graph.info(
        node,
        None,
        Some(NodeProperties {
            camera_role: Some(false),
            ..NodeProperties::default()
        }),
    );
    assert!(graph.snapshot().running.is_empty());
}

#[test]
fn removal_id_reuse_and_reconnect_reject_obsolete_node_events() {
    let mut graph = Graph::new(1);
    graph.server(3);
    let old = graph.add(8, camera(80, 4));
    graph.info(old, Some(3), None);
    graph.remove(old);
    assert!(graph.snapshot().running.is_empty());
    let new = graph.add(8, camera(81, 5));
    graph.info(new, Some(3), None);
    graph.info(old, Some(1), None);
    graph.unreadable(old);
    graph.remove(old);
    assert_eq!(graph.snapshot().running[0].identity, new);
    let mut reconnected = Graph::new(2);
    reconnected.server(3);
    let replacement = reconnected.add(8, camera(81, 5));
    reconnected.info(old, Some(3), None);
    assert!(reconnected.snapshot().running.is_empty());
    assert_ne!(new, replacement);
}

#[test]
fn unreadable_or_changed_owner_retires_obsolete_running_attribution() {
    let mut graph = Graph::new(1);
    let node = graph.add(9, camera(90, 5));
    graph.info(node, Some(3), None);
    graph.unreadable(node);
    assert!(graph.snapshot().running.is_empty());
    assert_eq!(graph.snapshot().unreadable_nodes, 1);
    graph.info(node, Some(3), Some(camera(90, 6)));
    assert_eq!(graph.snapshot().running[0].owner.client_id, Some(6));
}

#[test]
fn brief_camera_run_sets_take_started_once_and_leaves_running_empty() {
    let mut graph = Graph::new(1);
    graph.server(7);
    let node = graph.add(11, camera(110, 4));
    graph.info(node, Some(2), None);
    graph.info(node, Some(3), None);
    graph.info(node, Some(2), None);
    assert!(graph.take_started());
    assert!(!graph.take_started());
    assert!(graph.snapshot().running.is_empty());
    assert!(!graph.snapshot().recent);
}

#[test]
fn late_camera_role_counts_as_start_and_repeated_running_does_not() {
    let mut graph = Graph::new(1);
    graph.server(7);
    let node = graph.add(
        12,
        NodeProperties {
            object_serial: Some(120),
            camera_role: None,
            ..NodeProperties::default()
        },
    );
    graph.info(node, Some(3), None);
    assert!(!graph.take_started());
    graph.info(node, None, Some(camera(120, 4)));
    assert!(graph.take_started());
    assert!(!graph.take_started());
    graph.info(node, Some(3), None);
    graph.info(node, Some(3), Some(camera(120, 4)));
    assert!(!graph.take_started());
}

#[test]
fn covered_reflects_every_coverage_and_server_combination() {
    let server = Some(CameraServer {
        connection: 1,
        cookie: 9,
    });
    assert!(!CameraSnapshot {
        coverage: CameraCoverage::Unknown,
        server: None,
        ..CameraSnapshot::default()
    }
    .covered());
    assert!(!CameraSnapshot {
        coverage: CameraCoverage::Unavailable {
            reason: "gone".to_owned(),
        },
        server: None,
        ..CameraSnapshot::default()
    }
    .covered());
    assert!(!CameraSnapshot {
        coverage: CameraCoverage::Syncing,
        server: None,
        ..CameraSnapshot::default()
    }
    .covered());
    assert!(CameraSnapshot {
        coverage: CameraCoverage::Syncing,
        server,
        ..CameraSnapshot::default()
    }
    .covered());
    assert!(CameraSnapshot {
        coverage: CameraCoverage::Observed,
        server,
        ..CameraSnapshot::default()
    }
    .covered());
}

#[test]
fn output_plan_waits_for_server_keeps_starts_and_flushes_before_failure() {
    let mut graph = Graph::new(1);
    let mut plan = OutputPlan::default();

    let node = graph.add(4, camera(40, 2));
    graph.info(node, Some(3), None);
    graph.info(node, Some(2), None);
    assert!(plan.round(&mut graph, None).is_empty());

    graph.server(55);
    graph.set_synced(true);
    let first = plan.round(&mut graph, None);
    assert_eq!(first.len(), 1);
    assert!(matches!(
        &first[0],
        Report::Seen {
            snapshot,
            started: true,
            microphone_starts,
        } if snapshot.server == Some(CameraServer { connection: 1, cookie: 55 })
            && snapshot.running.is_empty()
            && !microphone_starts.any()
    ));

    assert!(plan.round(&mut graph, None).is_empty());

    graph.info(node, Some(3), None);
    graph.info(node, Some(2), None);
    let brief = plan.round(&mut graph, None);
    assert_eq!(brief.len(), 1);
    assert!(matches!(
        &brief[0],
        Report::Seen {
            snapshot,
            started: true,
            ..
        } if snapshot.running.is_empty()
    ));

    graph.info(node, Some(3), None);
    let failed = plan.round(&mut graph, Some("server gone".to_owned()));
    assert_eq!(failed.len(), 2);
    assert!(matches!(
        &failed[0],
        Report::Seen {
            snapshot,
            started: true,
            ..
        } if snapshot.running.len() == 1
    ));
    assert_eq!(
        failed[1],
        Report::Ended {
            reason: "server gone".to_owned(),
        }
    );
}

#[test]
fn report_round_trips_on_one_line_with_embedded_newline() {
    let mut snapshot = observed_snapshot(
        3,
        vec![RunningCameraNode {
            identity: CameraNodeIdentity {
                connection: 3,
                global_id: 7,
                incarnation: 1,
                object_serial: Some(77),
            },
            owner: CameraOwner {
                application_name: Some("App\nSecond line".to_owned()),
                ..CameraOwner::default()
            },
            device_id: Some(2),
            name: Some("camera\nnode".to_owned()),
            description: Some("Front\ncamera".to_owned()),
        }],
    );
    snapshot.microphones = MicrophoneUse {
        recording: 2,
        recording_recent: false,
        unlisted: 1,
        unlisted_recent: false,
    };
    let report = Report::Seen {
        snapshot,
        started: true,
        microphone_starts: MicrophoneStarts {
            recording: true,
            unlisted: true,
        },
    };
    let line = serde_json::to_string(&report).unwrap();
    assert!(!line.contains('\n'));
    assert!(!line.contains('\r'));
    let decoded: Report = serde_json::from_str(&line).unwrap();
    assert_eq!(decoded, report);

    let ended = Report::Ended {
        reason: "line 1\nline 2".to_owned(),
    };
    let ended_line = serde_json::to_string(&ended).unwrap();
    assert!(!ended_line.contains('\n'));
    assert_eq!(serde_json::from_str::<Report>(&ended_line).unwrap(), ended);
}

#[test]
fn ends_watcher_ignores_dropped_object_errors_and_ends_on_core_or_registry() {
    let registry = 1;
    assert!(ends_watcher(0, -libc::EPIPE, registry));
    assert!(ends_watcher(0, -libc::EPROTO, registry));
    assert!(ends_watcher(0, -libc::EACCES, registry));
    assert!(ends_watcher(registry, -libc::ENOENT, registry));
    assert!(ends_watcher(registry, -libc::EPIPE, registry));

    assert!(!ends_watcher(0, -libc::ENOENT, registry));
    assert!(!ends_watcher(17, -libc::ENOENT, registry));
    assert!(!ends_watcher(17, -libc::ESTALE, registry));
    assert!(!ends_watcher(17, -libc::ENOSYS, registry));
}

#[test]
fn mailbox_holds_recent_start_until_three_seconds_old_and_read_once() {
    let mailbox = Mailbox::new();
    let t0 = clock::behaviour();
    mailbox.publish(
        observed_snapshot(1, Vec::new()),
        true,
        MicrophoneStarts::default(),
        t0,
    );

    assert!(mailbox.read(t0).recent);
    assert!(
        mailbox
            .read(t0 + RECENT_START - Duration::from_micros(1))
            .recent
    );
    assert!(!mailbox.read(t0 + RECENT_START).recent);

    let t1 = t0 + Duration::from_secs(10);
    mailbox.publish(
        observed_snapshot(1, Vec::new()),
        true,
        MicrophoneStarts::default(),
        t1,
    );
    let late = t1 + Duration::from_secs(20);
    assert!(mailbox.read(late).recent);
    assert!(!mailbox.read(late).recent);

    let t2 = late + Duration::from_secs(1);
    mailbox.publish(
        observed_snapshot(1, Vec::new()),
        true,
        MicrophoneStarts::default(),
        t2,
    );
    assert!(mailbox.read(t2).recent);
    let t3 = t2 + Duration::from_secs(2);
    mailbox.publish(
        observed_snapshot(1, Vec::new()),
        true,
        MicrophoneStarts::default(),
        t3,
    );
    assert!(mailbox.read(t2 + RECENT_START).recent);
    assert!(
        mailbox
            .read(t3 + RECENT_START - Duration::from_micros(1))
            .recent
    );
    assert!(!mailbox.read(t3 + RECENT_START).recent);

    let t4 = t3 + Duration::from_secs(5);
    mailbox.publish(
        observed_snapshot(1, Vec::new()),
        true,
        MicrophoneStarts::default(),
        t4,
    );
    mailbox.publish(
        CameraSnapshot {
            coverage: CameraCoverage::Unavailable {
                reason: "lost".to_owned(),
            },
            ..CameraSnapshot::default()
        },
        false,
        MicrophoneStarts::default(),
        t4 + Duration::from_millis(100),
    );
    let snapshot = mailbox.read(t4 + Duration::from_millis(100));
    assert!(matches!(
        snapshot.coverage,
        CameraCoverage::Unavailable { .. }
    ));
    assert!(snapshot.recent);
}

#[test]
fn full_sync_waits_for_bind_replies_and_ignores_unrelated_done_events() {
    let mut sync = SyncBarrier::default();
    sync.request();
    assert!(sync.begin());
    sync.issued(10);
    // A camera global arrived during the initial registry round trip.
    sync.request();
    assert!(!sync.begin());
    assert_eq!(sync.complete(1, 10), None);
    assert_eq!(sync.complete(0, 9), None);
    assert_eq!(sync.complete(0, 10), Some(false));
    assert!(sync.begin());
    sync.issued(11);
    assert_eq!(sync.complete(0, 10), None);
    assert_eq!(sync.complete(0, 11), Some(true));
    assert!(!sync.begin());
}

#[test]
fn shell_fixture_replaces_updates_and_restores_prior_coverage() {
    let before = snapshot();
    {
        let fixture = stand_in(CameraSnapshot {
            coverage: CameraCoverage::Syncing,
            ..CameraSnapshot::default()
        });
        adopt(123);
        refresh();
        assert_eq!(snapshot().coverage, CameraCoverage::Syncing);
        let mut graph = Graph::new(7);
        graph.server(9);
        let node = graph.add(1, camera(2, 3));
        graph.info(node, Some(3), None);
        graph.set_synced(true);
        fixture.publish(graph.snapshot());
        assert_eq!(snapshot().running[0].identity, node);
    }
    assert_eq!(*snapshot(), *before);
}

#[test]
fn graph_keeps_every_live_camera_without_a_workload_count_cap() {
    let mut graph = Graph::new(1);
    for id in 0..1025 {
        let node = graph.add(id, camera(u64::from(id), id));
        graph.info(node, Some(3), None);
    }
    assert_eq!(graph.snapshot().running.len(), 1025);
}

#[test]
fn watcher_loop_reports_restarts_with_backoff_and_respects_check_again() {
    seeddesk_test_seal::seal_test!();
    let clock_dir = tempfile::tempdir().unwrap();
    let clock = seeddesk_core::clock::harness::HarnessClock::install(clock_dir.path());
    let mailbox = Arc::new(Mailbox::new());

    // 5-run scripted watcher: 1 emits Observed+started then Ended; 2 (0 s) and 3 (1 s) close
    // silently to prove timed retries avoid Syncing and EOF sets stopped; 4 (2 s) is woken by
    // refresh (publishes Syncing, replaced while uncovered); 5 stays covered so refresh is a no-op.
    let seen1 = json_line(&Report::Seen {
        snapshot: observed_snapshot(1, Vec::new()),
        started: true,
        microphone_starts: MicrophoneStarts::default(),
    });
    let ended1 = json_line(&Report::Ended {
        reason: "first end".to_owned(),
    });
    let seen5 = json_line(&Report::Seen {
        snapshot: observed_snapshot(5, Vec::new()),
        started: false,
        microphone_starts: MicrophoneStarts::default(),
    });
    let seen5_after = json_line(&Report::Seen {
        snapshot: CameraSnapshot {
            coverage: CameraCoverage::Observed,
            server: Some(CameraServer {
                connection: 5,
                cookie: 99,
            }),
            running: Vec::new(),
            unreadable_nodes: 0,
            recent: false,
            microphones: MicrophoneUse::default(),
        },
        started: false,
        microphone_starts: MicrophoneStarts::default(),
    });

    let scripts = Arc::new(Mutex::new(VecDeque::from([
        (format!("{seen1}{ended1}"), None),
        (String::new(), None),
        (String::new(), None),
        (String::new(), None),
        (seen5, Some(seen5_after)),
    ])));
    let (started_tx, started_rx) = mpsc::channel::<(u64, UnixStream)>();
    let peers = Arc::new(Mutex::new(VecDeque::<UnixStream>::new()));

    let connect_peers = Arc::clone(&peers);
    let worker = watcher::start_with(
        Arc::clone(&mailbox),
        move || {
            let (child_end, test_end) = UnixStream::pair()?;
            connect_peers.lock().unwrap().push_back(test_end);
            Ok(child_end)
        },
        move |connection| {
            let test_end = peers.lock().unwrap().pop_front().unwrap();
            started_tx.send((connection, test_end)).unwrap();
            let (lines, after) = scripts
                .lock()
                .unwrap()
                .pop_front()
                .unwrap_or_else(|| (String::new(), None));
            if let Some(after_line) = after {
                let mut command = Command::new("/bin/sh");
                command
                    .args([
                        "-c",
                        "printf '%s' \"$SEEDDESK_LINES\"; IFS= read -r _; printf '%s' \"$SEEDDESK_AFTER\"; while IFS= read -r _; do :; done",
                    ])
                    .env("SEEDDESK_LINES", lines)
                    .env("SEEDDESK_AFTER", after_line);
                command
            } else {
                stand_in_watcher(lines)
            }
        },
    )
    .unwrap();

    let (conn1, peer1) = started_rx.recv_timeout(TEST_GUARD).unwrap();
    assert_eq!(conn1, 1);
    let (conn2, peer2) = started_rx.recv_timeout(TEST_GUARD).unwrap();
    assert_eq!(conn2, 2);
    drop(peer1);
    let after1 = mailbox.read(clock::behaviour());
    assert_eq!(
        after1.coverage,
        CameraCoverage::Unavailable {
            reason: "first end".to_owned(),
        }
    );
    assert!(after1.recent);

    drop(peer2);
    wait_mailbox(&mailbox, |held| {
        held.latest.coverage
            == CameraCoverage::Unavailable {
                reason: "The camera watcher stopped. SeedDesk is starting it again.".to_owned(),
            }
    });
    let deadline = seeddesk_test_seal::hang_guard::deadline(TEST_GUARD);
    let bound = || seeddesk_test_seal::hang_guard::remaining(deadline);
    assert!(clock.still_waiting_on(WATCHER_RESTART, &bound));
    assert!(started_rx.try_recv().is_err());

    clock.advance(Duration::from_secs(1));
    let (conn3, peer3) = started_rx.recv_timeout(TEST_GUARD).unwrap();
    assert_eq!(conn3, 3);
    assert_eq!(
        mailbox.read(clock::behaviour()).coverage,
        CameraCoverage::Unavailable {
            reason: "The camera watcher stopped. SeedDesk is starting it again.".to_owned(),
        }
    );

    drop(peer3);
    assert!(clock.still_waiting_on(WATCHER_RESTART, &bound));
    worker.refresh();
    let (conn4, peer4) = started_rx.recv_timeout(TEST_GUARD).unwrap();
    assert_eq!(conn4, 4);
    assert_eq!(
        mailbox.read(clock::behaviour()).coverage,
        CameraCoverage::Syncing
    );

    worker.refresh();
    let (conn5, mut peer5) = started_rx.recv_timeout(TEST_GUARD).unwrap();
    assert_eq!(conn5, 5);
    drop(peer4);
    wait_mailbox(&mailbox, |held| {
        held.latest.coverage == CameraCoverage::Observed
            && held.latest.server
                == Some(CameraServer {
                    connection: 5,
                    cookie: 42,
                })
    });

    // Attempt 5 is covered so refresh is ignored and the next report arrives; refresh sits ahead of
    // stdout in the wait, so it is handled first.
    worker.refresh();
    io::Write::write_all(&mut peer5, b"go\n").unwrap();
    wait_mailbox(&mailbox, |held| {
        held.latest.server
            == Some(CameraServer {
                connection: 5,
                cookie: 99,
            })
    });
    assert!(started_rx.try_recv().is_err());
    drop(worker);
    assert!(started_rx.try_recv().is_err());
}

#[test]
fn watcher_connect_failure_publishes_not_running_reason_without_spawning() {
    seeddesk_test_seal::seal_test!();
    let clock_dir = tempfile::tempdir().unwrap();
    let clock = seeddesk_core::clock::harness::HarnessClock::install(clock_dir.path());
    let mailbox = Arc::new(Mailbox::new());
    let spawned = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let spawned_flag = Arc::clone(&spawned);

    let worker = watcher::start_with(
        Arc::clone(&mailbox),
        || Err(io::Error::from(io::ErrorKind::NotFound)),
        move |_| {
            spawned_flag.store(true, std::sync::atomic::Ordering::SeqCst);
            stand_in_watcher(String::new())
        },
    )
    .unwrap();

    let deadline = seeddesk_test_seal::hang_guard::deadline(TEST_GUARD);
    let bound = || seeddesk_test_seal::hang_guard::remaining(deadline);
    assert!(clock.still_waiting_on(WATCHER_RESTART, &bound));
    assert!(!spawned.load(std::sync::atomic::Ordering::SeqCst));
    assert_eq!(
        mailbox.read(clock::behaviour()).coverage,
        CameraCoverage::Unavailable {
            reason:
                "The media server is not running. SeedDesk keeps trying; Check again tries now."
                    .to_owned(),
        }
    );
    drop(worker);
}

#[test]
fn terminal_lifetime_cancels_and_joins_camera_watcher_and_reaps_process() {
    seeddesk_test_seal::seal_test!();
    let _fixture = stand_in(CameraSnapshot::default());
    let host = FIXTURE.with(|held| held.borrow().as_ref().unwrap().clone());
    let (peer_tx, peer_rx) = mpsc::channel();
    let worker = watcher::start_with(
        Arc::clone(&host.mailbox),
        move || {
            let (child_end, test_end) = UnixStream::pair()?;
            let _ = peer_tx.send(test_end);
            Ok(child_end)
        },
        |connection| {
            let mut command = Command::new("/bin/sh");
            command.args([
                "-c",
                concat!(
                    "printf '{\"Seen\":{\"snapshot\":{\"coverage\":\"Observed\",",
                    "\"server\":{\"connection\":%s,\"cookie\":1},",
                    "\"running\":[{\"identity\":{\"connection\":%s,\"global_id\":1,",
                    "\"incarnation\":1,\"object_serial\":null},",
                    "\"owner\":{\"client_id\":null,\"application_id\":null,",
                    "\"application_name\":null,\"process_id\":%d},",
                    "\"device_id\":null,\"name\":null,\"description\":null}],",
                    "\"unreadable_nodes\":0,\"recent\":false,",
                    "\"microphones\":{\"recording\":0,\"recording_recent\":false,\"unlisted\":0,\"unlisted_recent\":false}},",
                    "\"started\":false,\"microphone_starts\":{\"recording\":false,\"unlisted\":false}}}\\n' ",
                    "\"$1\" \"$1\" \"$$\"; while IFS= read -r _; do :; done"
                ),
                "sh",
                &connection.to_string(),
            ]);
            command
        },
    )
    .unwrap();
    *host.worker.lock().unwrap() = Some(worker);
    let _peer = peer_rx.recv_timeout(TEST_GUARD).unwrap();
    wait_mailbox(&host.mailbox, |held| held.latest.running.len() == 1);
    let pid = host.mailbox.read(clock::behaviour()).running[0]
        .owner
        .process_id
        .expect("watcher reported its own pid") as libc::pid_t;
    // SAFETY: kill(..., 0) only probes whether pid exists.
    assert_eq!(unsafe { libc::kill(pid, 0) }, 0);
    assert!(host.can_refresh());

    drop(Lifetime);
    assert!(!host.can_refresh());
    assert!(host.worker.lock().unwrap().is_none());
    // SAFETY: kill(..., 0) returns ESRCH only once the child is dead and reaped.
    assert_eq!(unsafe { libc::kill(pid, 0) }, -1);
    assert_eq!(io::Error::last_os_error().raw_os_error(), Some(libc::ESRCH));
    // Repeated terminal cleanup is harmless and does not start another watcher.
    drop(Lifetime);
}

#[test]
fn watcher_wait_error_publishes_unavailable_and_enters_restart_pause() {
    seeddesk_test_seal::seal_test!();
    let clock_dir = tempfile::tempdir().unwrap();
    let clock = seeddesk_core::clock::harness::HarnessClock::install(clock_dir.path());
    let mailbox = Arc::new(Mailbox::new());
    let fail_trigger = Arc::new(seeddesk_wait::Wake::new().unwrap());
    let wait_trigger = Arc::clone(&fail_trigger);
    let (started_tx, started_rx) = mpsc::channel();
    let mut connect_attempts = 0u32;

    let worker = watcher::start_with_wait(
        Arc::clone(&mailbox),
        move || {
            connect_attempts += 1;
            // Fail once up front so the next failure after an Observed report
            // hits the 1 s restart pause instead of retrying immediately.
            if connect_attempts == 1 {
                return Err(io::Error::from(io::ErrorKind::NotFound));
            }
            let (child_end, test_end) = UnixStream::pair()?;
            let _ = started_tx.send(test_end);
            Ok(child_end)
        },
        move |connection| {
            let running = if connection == 1 {
                vec![RunningCameraNode {
                    identity: CameraNodeIdentity {
                        connection,
                        global_id: 7,
                        incarnation: 1,
                        object_serial: Some(77),
                    },
                    owner: CameraOwner::default(),
                    device_id: None,
                    name: Some("cam".to_owned()),
                    description: None,
                }]
            } else {
                Vec::new()
            };
            stand_in_watcher(json_line(&Report::Seen {
                snapshot: observed_snapshot(connection, running),
                started: false,
                microphone_starts: MicrophoneStarts::default(),
            }))
        },
        move |fds| {
            use std::os::fd::AsFd;
            let mut polled = fds.to_vec();
            polled.push((wait_trigger.as_fd(), seeddesk_wait::Interest::Readable));
            match seeddesk_wait::first_readiness(&polled, &seeddesk_wait::Forever)? {
                Some((index, _)) if index == fds.len() => {
                    let _ = wait_trigger.clear();
                    Err(io::Error::other("injected watcher wait failure"))
                }
                other => Ok(other),
            }
        },
    )
    .unwrap();

    let _peer1 = started_rx.recv_timeout(TEST_GUARD).unwrap();
    wait_mailbox(&mailbox, |held| {
        held.latest.covered() && held.latest.running.len() == 1
    });

    fail_trigger.wake().unwrap();
    let deadline = seeddesk_test_seal::hang_guard::deadline(TEST_GUARD);
    let bound = || seeddesk_test_seal::hang_guard::remaining(deadline);
    assert!(clock.still_waiting_on(WATCHER_RESTART, &bound));

    let failed = mailbox.read(clock::behaviour());
    assert!(!failed.covered());
    assert!(failed.running.is_empty());
    assert!(!failed.recent);
    assert_eq!(
        failed.coverage,
        CameraCoverage::Unavailable {
            reason: "The camera watcher stopped. SeedDesk is starting it again.".to_owned(),
        }
    );
    assert!(worker.is_running());

    clock.advance(Duration::from_secs(1));
    let _peer2 = started_rx.recv_timeout(TEST_GUARD).unwrap();
    wait_mailbox(&mailbox, |held| {
        held.latest.covered() && held.latest.running.is_empty()
    });
    drop(worker);
}

fn node_props(media_class: Option<&str>, works_when_idle: bool) -> NodeProperties {
    NodeProperties {
        media_class: media_class.map(str::to_owned),
        works_when_idle,
        ..NodeProperties::default()
    }
}

#[test]
fn microphone_graph_counts_listed_unlisted_classes_stereo_and_pro_audio() {
    let mut graph = Graph::new(1);
    graph.server(10);
    let mic = graph.add(1, node_props(Some("Audio/Source"), false));
    graph.info(mic, Some(3), None);
    let reader = graph.add(2, node_props(Some("Stream/Input/Audio"), false));
    graph.info(reader, Some(3), None);
    graph.link(100, 1, 2);
    graph.set_synced(true);
    assert_eq!(
        graph.snapshot().microphones,
        MicrophoneUse {
            recording: 1,
            unlisted: 0,
            ..MicrophoneUse::default()
        }
    );
    // Two links of one stereo stream still count as one recording.
    graph.link(101, 1, 2);
    assert_eq!(graph.snapshot().microphones.recording, 1);
    assert_eq!(graph.snapshot().microphones.unlisted, 0);
    graph.info(reader, Some(2), None);
    assert_eq!(graph.snapshot().microphones, MicrophoneUse::default());

    for reader_class in [
        Some("Stream/Input/Audio/Internal"),
        None,
        Some("Audio/Sink"),
    ] {
        let mut graph = Graph::new(1);
        graph.server(10);
        let mic = graph.add(1, node_props(Some("Audio/Source"), false));
        let reader = graph.add(2, node_props(reader_class, false));
        graph.info(mic, Some(3), None);
        graph.info(reader, Some(3), None);
        graph.link(100, 1, 2);
        graph.set_synced(true);
        assert_eq!(
            graph.snapshot().microphones,
            MicrophoneUse {
                recording: 0,
                unlisted: 1,
                ..MicrophoneUse::default()
            },
            "reader class {reader_class:?}"
        );
        // A later NodeInfo claiming Stream/Input/Audio does not change the
        // registry class: it stays unlisted.
        graph.info(
            reader,
            None,
            Some(node_props(Some("Stream/Input/Audio"), false)),
        );
        assert_eq!(
            graph.snapshot().microphones,
            MicrophoneUse {
                recording: 0,
                unlisted: 1,
                ..MicrophoneUse::default()
            },
            "later info must not reclassify {reader_class:?}"
        );
        graph.info(reader, Some(2), None);
        assert_eq!(graph.snapshot().microphones, MicrophoneUse::default());
    }

    for (output_class, expected) in [
        ("Audio/Source/Virtual", 1),
        ("Audio/Source/Internal", 1),
        ("Audio/Duplex", 1),
        ("Audio/Sink", 0),
        ("Audio/Sourcery", 0),
    ] {
        let mut graph = Graph::new(1);
        graph.server(10);
        let output = graph.add(1, node_props(Some(output_class), false));
        let reader = graph.add(2, node_props(Some("Stream/Input/Audio"), false));
        graph.info(output, Some(3), None);
        graph.info(reader, Some(3), None);
        graph.link(100, 1, 2);
        graph.set_synced(true);
        assert_eq!(
            graph.snapshot().microphones.recording,
            expected,
            "output class {output_class}"
        );
    }

    // Running microphone with no link (playback on a Pro Audio card): nothing.
    let mut graph = Graph::new(1);
    graph.server(10);
    let mic = graph.add(1, node_props(Some("Audio/Source"), false));
    graph.info(mic, Some(3), None);
    graph.set_synced(true);
    assert_eq!(graph.snapshot().microphones, MicrophoneUse::default());
}

#[test]
fn microphone_graph_idle_ends_respect_pause_on_idle_and_stickiness() {
    assert!(!parses_works_when_idle(None));
    assert!(!parses_works_when_idle(Some("true")));
    assert!(!parses_works_when_idle(Some("1")));
    assert!(parses_works_when_idle(Some("false")));
    assert!(parses_works_when_idle(Some("no")));
    assert!(parses_works_when_idle(Some("0")));

    for (reader_class, expected_recording, expected_unlisted) in [
        (Some("Stream/Input/Audio"), 1, 0),
        (Some("Stream/Input/Audio/Internal"), 0, 1),
    ] {
        let mut graph = Graph::new(1);
        graph.server(10);
        let mic = graph.add(1, node_props(Some("Audio/Source"), false));
        let reader = graph.add(2, node_props(reader_class, false));
        graph.link(100, 1, 2);
        graph.info(
            mic,
            Some(2),
            Some(node_props(None, parses_works_when_idle(Some("false")))),
        );
        graph.info(
            reader,
            Some(2),
            Some(node_props(None, parses_works_when_idle(Some("false")))),
        );
        graph.set_synced(true);
        assert_eq!(
            graph.snapshot().microphones,
            MicrophoneUse {
                recording: expected_recording,
                unlisted: expected_unlisted,
                ..MicrophoneUse::default()
            }
        );

        // Later NodeInfo setting node.pause-on-idle=true never turns it back off.
        graph.info(
            mic,
            None,
            Some(node_props(None, parses_works_when_idle(Some("true")))),
        );
        graph.info(
            reader,
            None,
            Some(node_props(None, parses_works_when_idle(Some("true")))),
        );
        assert_eq!(
            graph.snapshot().microphones,
            MicrophoneUse {
                recording: expected_recording,
                unlisted: expected_unlisted,
                ..MicrophoneUse::default()
            }
        );

        // Either end at state 1 (suspended): nothing.
        graph.info(reader, Some(1), None);
        assert_eq!(graph.snapshot().microphones, MicrophoneUse::default());
        graph.info(reader, Some(2), None);
        graph.info(mic, Some(1), None);
        assert_eq!(graph.snapshot().microphones, MicrophoneUse::default());
    }

    for value in [None, Some("true"), Some("1"), Some("no")] {
        let works_when_idle = parses_works_when_idle(value);
        let expected = usize::from(works_when_idle);

        let mut mic_end = Graph::new(1);
        mic_end.server(10);
        let mic = mic_end.add(1, node_props(Some("Audio/Source"), works_when_idle));
        let reader = mic_end.add(2, node_props(Some("Stream/Input/Audio"), true));
        mic_end.info(mic, Some(2), None);
        mic_end.info(reader, Some(2), None);
        mic_end.link(100, 1, 2);
        mic_end.set_synced(true);
        assert_eq!(
            mic_end.snapshot().microphones.recording,
            expected,
            "mic pause-on-idle={value:?}"
        );

        let mut reader_end = Graph::new(1);
        reader_end.server(10);
        let mic = reader_end.add(1, node_props(Some("Audio/Source"), true));
        let reader = reader_end.add(2, node_props(Some("Stream/Input/Audio"), works_when_idle));
        reader_end.info(mic, Some(2), None);
        reader_end.info(reader, Some(2), None);
        reader_end.link(100, 1, 2);
        reader_end.set_synced(true);
        assert_eq!(
            reader_end.snapshot().microphones.recording,
            expected,
            "reader pause-on-idle={value:?}"
        );
    }
}

#[test]
fn microphone_graph_unknown_readers_and_vanished_links() {
    for reader_present in [false, true] {
        let mut graph = Graph::new(1);
        graph.server(10);
        let mic = graph.add(1, node_props(Some("Audio/Source"), false));
        graph.info(mic, Some(3), None);
        if reader_present {
            graph.add(2, node_props(Some("Stream/Input/Audio"), false));
        }
        graph.link(100, 1, 2);
        assert_eq!(graph.snapshot().microphones, MicrophoneUse::default());
        assert!(!graph.take_microphone_starts().any());

        graph.set_synced(true);
        assert_eq!(
            graph.snapshot().microphones,
            MicrophoneUse {
                recording: 0,
                unlisted: 1,
                ..MicrophoneUse::default()
            }
        );
        assert_eq!(
            graph.take_microphone_starts(),
            MicrophoneStarts {
                recording: false,
                unlisted: true,
            }
        );
    }

    let mut graph = Graph::new(1);
    graph.server(10);
    let mic = graph.add(1, node_props(Some("Audio/Source"), false));
    graph.info(mic, Some(3), None);
    let _reader = graph.add(2, node_props(Some("Stream/Input/Audio"), false));
    graph.link(100, 1, 2);
    assert!(graph.remove_global(100));
    assert_eq!(graph.snapshot().microphones, MicrophoneUse::default());
    assert_eq!(
        graph.take_microphone_starts(),
        MicrophoneStarts {
            recording: false,
            unlisted: true,
        }
    );

    let mut graph = Graph::new(1);
    graph.server(10);
    let mic = graph.add(1, node_props(Some("Audio/Source"), false));
    graph.info(mic, Some(3), None);
    let reader = graph.add(2, node_props(Some("Stream/Input/Audio"), false));
    graph.link(100, 1, 2);
    graph.remove(reader);
    assert_eq!(graph.snapshot().microphones, MicrophoneUse::default());
    assert_eq!(
        graph.take_microphone_starts(),
        MicrophoneStarts {
            recording: false,
            unlisted: true,
        }
    );

    let mut graph = Graph::new(1);
    graph.server(10);
    let mic = graph.add(1, node_props(Some("Audio/Source"), true));
    graph.info(mic, Some(1), None);
    let _reader = graph.add(2, node_props(Some("Stream/Input/Audio"), false));
    graph.link(100, 1, 2);
    assert!(graph.remove_global(100));
    assert_eq!(graph.snapshot().microphones, MicrophoneUse::default());
    assert!(!graph.take_microphone_starts().any());

    // A reader that was told a non-working state and then lost its proxy
    // before removal is not an untold reader.
    let mut graph = Graph::new(1);
    graph.server(10);
    let mic = graph.add(1, node_props(Some("Audio/Source"), false));
    graph.info(mic, Some(3), None);
    let reader = graph.add(2, node_props(Some("Stream/Input/Audio"), false));
    graph.info(reader, Some(1), None);
    graph.link(100, 1, 2);
    graph.unreadable(reader);
    assert!(graph.remove_global(100));
    assert!(!graph.take_microphone_starts().any());
}

#[test]
fn microphone_graph_starts_stand_in_and_removals() {
    let mut graph = Graph::new(1);
    graph.server(10);
    let mic = graph.add(1, node_props(Some("Audio/Source"), false));
    let reader = graph.add(2, node_props(Some("Stream/Input/Audio"), false));
    graph.info(mic, Some(3), None);
    graph.link(100, 1, 2);
    graph.set_synced(true);
    graph.info(reader, Some(2), None);
    let _ = graph.take_microphone_starts();

    graph.info(reader, Some(3), None);
    graph.info(reader, Some(2), None);
    assert_eq!(graph.snapshot().microphones, MicrophoneUse::default());
    assert_eq!(
        graph.take_microphone_starts(),
        MicrophoneStarts {
            recording: true,
            unlisted: false,
        }
    );

    // Start through a stand-in sets both flags (also when unlisted arrives
    // after recording is already non-empty).
    let mut graph = Graph::new(1);
    graph.server(10);
    let hidden_mic = graph.add(1, node_props(Some("Audio/Source/Internal"), false));
    let stand_in_mic = graph.add(2, node_props(Some("Audio/Source"), false));
    let stream = graph.add(3, node_props(Some("Stream/Input/Audio"), false));
    graph.info(hidden_mic, Some(3), None);
    graph.info(stand_in_mic, Some(3), None);
    graph.info(stream, Some(3), None);
    graph.set_synced(true);
    let _ = graph.take_microphone_starts();

    // First the stream links to the stand-in (recording), then the stand-in
    // links to the hidden mic (unlisted): red is refreshed along with amber.
    graph.link(100, 2, 3);
    assert_eq!(
        graph.take_microphone_starts(),
        MicrophoneStarts {
            recording: true,
            unlisted: false,
        }
    );
    graph.link(101, 1, 2);
    assert_eq!(
        graph.take_microphone_starts(),
        MicrophoneStarts {
            recording: true,
            unlisted: true,
        }
    );
    assert_eq!(
        graph.snapshot().microphones,
        MicrophoneUse {
            recording: 1,
            unlisted: 1,
            ..MicrophoneUse::default()
        }
    );

    for end_kind in ["link", "reader", "mic", "server"] {
        let mut graph = Graph::new(1);
        graph.server(10);
        let mic = graph.add(1, node_props(Some("Audio/Source"), false));
        let reader = graph.add(2, node_props(Some("Stream/Input/Audio"), false));
        graph.info(mic, Some(3), None);
        graph.info(reader, Some(3), None);
        graph.link(100, 1, 2);
        graph.set_synced(true);
        assert_eq!(graph.snapshot().microphones.recording, 1);
        let _ = graph.take_microphone_starts();

        match end_kind {
            "link" => assert!(graph.remove_global(100)),
            "reader" => graph.remove(reader),
            "mic" => graph.remove(mic),
            "server" => graph.server(11),
            _ => unreachable!(),
        }
        assert_eq!(
            graph.snapshot().microphones,
            MicrophoneUse::default(),
            "ending via {end_kind}"
        );
        assert!(!graph.take_microphone_starts().any());
    }
}

#[test]
fn output_plan_prints_equal_snapshot_on_microphone_start() {
    let mut graph = Graph::new(1);
    let mut plan = OutputPlan::default();
    graph.server(42);
    let mic = graph.add(1, node_props(Some("Audio/Source"), false));
    let reader = graph.add(2, node_props(Some("Stream/Input/Audio"), false));
    graph.info(mic, Some(3), None);
    graph.info(reader, Some(2), None);
    graph.link(100, 1, 2);
    graph.set_synced(true);
    assert_eq!(plan.round(&mut graph, None).len(), 1);
    assert!(plan.round(&mut graph, None).is_empty());

    graph.info(reader, Some(3), None);
    graph.info(reader, Some(2), None);
    let reports = plan.round(&mut graph, None);
    assert_eq!(reports.len(), 1);
    assert!(matches!(
        &reports[0],
        Report::Seen {
            snapshot,
            started: false,
            microphone_starts: MicrophoneStarts {
                recording: true,
                unlisted: false,
            },
        } if snapshot.microphones == MicrophoneUse::default()
    ));
    assert!(plan.round(&mut graph, None).is_empty());
}

#[test]
fn mailbox_holds_microphone_starts_until_three_seconds_old_and_read_once() {
    let mailbox = Mailbox::new();
    let t0 = clock::behaviour();

    let mut with_counts = observed_snapshot(1, Vec::new());
    with_counts.microphones = MicrophoneUse {
        recording: 2,
        recording_recent: false,
        unlisted: 1,
        unlisted_recent: false,
    };
    mailbox.publish(
        with_counts,
        false,
        MicrophoneStarts {
            recording: true,
            unlisted: true,
        },
        t0,
    );

    let read0 = mailbox.read(t0);
    assert_eq!(read0.microphones.recording, 2);
    assert_eq!(read0.microphones.unlisted, 1);
    assert!(read0.microphones.recording_recent);
    assert!(read0.microphones.unlisted_recent);

    mailbox.publish(
        observed_snapshot(1, Vec::new()),
        false,
        MicrophoneStarts::default(),
        t0 + Duration::from_millis(500),
    );
    let read_before = mailbox.read(t0 + RECENT_START - Duration::from_micros(1));
    assert_eq!(read_before.microphones.recording, 0);
    assert_eq!(read_before.microphones.unlisted, 0);
    assert!(read_before.microphones.recording_recent);
    assert!(read_before.microphones.unlisted_recent);

    let read_at = mailbox.read(t0 + RECENT_START);
    assert!(!read_at.microphones.recording_recent);
    assert!(!read_at.microphones.unlisted_recent);

    let t1 = t0 + Duration::from_secs(10);
    mailbox.publish(
        observed_snapshot(1, Vec::new()),
        false,
        MicrophoneStarts {
            recording: true,
            unlisted: false,
        },
        t1,
    );
    let late = t1 + Duration::from_secs(20);
    let late1 = mailbox.read(late);
    assert!(late1.microphones.recording_recent);
    assert!(!late1.microphones.unlisted_recent);
    let late2 = mailbox.read(late);
    assert!(!late2.microphones.recording_recent);

    let t2 = late + Duration::from_secs(1);
    mailbox.publish(
        observed_snapshot(1, Vec::new()),
        false,
        MicrophoneStarts {
            recording: false,
            unlisted: true,
        },
        t2,
    );
    assert!(mailbox.read(t2).microphones.unlisted_recent);
    let t3 = t2 + Duration::from_secs(2);
    mailbox.publish(
        observed_snapshot(1, Vec::new()),
        false,
        MicrophoneStarts {
            recording: false,
            unlisted: true,
        },
        t3,
    );
    mailbox.publish(
        CameraSnapshot {
            coverage: CameraCoverage::Unavailable {
                reason: "lost".to_owned(),
            },
            ..CameraSnapshot::default()
        },
        false,
        MicrophoneStarts::default(),
        t3 + Duration::from_millis(100),
    );
    let unavailable = mailbox.read(t3 + RECENT_START - Duration::from_micros(1));
    assert!(matches!(
        unavailable.coverage,
        CameraCoverage::Unavailable { .. }
    ));
    assert!(unavailable.microphones.unlisted_recent);
    assert!(!mailbox.read(t3 + RECENT_START).microphones.unlisted_recent);
}
