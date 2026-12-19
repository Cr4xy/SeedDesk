use super::*;

fn session(index: u64, observed: u64) -> Session {
    Session {
        account_uid: None,
        boot_id: "1".repeat(32),
        invocation_id: format!("{index:032x}"),
        broker_pid: 100 + index as u32,
        broker_start_ticks: 50,
        started: Moment {
            unix_ms: observed - 1,
            monotonic_us: 100,
        },
        observed: Moment {
            unix_ms: observed,
            monotonic_us: 200,
        },
        login: None,
        ended: true,
        executables_complete: true,
        executables: vec![Executable {
            path: format!(
                "{}/generation-{index}/seeddesk-mutator",
                crate::locations::ACTIVE_APPLICATIONS_DIRECTORY
            ),
            device: 1,
            inode: 2,
            observed: Moment {
                unix_ms: observed - 1,
                monotonic_us: 100,
            },
        }],
    }
}

#[test]
fn retention_is_thirty_days_and_also_bounded_by_sessions_and_executables() {
    let now = RETENTION_MS + 100;
    let mut ledger = Ledger {
        schema: 1,
        sessions: vec![session(1, 99), session(2, 100), session(3, now)],
    };
    ledger.retain(now);
    assert_eq!(
        ledger
            .sessions
            .iter()
            .map(|s| s.invocation_id.clone())
            .collect::<Vec<_>>(),
        [format!("{:032x}", 2), format!("{:032x}", 3)]
    );
    ledger.sessions = (1..=MAX_SESSIONS as u64 + 3)
        .map(|i| session(i, now + i))
        .collect();
    ledger.retain(now);
    assert_eq!(ledger.sessions.len(), MAX_SESSIONS);
    assert_eq!(ledger.sessions[0].invocation_id, format!("{:032x}", 4));

    ledger.sessions = (1..=40)
        .map(|i| {
            let mut s = session(i, now + i);
            s.executables = (1..=MAX_EXECUTABLES)
                .map(|n| Executable {
                    path: format!(
                        "{}/generation-{i}/program-{n}",
                        crate::locations::ACTIVE_APPLICATIONS_DIRECTORY
                    ),
                    inode: n as u64,
                    ..s.executables[0].clone()
                })
                .collect();
            s
        })
        .collect();
    ledger.retain(now);
    assert_eq!(
        ledger.sessions.len(),
        MAX_TOTAL_EXECUTABLES / MAX_EXECUTABLES
    );
    ledger.validate().unwrap();
    assert!(serde_json::to_vec(&ledger).unwrap().len() <= MAX_BYTES);
    for s in &mut ledger.sessions {
        for (index, exe) in s.executables.iter_mut().enumerate() {
            let prefix = format!(
                "{}/generation-{}/{index}-",
                crate::locations::ACTIVE_APPLICATIONS_DIRECTORY,
                s.broker_pid
            );
            exe.path = format!("{prefix}{}", "x".repeat(MAX_PATH_BYTES - prefix.len()));
        }
    }
    assert!(serde_json::to_vec(&ledger).unwrap().len() > MAX_BYTES);
    ledger.retain(now);
    ledger.validate().unwrap();
    assert!(ledger.sessions.len() < MAX_TOTAL_EXECUTABLES / MAX_EXECUTABLES);
    assert!(serde_json::to_vec(&ledger).unwrap().len() <= MAX_BYTES);
}

#[test]
fn new_executable_copies_are_kept_at_the_bound_and_reused_paths_lose_provenance() {
    let mut s = session(1, 100);
    let mut first = s.executables[0].clone();
    first.path = format!(
        "{}/generation-initial/seeddesk-mutator",
        crate::locations::ACTIVE_APPLICATIONS_DIRECTORY
    );
    s.executables[0] = first.clone();
    for index in 1..=MAX_EXECUTABLES {
        s.observe_executable(Executable {
            path: format!(
                "{}/generation-{index}/seeddesk-mutator",
                crate::locations::ACTIVE_APPLICATIONS_DIRECTORY
            ),
            inode: index as u64 + 2,
            ..first.clone()
        });
    }
    assert_eq!(s.executables.len(), MAX_EXECUTABLES);
    assert!(!s.executables_complete);
    assert!(s
        .executables
        .last()
        .unwrap()
        .path
        .contains(&format!("generation-{MAX_EXECUTABLES}")));
    let mut reused = s.executables[0].clone();
    reused.inode += 1;
    let path = reused.path.clone();
    s.observe_executable(reused);
    assert!(s.executables.iter().all(|exe| exe.path != path));
}

