use super::*;

#[test]
fn a_refresh_that_never_left_the_window_holds_off_nothing() {
    let now = seeddesk_core::clock::behaviour();

    let hold = next_snapshot_refresh_hold(None, now, || true);
    assert_eq!(hold, Some(now + MANAGER_SNAPSHOT_REFRESH_HOLD));
    let mut started = false;
    assert_eq!(
        next_snapshot_refresh_hold(hold, now, || {
            started = true;
            true
        }),
        hold
    );
    assert!(!started, "a fetch already in flight is not made twice");

    // A fetch that never started leaves no hold: this window has nothing
    // coming, and suppressing the next request would leave every proposal
    // approved afterwards out of the snapshot the sidebar reads.
    assert_eq!(next_snapshot_refresh_hold(None, now, || false), None);

    // A fetch that answers nothing at all — refused while the manager is
    // busy, timed out, unwound — is bounded by the hold rather than
    // suppressing every later request for the window's whole life.
    let mut retried = false;
    let expired = now + MANAGER_SNAPSHOT_REFRESH_HOLD;
    assert_eq!(
        next_snapshot_refresh_hold(hold, expired, || {
            retried = true;
            true
        }),
        Some(expired + MANAGER_SNAPSHOT_REFRESH_HOLD)
    );
    assert!(retried, "an unanswered fetch is asked for again");
}

#[test]
fn a_snapshot_worker_releases_its_slot_however_it_ends() {
    let active = Arc::new(AtomicBool::new(true));
    let slot = SnapshotRefreshSlot(Arc::clone(&active));
    assert!(active.load(Ordering::Acquire));
    drop(slot);
    assert!(
        !active.load(Ordering::Acquire),
        "a fetch that ends without a snapshot is still a fetch that is over"
    );

    let unwound = Arc::new(AtomicBool::new(true));
    let claimed = Arc::clone(&unwound);
    let panicked = std::panic::catch_unwind(move || {
        let _slot = SnapshotRefreshSlot(claimed);
        panic!("the worker died");
    });
    assert!(panicked.is_err());
    assert!(!unwound.load(Ordering::Acquire));
}

#[test]
fn manager_restart_backoff_grows_to_a_bound_and_resets_after_contact() {
    let mut backoff = ManagerRestartBackoff::default();
    let delays = (0..7).map(|_| backoff.failure_delay()).collect::<Vec<_>>();
    assert_eq!(
        delays,
        vec![
            Duration::from_secs(1),
            Duration::from_secs(2),
            Duration::from_secs(4),
            Duration::from_secs(8),
            Duration::from_secs(16),
            Duration::from_secs(30),
            Duration::from_secs(30),
        ]
    );
    backoff.reset();
    assert_eq!(backoff.failure_delay(), MANAGER_RESTART_INITIAL_BACKOFF);
}

fn test_manager_owner(pid: u32, start_ticks: u64) -> ManagerOwnerIdentity {
    ManagerOwnerIdentity {
        schema: MANAGER_OWNER_RECORD_SCHEMA,
        uid: unsafe { libc::geteuid() },
        pid,
        process_group_id: i32::try_from(pid).unwrap(),
        start_ticks,
        executable_device: 11,
        executable_inode: 22,
        socket_path: PathBuf::from(format!("/tmp/manager-{pid}.sock")),
    }
}

#[test]
fn unowned_manager_decision_spawns_on_free_and_requires_one_exact_orphan() {
    let first = test_manager_owner(1001, 55);
    let replacement = test_manager_owner(1001, 56);
    let mut observed = None;
    let mut failures = 0;

    assert_eq!(
        decide_unowned_manager(
            ManagerOwnerStatus::Free {
                schema: MANAGER_OWNER_STATUS_SCHEMA,
            },
            &mut observed,
            &mut failures,
        ),
        UnownedManagerDecision::Spawn
    );
    for expected_failure in 1..MANAGER_HEALTH_FAILURE_LIMIT {
        assert_eq!(
            decide_unowned_manager(
                ManagerOwnerStatus::Owned {
                    schema: MANAGER_OWNER_STATUS_SCHEMA,
                    owner: first.clone(),
                },
                &mut observed,
                &mut failures,
            ),
            UnownedManagerDecision::Wait(first.clone())
        );
        assert_eq!(failures, expected_failure);
    }
    assert_eq!(
        decide_unowned_manager(
            ManagerOwnerStatus::Owned {
                schema: MANAGER_OWNER_STATUS_SCHEMA,
                owner: replacement.clone(),
            },
            &mut observed,
            &mut failures,
        ),
        UnownedManagerDecision::Wait(replacement.clone())
    );
    assert_eq!(failures, 1, "a recycled PID resets the health count");
    for _ in 1..MANAGER_HEALTH_FAILURE_LIMIT {
        let decision = decide_unowned_manager(
            ManagerOwnerStatus::Owned {
                schema: MANAGER_OWNER_STATUS_SCHEMA,
                owner: replacement.clone(),
            },
            &mut observed,
            &mut failures,
        );
        if failures == MANAGER_HEALTH_FAILURE_LIMIT {
            assert_eq!(
                decision,
                UnownedManagerDecision::Recover(replacement.clone())
            );
        }
    }
}

