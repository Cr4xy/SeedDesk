use super::server::UNIX_LISTENER_TEST_LOCK;
use super::*;

/// How long a fixture's responder thread may take to be scheduled and answer
/// on a loaded host. The production ping budget is a liveness deadline and is
/// deliberately far shorter; these tests judge the response, not the clock.
const OWNER_PING_TEST_TIMEOUT: Duration = Duration::from_secs(30);

#[test]
fn singleton_lock_is_repository_scoped_across_custom_state_directories() {
    let (repository, _base_oid) = initialize_repository();
    let first_state = repository.path().join("manager-state-one");
    let second_state = repository.path().join("manager-state-two");
    let first = resolve_paths(Some(repository.path()), Some(&first_state), None).unwrap();
    let second = resolve_paths(Some(repository.path()), Some(&second_state), None).unwrap();
    assert_eq!(first.lock_path, second.lock_path);
    assert_eq!(
        first.canonical_operation_lock_path,
        second.canonical_operation_lock_path
    );
    assert_ne!(first.socket_path, second.socket_path);
    let _owner = lock_instance(&first.lock_path, &first.socket_path).unwrap();
    let error = lock_instance(&second.lock_path, &second.socket_path).unwrap_err();
    assert!(format!("{error:#}").contains(&first.socket_path.display().to_string()));
}

#[test]
fn manager_state_and_lock_directories_reject_final_symlinks() {
    let (repository, _base_oid) = initialize_repository();
    let redirected = repository.path().join("redirected-manager-state");
    fs::create_dir(&redirected).unwrap();
    std::os::unix::fs::symlink(&redirected, repository.path().join(".git/seeddesk")).unwrap();
    let error = resolve_paths(Some(repository.path()), None, None).unwrap_err();
    assert!(format!("{error:#}").contains("must be a real directory"));
    fs::remove_file(repository.path().join(".git/seeddesk")).unwrap();

    fs::create_dir(repository.path().join(".git/seeddesk")).unwrap();
    let custom_state = repository.path().join("custom-manager-state");
    std::os::unix::fs::symlink(&redirected, &custom_state).unwrap();
    let error = resolve_paths(Some(repository.path()), Some(&custom_state), None).unwrap_err();
    assert!(format!("{error:#}").contains("must be a real directory"));
}

/// Control socket lives beside records rather than inside them because a chat's sandbox hides
/// records while any socket is present there. The first current manager holding the singleton lock
/// removes any socket left by an older layout, touching nothing else and never an explicitly
/// configured socket.
#[test]
fn a_current_manager_listens_apart_from_its_records_and_clears_an_older_socket() {
    let (repository, _base_oid) = initialize_repository();
    let paths = resolve_paths(Some(repository.path()), None, None).unwrap();
    assert_eq!(
        paths.control_directory,
        paths
            .git_common_directory
            .join("seeddesk/merge-manager-control")
    );
    assert_eq!(
        paths.socket_path,
        paths.control_directory.join(SOCKET_FILE_NAME)
    );
    assert!(!paths.socket_path.starts_with(&paths.state_directory));
    assert_eq!(
        fs::metadata(&paths.control_directory)
            .unwrap()
            .permissions()
            .mode()
            & 0o777,
        0o700
    );

    let older = paths.state_directory.join(SOCKET_FILE_NAME);
    // Dropping a listener leaves its path behind, as a crashed manager does.
    drop(UnixListener::bind(&older).unwrap());
    retire_socket_among_records(&paths).unwrap();
    assert!(
        fs::symlink_metadata(&older).is_err(),
        "a socket an older manager left among the records must be removed"
    );

    seeddesk_atomic_file::write(&older, "not a socket\n").unwrap();
    retire_socket_among_records(&paths).unwrap();
    assert_eq!(fs::read_to_string(&older).unwrap(), "not a socket\n");
    fs::remove_file(&older).unwrap();

    let explicit = resolve_paths(Some(repository.path()), None, Some(&older)).unwrap();
    let _own = UnixListener::bind(&older).unwrap();
    retire_socket_among_records(&explicit).unwrap();
    assert!(fs::symlink_metadata(&older)
        .unwrap()
        .file_type()
        .is_socket());
}