#[test]
fn inconsistent_duplicate_and_unbounded_records_grant_no_provenance() {
    let valid = Ledger {
        schema: 1,
        sessions: vec![session(1, 100)],
    };
    assert_eq!(
        Ledger::decode(&serde_json::to_vec(&valid).unwrap())
            .unwrap()
            .sessions,
        valid.sessions
    );
    for mutate in [
        |s: &mut Session| s.boot_id = "not-a-boot".into(),
        |s: &mut Session| s.broker_start_ticks = 0,
        |s: &mut Session| s.observed.monotonic_us = 99,
        |s: &mut Session| s.executables[0].path = "/home/fixture/seeddesk-mutator".into(),
        |s: &mut Session| {
            s.executables[0].path = format!(
                "{}/../user/seeddesk-mutator",
                crate::locations::ACTIVE_APPLICATIONS_DIRECTORY
            )
        },
        |s: &mut Session| s.executables[0].observed.monotonic_us = 201,
        |s: &mut Session| s.executables[0].inode = 0,
    ] {
        let mut invalid = valid.clone();
        mutate(&mut invalid.sessions[0]);
        assert!(Ledger::decode(&serde_json::to_vec(&invalid).unwrap()).is_err());
    }
    let mut invalid = valid.clone();
    invalid.sessions.push(invalid.sessions[0].clone());
    assert!(invalid.validate().is_err());
    invalid.sessions[1].invocation_id = "2".repeat(32);
    assert!(
        invalid.validate().is_err(),
        "overlapping lifetimes of a reused PID"
    );
    assert!(Ledger::decode(br#"{"schema":1,"sessions":[],"unknown":true}"#).is_err());
    assert!(Ledger::decode(&vec![b' '; MAX_BYTES + 1]).is_err());
}

#[test]
fn missing_corrupt_writable_or_symlink_ledgers_are_uncovered() {
    let temp = tempfile::tempdir().unwrap();
    let directory = temp.path().join("provenance");
    fs::DirBuilder::new()
        .mode(0o755)
        .create(&directory)
        .unwrap();
    let owner = |uid| uid == unsafe { libc::geteuid() };
    assert!(read_at(&directory, owner).is_err());
    let path = directory.join(FILE);
    seeddesk_atomic_file::write(&path, "corrupt").unwrap();
    assert!(read_at(&directory, owner).is_err());
    let ledger = Ledger {
        schema: 1,
        sessions: vec![session(1, 100)],
    };
    seeddesk_atomic_file::write(&path, serde_json::to_vec(&ledger).unwrap()).unwrap();
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    assert_eq!(
        read_at(&directory, owner).unwrap().sessions,
        ledger.sessions
    );
    assert!(
        read_at(&directory, |_| false).is_err(),
        "a foreign owner cannot grant coverage"
    );
    fs::set_permissions(&path, fs::Permissions::from_mode(0o666)).unwrap();
    assert!(read_at(&directory, owner).is_err());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o777)).unwrap();
    assert!(read_at(&directory, owner).is_err());
    fs::set_permissions(&directory, fs::Permissions::from_mode(0o755)).unwrap();
    fs::rename(&path, directory.join("other")).unwrap();
    std::os::unix::fs::symlink("other", &path).unwrap();
    assert!(read_at(&directory, owner).is_err());
}

#[test]
fn application_copies_do_not_consume_the_mutator_copy_budget() {
    let mut s = session(1, 100);
    let original = s.executables[0].clone();
    for index in 0..MAX_EXECUTABLES * 2 {
        s.observe_executable(Executable {
            path: format!(
                "{}/generation-{index}/fixture-app",
                crate::locations::ACTIVE_APPLICATIONS_DIRECTORY
            ),
            inode: index as u64 + 3,
            ..original.clone()
        });
    }
    assert_eq!(s.executables, vec![original]);
    assert!(s.executables_complete);
}

#[test]
fn wall_clock_steps_do_not_invalidate_a_monotonic_lifetime() {
    let mut s = session(1, 1000);
    s.observed.unix_ms = 900;
    s.executables[0].observed.unix_ms = 1100;
    let ledger = Ledger {
        schema: 1,
        sessions: vec![s],
    };
    let decoded = Ledger::decode(&serde_json::to_vec(&ledger).unwrap()).unwrap();
    assert_eq!(decoded.sessions[0].wall_bounds(), (900, 1100));
    let mut invalid = ledger;
    invalid.sessions[0].observed.monotonic_us = 99;
    assert!(
        invalid.validate().is_err(),
        "monotonic order remains required"
    );
}