#[test]
fn manager_owner_json_requires_complete_versioned_identity() {
    let owner = test_manager_owner(1234, 9876);
    let encoded = serde_json::to_string(&ManagerOwnerStatus::Owned {
        schema: MANAGER_OWNER_STATUS_SCHEMA,
        owner: owner.clone(),
    })
    .unwrap();
    assert_eq!(
        serde_json::from_str::<ManagerOwnerStatus>(&encoded).unwrap(),
        ManagerOwnerStatus::Owned {
            schema: MANAGER_OWNER_STATUS_SCHEMA,
            owner,
        }
    );
    assert!(serde_json::from_str::<ManagerOwnerStatus>(
        r#"{"status":"owned","schema":1,"owner":{"schema":1,"pid":12}}"#
    )
    .is_err());
}

#[test]
fn initial_manager_start_failure_remains_retryable() {
    let mut adapter = MergeManagerAdapter::start(
        Some(Path::new("/definitely-missing-seeddesk-manager")),
        Path::new("/tmp"),
    );
    assert!(adapter.socket_path.is_none());
    assert!(adapter.child.is_none());
    let first_attempt = adapter
        .next_restart_at
        .expect("an available manager must be observed immediately");

    adapter.poll_lifecycle_at(first_attempt);
    finish_manager_lifecycle_task(&mut adapter, first_attempt);
    let first_retry = first_attempt + MANAGER_RESTART_INITIAL_BACKOFF;
    assert_eq!(adapter.next_restart_at, Some(first_retry));

    adapter.poll_lifecycle_at(first_retry);
    finish_manager_lifecycle_task(&mut adapter, first_retry);
    assert_eq!(
        adapter.next_restart_at,
        Some(first_retry + Duration::from_secs(2))
    );
    assert!(matches!(
        adapter.feed.try_iter().last().unwrap(),
        ManagerFeedMessage::Offline(detail)
            if detail.contains("retrying merge manager in 2 second(s)")
    ));
}

#[test]
fn manager_wait_errors_do_not_drop_an_unreaped_child_handle() {
    let directory = tempfile::tempdir().unwrap();
    let mut adapter = MergeManagerAdapter::start(None, directory.path());
    let child = Command::new("/bin/sh")
        .args(["-c", "exit 0"])
        .process_group(0)
        .spawn()
        .unwrap();
    let pid = i32::try_from(child.id()).unwrap();
    let mut status = 0;
    assert_eq!(unsafe { libc::waitpid(pid, &mut status, 0) }, pid);
    adapter.child = Some(child);

    let now = seeddesk_core::clock::behaviour();
    assert!(
        adapter.reap_exited_child(now),
        "ECHILD must enter bounded termination instead of dropping the handle"
    );
    assert!(adapter.child.is_none());
    assert!(adapter.lifecycle_pending.is_some());
    finish_manager_lifecycle_task(&mut adapter, now);
    assert!(adapter.lifecycle_pending.is_none());
    assert!(matches!(
        adapter.feed.try_iter().last(),
        Some(ManagerFeedMessage::Offline(detail))
            if detail.contains("inspect merge-manager process")
    ));
}

fn finish_manager_lifecycle_task(adapter: &mut MergeManagerAdapter, now: Instant) {
    // Must budget `MANAGER_ACTION_TIMEOUT` (child command) plus the loaded-process budget (min 8s);
    // neither bound nor an idle-host allowance alone covers both contracts.
    let deadline = seeddesk_test_seal::hang_guard::deadline(
        MANAGER_ACTION_TIMEOUT + TEST_LOADED_PROCESS_DEADLINE.max(Duration::from_secs(8)),
    );
    loop {
        adapter.poll_lifecycle_at(now);
        if adapter.lifecycle_pending.is_none() {
            return;
        }
        if seeddesk_test_seal::hang_guard::passed(deadline) {
            panic!("merge-manager lifecycle worker did not finish");
        }
        // The adapter announces none of what it waits for; step it again.
        thread::yield_now();
    }
}