/// A checkout in a folder whose path alone is longer than a Unix socket
/// address can hold keeps its manager: the control socket's path is taken as
/// it is, the manager binds it there and its clients reach it.
#[test]
fn a_manager_below_a_long_checkout_path_listens_and_answers_there() {
    let _listener_guard = UNIX_LISTENER_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let (repository, _base_oid) = initialize_repository_at(
        tempfile::Builder::new()
            .prefix(&"a-deep-checkout-folder-".repeat(6))
            .tempdir()
            .unwrap(),
    );
    let paths = resolve_paths(Some(repository.path()), None, None).unwrap();
    assert!(
        paths.socket_path.as_os_str().len() > 108,
        "{}",
        paths.socket_path.display()
    );
    prepare_socket_path(&paths.socket_path).unwrap();
    let listener = seeddesk_core::unix_socket::bind(&paths.socket_path).unwrap();
    assert!(fs::symlink_metadata(&paths.socket_path)
        .unwrap()
        .file_type()
        .is_socket());
    let responder = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = String::new();
        BufReader::new(stream.try_clone().unwrap())
            .read_line(&mut request)
            .unwrap();
        assert_eq!(
            serde_json::from_str::<ManagerRequest>(&request).unwrap(),
            ManagerRequest::Ping
        );
        serde_json::to_writer(
            &mut stream,
            &ManagerResponse::Pong {
                protocol_version: MERGE_MANAGER_PROTOCOL_VERSION,
                manager_pid: std::process::id(),
                build_id: build_id().to_owned(),
            },
        )
        .unwrap();
        stream.write_all(b"\n").unwrap();
        stream.flush().unwrap();
    });
    bounded_owner_ping_with_timeout(&paths.socket_path, OWNER_PING_TEST_TIMEOUT).unwrap();
    responder.join().unwrap();
    prepare_socket_path(&paths.socket_path).unwrap();
    assert!(fs::symlink_metadata(&paths.socket_path).is_err());
}

#[test]
fn singleton_owner_record_is_json_and_free_lock_is_reported_immediately() {
    let directory = TempDir::new().unwrap();
    let lock_path = directory.path().join("manager.lock");
    let socket_path = directory.path().join("manager.sock");
    assert_eq!(
        inspect_instance_owner(&lock_path).unwrap(),
        OwnerStatusResponse::Free {
            schema: OWNER_STATUS_SCHEMA
        }
    );

    let _lock = lock_instance(&lock_path, &socket_path).unwrap();
    let OwnerStatusResponse::Owned { schema, owner } = inspect_instance_owner(&lock_path).unwrap()
    else {
        panic!("held singleton lock was reported free");
    };
    assert_eq!(schema, OWNER_STATUS_SCHEMA);
    assert_eq!(owner.schema, OWNER_RECORD_SCHEMA);
    assert_eq!(owner.pid, std::process::id());
    assert_eq!(owner.uid, unsafe { libc::geteuid() });
    assert_eq!(owner.socket_path, socket_path);
    let decoded: ManagerOwnerIdentity =
        serde_json::from_slice(&fs::read(lock_path).unwrap()).unwrap();
    assert_eq!(decoded, owner);
}

#[test]
fn singleton_identity_publication_and_inspection_share_a_record_guard() {
    let directory = TempDir::new().unwrap();
    let lock_path = directory.path().join("manager.lock");
    let socket_path = directory.path().join("manager.sock");
    let record_lock_path = owner_record_lock_path(&lock_path);
    let assert_guarded = || -> Result<()> {
        // This purpose reports contention rather than injecting a seeded
        // holder, so a refusal proves the publisher or reader holds it.
        assert!(try_acquire_instance_lock(
            open_instance_lock(&record_lock_path)?,
            CrossProcessLockPurpose::MergeManagerSingletonProbe,
        )?
        .is_err());
        Ok(())
    };
    let lock = lock_instance_with_publisher(&lock_path, &socket_path, |file, identity| {
        assert_guarded()?;
        publish_owner_identity(file, identity)
    })
    .unwrap();
    let result = inspect_instance_owner_with_reader(&lock_path, |file| {
        assert_guarded()?;
        read_owner_identity(file)
    })
    .unwrap();
    assert!(matches!(result, OwnerStatusResponse::Owned { owner, .. }
        if owner.pid == std::process::id()));

    // The guard covers publication or inspection, never the owner's lifetime.
    let guard = try_acquire_instance_lock(
        open_instance_lock(&record_lock_path).unwrap(),
        CrossProcessLockPurpose::MergeManagerSingletonProbe,
    )
    .unwrap()
    .unwrap();
    drop(guard);
    drop(lock);
    assert!(matches!(
        inspect_instance_owner(&lock_path).unwrap(),
        OwnerStatusResponse::Free { .. }
    ));
}