#[test]
fn queued_copy_identity_survives_discarding_the_prepared_registry() {
    let registry = tempfile::tempdir().unwrap();
    let path = registry.path().join("seeddesk-mutator");
    seeddesk_atomic_file::write(&path, b"fixture copy").unwrap();
    let metadata = fs::metadata(&path).unwrap();
    let mut s = session(1, 100);
    s.executables.clear();
    let captured = Executable {
        path: format!(
            "{}/discarded-registry/seeddesk-mutator",
            crate::locations::ACTIVE_APPLICATIONS_DIRECTORY
        ),
        device: metadata.dev(),
        inode: metadata.ino(),
        observed: s.started,
    };
    let (sender, receiver) = mpsc::sync_channel(1);
    sender
        .try_send(Observation::Executable(captured.clone()))
        .ok()
        .unwrap();
    registry.close().unwrap();
    s.apply_observation(receiver.try_recv().unwrap());
    assert!(s.executables_complete);
    assert_eq!(s.executables, [captured]);
    Ledger {
        schema: 1,
        sessions: vec![s],
    }
    .validate()
    .unwrap();
}

#[test]
fn login_metadata_is_optional_for_old_records_and_strict_when_present() {
    let s = session(1, 100);
    let old = Ledger {
        schema: 1,
        sessions: vec![s.clone()],
    };
    let bytes = serde_json::to_vec(&old).unwrap();
    assert!(!String::from_utf8(bytes.clone()).unwrap().contains("login"));
    assert_eq!(Ledger::decode(&bytes).unwrap().sessions[0].login, None);
    for login in [
        Login {
            uid: 0,
            unit: "session-fixture.scope".into(),
            invocation_id: None,
        },
        Login {
            uid: 1000,
            unit: "other.service".into(),
            invocation_id: None,
        },
        Login {
            uid: 1000,
            unit: "session-../bad.scope".into(),
            invocation_id: None,
        },
        Login {
            uid: 1000,
            unit: "session-fixture.scope".into(),
            invocation_id: Some("bad".into()),
        },
    ] {
        let mut invalid = old.clone();
        invalid.sessions[0].login = Some(login);
        assert!(invalid.validate().is_err());
    }
}

#[test]
fn writer_admission_rejects_root_before_resolution_and_requires_the_same_account() {
    let root = writer_layout(0, || panic!("root must not resolve account storage"));
    assert!(root.unwrap_err().to_string().contains("non-root"));
    let home = tempfile::tempdir().unwrap();
    let account = crate::locations::RuntimeLocations::test_account(1000, home.path());
    assert_eq!(writer_layout(1000, || Ok(account)).unwrap().uid(), 1000);
    let other = crate::locations::RuntimeLocations::test_account(1001, home.path());
    assert!(writer_layout(1000, || Ok(other)).is_err());
}

#[test]
fn account_ledgers_keep_the_existing_bounds_and_refuse_foreign_or_writable_entries() {
    let home = tempfile::tempdir().unwrap();
    let uid = unsafe { libc::geteuid() };
    let layout = crate::locations::RuntimeLocations::test_account(uid, home.path());
    let mut recorded = session(1, 2_000);
    recorded.account_uid = Some(uid);
    recorded.executables[0].path = layout
        .resolve(crate::locations::ACTIVE_APPLICATIONS_DIRECTORY)
        .join("generation-1/seeddesk-mutator")
        .to_str()
        .unwrap()
        .to_owned();
    let mut ledger = Ledger {
        sessions: vec![recorded],
        ..Ledger::default()
    };
    publish_for_layout(&layout, &mut ledger, 2_000).unwrap();
    assert_eq!(
        serde_json::to_value(read_for_layout(&layout).unwrap()).unwrap(),
        serde_json::to_value(&ledger).unwrap()
    );
    let mut misplaced = ledger.clone();
    misplaced.sessions[0].executables = session(1, 2_000).executables;
    assert!(publish_for_layout(&layout, &mut misplaced, 2_000).is_err());
    let path = account_directory(&layout).join(FILE);
    assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o644)).unwrap();
    publish_for_layout(&layout, &mut ledger, 2_000).unwrap();
    assert_eq!(fs::metadata(&path).unwrap().mode() & 0o777, 0o600);
    fs::set_permissions(&path, fs::Permissions::from_mode(0o666)).unwrap();
    assert!(read_for_layout(&layout).is_err());
    fs::set_permissions(&path, fs::Permissions::from_mode(0o600)).unwrap();
    ledger.sessions[0].account_uid = Some(uid + 1);
    assert!(publish_for_layout(&layout, &mut ledger, 2_000).is_err());
    fs::remove_file(&path).unwrap();
    std::os::unix::fs::symlink(home.path(), &path).unwrap();
    assert!(read_for_layout(&layout).is_err());
}