#[test]
fn exited_manager_child_is_reaped_then_retried_after_backoff() {
    let (sender, feed) = mpsc::sync_channel(MAX_QUEUED_MANAGER_EVENTS);
    let mut child = Command::new("/bin/sh")
        .args(["-c", "exit 23"])
        .spawn()
        .unwrap();
    child.wait().unwrap();
    let now = seeddesk_core::clock::behaviour();
    let (lifecycle_sender, lifecycle_receiver) = mpsc::sync_channel(1);
    let mut adapter = MergeManagerAdapter {
        executable: Some(PathBuf::from("/definitely-missing-seeddesk-manager")),
        canonical_root: PathBuf::from("/tmp"),
        socket_path: None,
        feed_sender: sender,
        feed,
        child: Some(child),
        subscription_started: false,
        snapshot_refresh_active: Arc::new(AtomicBool::new(false)),
        next_restart_at: None,
        restart_backoff: ManagerRestartBackoff::default(),
        consecutive_health_failures: 0,
        orphan_owner: None,
        lifecycle_sender,
        lifecycle_receiver,
        lifecycle_pending: None,
        next_lifecycle_serial: 1,
    };

    adapter.poll_lifecycle_at(now);
    assert!(adapter.child.is_none());
    let first_retry = now + MANAGER_RESTART_INITIAL_BACKOFF;
    assert_eq!(adapter.next_restart_at, Some(first_retry));
    assert!(matches!(
        adapter.feed.try_recv().unwrap(),
        ManagerFeedMessage::Offline(detail)
            if detail.contains("exited with") && detail.contains("retrying")
    ));

    adapter.poll_lifecycle_at(now + Duration::from_millis(500));
    assert_eq!(adapter.next_restart_at, Some(first_retry));
    adapter.poll_lifecycle_at(first_retry);
    finish_manager_lifecycle_task(&mut adapter, first_retry);
    assert_eq!(
        adapter.next_restart_at,
        Some(first_retry + Duration::from_secs(2))
    );
    let second_feed = adapter.feed.try_recv().unwrap();
    assert!(
        matches!(
            &second_feed,
            ManagerFeedMessage::Offline(detail)
                if detail.contains("ask merge manager for its socket path")
                    && detail.contains("retrying merge manager in 2 second(s)")
        ),
        "unexpected second feed: {second_feed:?}"
    );
}

#[test]
fn healthy_existing_manager_contact_resets_restart_policy() {
    let temporary = tempfile::tempdir().unwrap();
    let (sender, feed) = mpsc::sync_channel(MAX_QUEUED_MANAGER_EVENTS);
    let (lifecycle_sender, lifecycle_receiver) = mpsc::sync_channel(1);
    let now = seeddesk_core::clock::behaviour();
    let mut adapter = MergeManagerAdapter {
        executable: Some(PathBuf::from("/bin/false")),
        canonical_root: temporary.path().to_path_buf(),
        socket_path: Some(temporary.path().join("manager.sock")),
        feed_sender: sender,
        feed,
        child: None,
        subscription_started: true,
        snapshot_refresh_active: Arc::new(AtomicBool::new(false)),
        next_restart_at: Some(now),
        restart_backoff: ManagerRestartBackoff {
            next_delay: Duration::from_secs(16),
        },
        consecutive_health_failures: 0,
        orphan_owner: None,
        lifecycle_sender,
        lifecycle_receiver,
        lifecycle_pending: None,
        next_lifecycle_serial: 1,
    };

    adapter.record_manager_contact(now);
    assert!(adapter.child.is_none());
    assert_eq!(
        adapter.next_restart_at,
        Some(now + MANAGER_HEALTH_CHECK_INTERVAL)
    );
    assert_eq!(
        adapter.restart_backoff.next_delay,
        MANAGER_RESTART_INITIAL_BACKOFF
    );
}

#[test]
fn unresponsive_owned_manager_is_killed_after_bounded_health_failures() {
    let temporary = tempfile::tempdir().unwrap();
    let (sender, feed) = mpsc::sync_channel(MAX_QUEUED_MANAGER_EVENTS);
    let child = Command::new("/bin/sh")
        .args(["-c", "exec sleep infinity"])
        .process_group(0)
        .spawn()
        .unwrap();
    let now = seeddesk_core::clock::behaviour();
    let (lifecycle_sender, lifecycle_receiver) = mpsc::sync_channel(1);
    let mut adapter = MergeManagerAdapter {
        executable: Some(PathBuf::from("/bin/false")),
        canonical_root: temporary.path().to_path_buf(),
        socket_path: Some(temporary.path().join("missing-manager.sock")),
        feed_sender: sender,
        feed,
        child: Some(child),
        subscription_started: true,
        snapshot_refresh_active: Arc::new(AtomicBool::new(false)),
        next_restart_at: Some(now),
        restart_backoff: ManagerRestartBackoff::default(),
        consecutive_health_failures: 0,
        orphan_owner: None,
        lifecycle_sender,
        lifecycle_receiver,
        lifecycle_pending: None,
        next_lifecycle_serial: 1,
    };

    adapter.poll_lifecycle_at(now);
    finish_manager_lifecycle_task(&mut adapter, now);
    assert!(adapter.child.is_some());
    assert_eq!(adapter.consecutive_health_failures, 1);
    adapter.poll_lifecycle_at(now + MANAGER_HEALTH_CHECK_INTERVAL);
    finish_manager_lifecycle_task(&mut adapter, now + MANAGER_HEALTH_CHECK_INTERVAL);
    assert!(adapter.child.is_some());
    assert_eq!(adapter.consecutive_health_failures, 2);
    let final_check = now + MANAGER_HEALTH_CHECK_INTERVAL.saturating_mul(2);
    adapter.poll_lifecycle_at(final_check);
    finish_manager_lifecycle_task(&mut adapter, final_check);
    assert!(adapter.child.is_none());
    assert_eq!(adapter.consecutive_health_failures, 0);
    assert_eq!(
        adapter.next_restart_at,
        Some(final_check + MANAGER_RESTART_INITIAL_BACKOFF)
    );
}