#[test]
fn owner_recovery_refuses_changed_identity_without_signalling() {
    let directory = TempDir::new().unwrap();
    let lock_path = directory.path().join("manager.lock");
    let socket_path = directory.path().join("manager.sock");
    let _lock = lock_instance(&lock_path, &socket_path).unwrap();
    let OwnerStatusResponse::Owned { mut owner, .. } = inspect_instance_owner(&lock_path).unwrap()
    else {
        panic!("held singleton lock was reported free");
    };
    owner.start_ticks = owner.start_ticks.saturating_add(1);
    assert!(matches!(
        recover_unresponsive_owner(&lock_path, &owner).unwrap(),
        OwnerRecoveryResponse::Refused { reason, .. }
            if reason.contains("record changed")
    ));
}

#[test]
fn owner_recovery_refuses_itself_before_opening_a_pidfd() {
    let directory = TempDir::new().unwrap();
    let lock_path = directory.path().join("manager.lock");
    let socket_path = directory.path().join("absent.sock");
    let _lock = lock_instance(&lock_path, &socket_path).unwrap();
    let OwnerStatusResponse::Owned { owner, .. } = inspect_instance_owner(&lock_path).unwrap()
    else {
        panic!("held singleton lock was reported free");
    };
    assert_eq!(owner.pid, std::process::id());
    assert!(matches!(
        crate::ownership::recover_unresponsive_owner_with_pidfd(
            &lock_path,
            &owner,
            Duration::ZERO,
            |_| panic!("self-recovery reached the destructive operations"),
        ).unwrap(),
        OwnerRecoveryResponse::Refused { reason, .. } if reason.contains("own singleton lock")
    ));
}

#[test]
fn owner_recovery_refuses_a_responsive_exact_owner() {
    let _listener_guard = UNIX_LISTENER_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let directory = TempDir::new().unwrap();
    let lock_path = directory.path().join("manager.lock");
    let socket_path = directory.path().join("manager.sock");
    let listener = UnixListener::bind(&socket_path).unwrap();
    let responder = thread::spawn(move || {
        let (mut stream, _) = listener.accept().unwrap();
        let mut request = String::new();
        BufReader::new(stream.try_clone().unwrap())
            .read_line(&mut request)
            .unwrap();
        assert_eq!(
            serde_json::from_str::<ManagerRequest>(&request).unwrap(),
            ManagerRequest::Ping
        );
        serde_json::to_writer(
            &mut stream,
            &ManagerResponse::Pong {
                protocol_version: MERGE_MANAGER_PROTOCOL_VERSION,
                manager_pid: std::process::id(),
                build_id: build_id().to_owned(),
            },
        )
        .unwrap();
        stream.write_all(b"\n").unwrap();
        stream.flush().unwrap();
    });
    let _lock = lock_instance(&lock_path, &socket_path).unwrap();
    let OwnerStatusResponse::Owned { owner, .. } = inspect_instance_owner(&lock_path).unwrap()
    else {
        panic!("held singleton lock was reported free");
    };
    assert!(matches!(
        recover_unresponsive_owner_with_ping_timeout(&lock_path, &owner, OWNER_PING_TEST_TIMEOUT)
            .unwrap(),
        OwnerRecoveryResponse::Responsive {
            owner: responsive,
            ..
        } if responsive == owner
    ));
    responder.join().unwrap();
}

#[test]
fn bounded_owner_ping_treats_only_the_exact_capacity_error_as_liveness() {
    let _listener_guard = UNIX_LISTENER_TEST_LOCK
        .lock()
        .unwrap_or_else(std::sync::PoisonError::into_inner);
    let directory = TempDir::new().unwrap();
    let responses = [
        (
            ManagerResponse::Error {
                message: MERGE_MANAGER_CAPACITY_ERROR_MESSAGE.to_owned(),
            },
            true,
        ),
        (
            ManagerResponse::Error {
                message: "some unrelated manager failure".to_owned(),
            },
            false,
        ),
        (
            ManagerResponse::Pong {
                protocol_version: MERGE_MANAGER_PROTOCOL_VERSION.saturating_add(1),
                manager_pid: std::process::id(),
                build_id: build_id().to_owned(),
            },
            false,
        ),
    ];

    for (index, (response, expected_live)) in responses.into_iter().enumerate() {
        let socket_path = directory.path().join(format!("bounded-ping-{index}.sock"));
        let listener = UnixListener::bind(&socket_path).unwrap();
        let responder = thread::spawn(move || {
            let (mut stream, _) = listener.accept().unwrap();
            // Match the production capacity path: reply and close
            // immediately without ever reading the client's Ping.
            serde_json::to_writer(&mut stream, &response).unwrap();
            stream.write_all(b"\n").unwrap();
            stream.flush().unwrap();
            let _ = stream.shutdown(std::net::Shutdown::Both);
        });

        assert_eq!(
            bounded_owner_ping_with_timeout(&socket_path, OWNER_PING_TEST_TIMEOUT).is_ok(),
            expected_live
        );
        responder.join().unwrap();
    }
}