#[test]
fn supervised_exit_finishes_only_its_matching_invocation_and_pid_once() {
    let mut active = session(1, 100);
    active.account_uid = Some(1000);
    active.ended = false;
    let mut ledger = Ledger {
        schema: 1,
        sessions: vec![active.clone()],
    };
    let now = Moment {
        unix_ms: 200,
        monotonic_us: 300,
    };
    assert!(!finish_supervised_invocation(
        &mut ledger,
        &"2".repeat(32),
        active.broker_pid,
        now
    ));
    assert!(!finish_supervised_invocation(
        &mut ledger,
        &active.invocation_id,
        active.broker_pid + 1,
        now
    ));
    assert!(!ledger.sessions[0].ended);
    assert_eq!(ledger.sessions[0].observed.unix_ms, 100);
    assert!(finish_supervised_invocation(
        &mut ledger,
        &active.invocation_id,
        active.broker_pid,
        now
    ));
    assert!(ledger.sessions[0].ended);
    assert_eq!(ledger.sessions[0].observed.unix_ms, 200);
    assert!(!finish_supervised_invocation(
        &mut ledger,
        &active.invocation_id,
        active.broker_pid,
        Moment {
            unix_ms: 400,
            monotonic_us: 500
        }
    ));
    assert_eq!(ledger.sessions[0].observed.unix_ms, 200);
}

#[test]
fn account_copy_identities_allow_registry_hard_links_but_require_owned_executables() {
    let home = tempfile::tempdir().unwrap();
    let uid = unsafe { libc::geteuid() };
    let layout = crate::locations::RuntimeLocations::test_account(uid, home.path());
    let generation = layout
        .resolve(crate::locations::ACTIVE_APPLICATIONS_DIRECTORY)
        .join("generation-fixture");
    fs::create_dir_all(&generation).unwrap();
    let copy = generation.join("seeddesk-mutator");
    seeddesk_atomic_file::write(&copy, b"executable fixture").unwrap();
    fs::set_permissions(&copy, fs::Permissions::from_mode(0o700)).unwrap();
    let observed = Moment {
        unix_ms: 1,
        monotonic_us: 2,
    };
    let first = executable_identity_for_layout(&layout, &copy, observed).unwrap();
    let link = generation.join("linked-seeddesk-mutator");
    fs::hard_link(&copy, &link).unwrap();
    let second = executable_identity_for_layout(&layout, &link, observed).unwrap();
    assert_eq!((first.device, first.inode), (second.device, second.inode));
    for mode in [0o600, 0o720, 0o702] {
        fs::set_permissions(&copy, fs::Permissions::from_mode(mode)).unwrap();
        assert!(executable_identity_for_layout(&layout, &copy, observed).is_err());
    }
    fs::set_permissions(&copy, fs::Permissions::from_mode(0o700)).unwrap();
    let symlink = generation.join("symlink");
    std::os::unix::fs::symlink(&copy, &symlink).unwrap();
    assert!(executable_identity_for_layout(&layout, &symlink, observed).is_err());
    let ancestor = generation.with_file_name("symlink-generation");
    std::os::unix::fs::symlink(&generation, &ancestor).unwrap();
    assert!(
        executable_identity_for_layout(&layout, &ancestor.join("seeddesk-mutator"), observed)
            .is_err()
    );
    assert!(executable_identity_for_layout(&layout, &generation, observed).is_err());
    assert!(
        executable_identity_for_layout(&layout, &home.path().join("outside"), observed).is_err()
    );
    let foreign =
        crate::locations::RuntimeLocations::test_account(uid.wrapping_add(1), home.path());
    assert!(executable_identity_for_layout(&foreign, &copy, observed).is_err());
    fs::remove_file(&ancestor).unwrap();
    fs::remove_dir_all(&generation).unwrap();
    assert_eq!(
        first.inode, second.inode,
        "captured identities survive discarded paths"
    );
}
