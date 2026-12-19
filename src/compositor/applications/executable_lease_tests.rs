use super::*;
use std::io::{BufRead, BufReader, Write};
use std::os::unix::net::UnixStream;

#[test]
fn retained_intent_wrappers_validate_required_executables_before_adoption() {
    let wrap = |action| DesktopAction::WithDesktopIntent {
        intent: crate::desktop_protocol::DesktopIntentId::allocate(),
        operation: Box::new(action),
    };
    for action in [
        DesktopAction::None,
        DesktopAction::RetainDesktopIntent { request: 1 },
        DesktopAction::Batch { actions: vec![] },
        wrap(DesktopAction::SendDesktopServiceEvent {
            request: 2,
            body: vec![],
        }),
        DesktopAction::RequestActivationToken {
            request: 3,
            target: crate::desktop_protocol::ActivationTokenTarget::Process {
                pid: 42,
                start_ticks: 100,
            },
        },
    ] {
        assert!(PreparedExecutableResponse::prepare(&wrap(action), &[]).is_err());
    }
    assert!(PreparedExecutableResponse::prepare(
        &wrap(DesktopAction::SendDesktopServiceEvent {
            request: 2,
            body: vec![]
        }),
        &[]
    )
    .is_ok());
    let launch = |session: &str| DesktopAction::LaunchApplication {
        application_id: "leased-program".into(),
        rectangle: Rect {
            x: 0,
            y: 0,
            width: 300,
            height: 200,
        },
        size: LaunchSize::Program,
        parameters: BTreeMap::new(),
        kept_open_paths: Vec::new(),
        activation_target: LaunchActivationTarget::RegisteredApplication,
        activation_source: LaunchActivationSource::Desktop,
        clipboard_without_focus: false,
        desktop_tools: false,
        launch_context: 0,
        service_context: BTreeMap::new(),
        image_declaration: None,
        required_executable: Some(ExecutableLeaseRef {
            session: session.into(),
            serial: 1,
        }),
    };
    assert!(PreparedExecutableResponse::prepare(&wrap(launch("invalid")), &[]).is_err());
    assert!(PreparedExecutableResponse::prepare(&wrap(launch(&"a".repeat(32))), &[]).is_ok());
}

impl ExecutablePool {
    fn maintain(&mut self, now: u64) {
        self.revoke_expired(now);
        self.retire_pending(now);
    }

    fn release_and_retire(&mut self, reference: &ExecutableLeaseRef, now: u64) -> Result<()> {
        self.release(reference, now)?;
        self.retire_pending(now);
        Ok(())
    }
}

struct World {
    // Drop the pool before the directory, including on an assertion failure.
    pool: ExecutableLeasePool,
    registry: ApplicationRegistry,
    directory: tempfile::TempDir,
}

fn prepare_action(request: ExecutableRequestId, expires_monotonic_micros: u64) -> DesktopAction {
    DesktopAction::PrepareExecutable {
        request,
        application_id: "leased-program".to_owned(),
        expires_monotonic_micros,
    }
}

#[track_caller]
fn assert_retiring(state: &PreparedExecutableState) {
    assert!(matches!(state, PreparedExecutableState::Retiring { .. }));
}

impl World {
    fn new() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let executable = directory.path().join("original");
        seeddesk_atomic_file::write(&executable, b"#!/bin/sh\nprintf 'retained-source\\n'\n")
            .unwrap();
        fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
        let application = ActiveApplication {
            launcher_executable: None,
            launcher_registry_directory: None,
            cooperation_host_launcher: None,
            spec: ApplicationSpec {
                launcher: None,
                id: "leased-program".to_owned(),
                source: ApplicationSource::Bundled {
                    artifact: "original".to_owned(),
                },
                arguments: Vec::new(),
                working_directory: ApplicationWorkingDirectory::ProjectRoot,
                environment: BTreeMap::new(),
                display_server: ApplicationDisplayServer::Wayland,
                background: None,
            },
            executable,
            registry_directory: Some(directory.path().to_path_buf()),
            build_id: Some("fixture-build".to_owned()),
            app_sandbox: None,
        };
        let registry = ApplicationRegistry {
            applications: BTreeMap::from([("leased-program".to_owned(), application)]),
            directory: directory.path().to_path_buf(),
            user_layer: RegistryUserLayer::default(),
        };
        let pool = ExecutableLeasePool::new(directory.path()).unwrap();
        Self {
            pool,
            registry,
            directory,
        }
    }

    fn pool(&self) -> std::sync::MutexGuard<'_, ExecutablePool> {
        self.pool.inner.lock().unwrap()
    }

    fn snapshot(&self) -> Vec<PreparedExecutable> {
        self.pool.snapshot()
    }

    fn source_executable(&self) -> &Path {
        &self.registry.applications["leased-program"].executable
    }

    fn has_tentative(&self) -> bool {
        self.pool().tentative.is_some()
    }

    fn tentative_path(&self) -> PathBuf {
        prepared_path(&self.pool().tentative.as_ref().unwrap().record)
    }

    fn release_and_retire(&self, reference: &ExecutableLeaseRef, now: u64) {
        self.pool().release_and_retire(reference, now).unwrap();
    }

    fn consume(&self, reference: &ExecutableLeaseRef, now: u64) -> Result<()> {
        self.pool().consume(reference, now)
    }

    fn retire_pending(&self, now: u64) {
        self.pool().retire_pending(now);
    }

    fn maintain(&self, now: u64) {
        self.pool().maintain(now);
    }

    fn try_reserve(
        &self,
        action: &DesktopAction,
        snapshot: &[PreparedExecutable],
        now: u64,
    ) -> Result<PreparedExecutableResponse> {
        let mut response = PreparedExecutableResponse::prepare(action, snapshot).unwrap();
        response.reserve_at(&self.pool, &self.registry, now)?;
        Ok(response)
    }

    fn prepare(&self, expires: u64) -> PreparedExecutableResponse {
        self.try_reserve(
            &prepare_action(ExecutableRequestId::allocate(), expires),
            &self.snapshot(),
            100,
        )
        .unwrap()
    }

    fn admit(&self) -> PreparedExecutable {
        let mut response = self.prepare(1000);
        response.adopted(&self.pool);
        self.snapshot().last().unwrap().clone()
    }

    fn full(&self) -> PreparedExecutable {
        let mut first = None;
        for _ in 0..MAX_PREPARED_EXECUTABLES {
            let record = self.admit();
            first.get_or_insert(record);
        }
        assert_eq!(self.snapshot().len(), MAX_PREPARED_EXECUTABLES);
        first.unwrap()
    }

    fn full_with_one_released(&self) -> (PreparedExecutable, Vec<PreparedExecutable>) {
        let first = self.full();
        self.release_and_retire(&first.reference, 200);
        let before = self.snapshot();
        (first, before)
    }
}

fn prepared_path(record: &PreparedExecutable) -> PathBuf {
    let PreparedExecutableState::Prepared { path } = &record.result else {
        panic!("expected an actual prepared inode");
    };
    PathBuf::from(path)
}

#[test]
fn tentative_inode_is_not_published_and_rejected_adoption_retires_it() {
    let world = World::new();
    let response = world.prepare(1000);
    let path = world.tentative_path();
    assert!(path.is_file());
    assert!(world.snapshot().is_empty());
    drop(response); // The actual held-frame/lock refusal response guard.
    assert!(
        path.exists(),
        "Drop must leave filesystem retirement to Runtime"
    );
    assert!(world.has_tentative());
    world.retire_pending(u64::MAX);
    assert!(!path.exists());
    assert!(world.snapshot().is_empty());
    assert!(!world.has_tentative());
}

#[test]
fn adopted_inode_survives_registry_retirement_and_has_one_launch_permit() {
    let world = World::new();
    let record = world.admit();
    let source = world.source_executable();
    let original = fs::metadata(source).unwrap();
    let path = prepared_path(&record);
    assert_eq!(
        lease_identity(&File::open(&path).unwrap()).unwrap(),
        (original.dev(), original.ino())
    );
    fs::remove_file(source).unwrap();
    seeddesk_atomic_file::write(source, b"replacement registry bytes").unwrap();
    let mut pool = world.pool();
    pool.consume(&record.reference, 200).unwrap();
    pool.require_dispatched(&record.reference, 300).unwrap();
    assert!(pool.consume(&record.reference, 300).is_err());
    assert_eq!(
        fs::read(&path).unwrap(),
        b"#!/bin/sh\nprintf 'retained-source\\n'\n"
    );
    assert_eq!(
        pool.snapshot()[0].result,
        PreparedExecutableState::Dispatched
    );
    pool.release_and_retire(&record.reference, 400).unwrap();
    assert!(!path.exists());
    assert_eq!(pool.snapshot()[0].result, PreparedExecutableState::Released);
}

#[test]
fn expiry_prevents_first_or_deferred_dispatch_without_replaying_preparation() {
    for consumed in [false, true] {
        let world = World::new();
        let record = world.admit();
        let path = prepared_path(&record);
        let mut pool = world.pool();
        if consumed {
            pool.consume(&record.reference, 200).unwrap();
        }
        let serial = pool.next;
        let result = if consumed {
            pool.require_dispatched(&record.reference, 1000)
        } else {
            pool.consume(&record.reference, 1000)
        };
        assert!(result.is_err());
        assert!(
            path.exists(),
            "worker expiry must not change another image's stamp"
        );
        assert_retiring(&pool.snapshot()[0].result);
        assert!(pool.consume(&record.reference, 1000).is_err());
        assert!(pool.require_dispatched(&record.reference, 1000).is_err());
        assert!(pool.require_delivery(&pool.snapshot()).is_err());
        pool.failed(
            &record.reference,
            &anyhow!("failure while cleanup is deferred"),
            1000,
        )
        .unwrap();
        pool.retire_pending(1000);
        assert!(!path.exists());
        assert_eq!(pool.snapshot()[0].result, PreparedExecutableState::Expired);
        pool.failed(
            &record.reference,
            &anyhow::anyhow!("late deferred refusal"),
            1001,
        )
        .unwrap();
        assert_eq!(pool.snapshot()[0].result, PreparedExecutableState::Expired);
        assert_eq!(pool.next, serial);
    }
}

#[test]
fn release_and_failure_revoke_before_unlink_and_retain_the_original_terminal_cause() {
    for failed in [false, true] {
        let world = World::new();
        let record = world.admit();
        let path = prepared_path(&record);
        let source = world.source_executable();
        let stamp = fs::metadata(source).unwrap();
        let mut pool = world.pool();
        let expected = if failed {
            pool.consume(&record.reference, 200).unwrap();
            pool.failed(&record.reference, &anyhow!("controlled failure"), 300)
                .unwrap();
            PreparedExecutableState::Failed {
                reason: "controlled failure".into(),
            }
        } else {
            pool.release(&record.reference, 300).unwrap();
            PreparedExecutableState::Released
        };
        assert!(path.is_file());
        assert_retiring(&pool.snapshot()[0].result);
        assert!(pool.require_delivery(&pool.snapshot()).is_err());
        assert!(pool.consume(&record.reference, 300).is_err());
        assert!(pool.require_dispatched(&record.reference, 300).is_err());
        let current = fs::metadata(source).unwrap();
        assert_eq!(
            (stamp.nlink(), stamp.ctime(), stamp.ctime_nsec()),
            (current.nlink(), current.ctime(), current.ctime_nsec())
        );
        pool.revoke_expired(1000);
        pool.release(&record.reference, 1000).unwrap();
        pool.failed(&record.reference, &anyhow!("late failure"), 1000)
            .unwrap();
        pool.retire_pending(1000);
        assert!(!path.exists());
        assert_eq!(pool.snapshot()[0].result, expected);
        pool.require_delivery(&pool.snapshot()).unwrap();
    }
}

#[test]
fn full_pool_replaces_one_terminal_only_at_actual_adoption() {
    let world = World::new();
    let (first, before) = world.full_with_one_released();
    let old_path = prepared_path(&first);
    let mut response = world.prepare(1000);
    assert_eq!(world.snapshot(), before);
    assert!(world.has_tentative());
    response.adopted(&world.pool);
    let after = world.snapshot();
    assert_eq!(after.len(), MAX_PREPARED_EXECUTABLES);
    assert!(!after
        .iter()
        .any(|record| record.reference == first.reference));
    assert!(after.last().unwrap().reference.serial > first.reference.serial);
    assert_ne!(prepared_path(after.last().unwrap()), old_path);
    assert!(after[1..after.len() - 1]
        .iter()
        .all(|record| before.contains(record)));
    validate_prepared_executables(&after).unwrap();
}

#[test]
fn full_pool_refuses_without_credit_and_unadopted_replacement_preserves_old_result() {
    let world = World::new();
    let first = world.full();
    let before = world.snapshot();
    let action = prepare_action(ExecutableRequestId::allocate(), 1000);
    assert!(world.try_reserve(&action, &before, 100).is_err());
    assert_eq!(world.snapshot(), before);
    assert!(!world.has_tentative());
    world.release_and_retire(&first.reference, 200);
    let terminal = world.snapshot();
    let response = world.prepare(1000);
    drop(response);
    world.retire_pending(u64::MAX);
    assert_eq!(world.snapshot(), terminal);
    assert!(!world.has_tentative());
}

#[test]
fn failed_tentative_cleanup_keeps_physical_custody_and_blocks_new_credit() {
    let world = World::new();
    let (_, before) = world.full_with_one_released();
    let response = world.prepare(1000);
    let directory = world.tentative_path().parent().unwrap().to_path_buf();
    let obstacle = directory.join("retained-obstacle");
    seeddesk_atomic_file::write(&obstacle, b"do not erase unrelated contents").unwrap();
    drop(response);
    world.retire_pending(executable_now().unwrap());
    assert_eq!(world.snapshot(), before);
    assert!(world
        .try_reserve(
            &prepare_action(ExecutableRequestId::allocate(), 1000),
            &before,
            100,
        )
        .is_err());
    {
        let pool = world.pool();
        let held = pool.tentative.as_ref().unwrap();
        assert_retiring(&held.record.result);
        assert!(held.file.is_some());
        assert!(!directory.join("executable").exists());
    }
    assert_eq!(
        fs::read(&obstacle).unwrap(),
        b"do not erase unrelated contents"
    );
    fs::remove_file(obstacle).unwrap();
    world.maintain(u64::MAX);
    assert!(!directory.exists());
    assert!(!world.has_tentative());
    // Cleanup also visits every other owner independently of this failure.
    assert!(world
        .snapshot()
        .iter()
        .all(|record| record.result.is_terminal()));
}

#[test]
fn retirement_failure_is_not_terminal_and_does_not_erase_other_owners() {
    let world = World::new();
    let first = world.admit();
    let second = world.admit();
    let first_path = prepared_path(&first);
    let obstacle = first_path.parent().unwrap().join("obstacle");
    seeddesk_atomic_file::write(&obstacle, b"retained").unwrap();
    let mut pool = world.pool();
    pool.maintain(1000);
    let snapshot = pool.snapshot();
    assert_retiring(&snapshot[0].result);
    assert_eq!(snapshot[1].result, PreparedExecutableState::Expired);
    assert!(!prepared_path(&second).exists());
    assert!(pool.require_delivery(&snapshot[..1]).is_err());
    assert!(pool.consume(&first.reference, 1001).is_err());
    fs::remove_file(obstacle).unwrap();
    pool.maintain(1_001_000);
    assert_eq!(pool.snapshot()[0].result, PreparedExecutableState::Expired);
    assert!(!first_path.parent().unwrap().exists());
}

#[test]
fn exact_terminal_snapshot_survives_failed_reload_and_acknowledges_without_write_retry() {
    let world = World::new();
    let record = world.admit();
    world.release_and_retire(&record.reference, 200);
    let before = world.snapshot();
    let wire = serde_json::to_vec(&before).unwrap();
    let restored: Vec<PreparedExecutable> = serde_json::from_slice(&wire).unwrap();
    let rejected = world
        .try_reserve(&DesktopAction::None, &restored, 300)
        .unwrap();
    drop(rejected);
    assert_eq!(world.snapshot(), before);
    let serial = world.pool().next;
    let mut accepted = world
        .try_reserve(&DesktopAction::None, &restored, 400)
        .unwrap();
    accepted.adopted(&world.pool);
    assert!(world.snapshot().is_empty());
    assert_eq!(world.pool().next, serial);
    assert!(!prepared_path(&record).exists());
}

#[test]
fn malformed_duplicate_foreign_and_exhausted_admission_make_no_file() {
    let world = World::new();
    let reference = world.admit().reference;
    let other = World::new();
    assert!(other.consume(&reference, 200).is_err());
    let request = ExecutableRequestId::allocate();
    let action = prepare_action(request, 1000);
    assert!(PreparedExecutableResponse::prepare(
        &DesktopAction::Batch {
            actions: vec![action.clone(), action.clone()],
        },
        &world.snapshot(),
    )
    .is_err());
    for expires in [
        0,
        100,
        100 + crate::desktop_protocol::MAX_EXECUTABLE_LEASE_MICROS + 1,
    ] {
        assert!(world
            .try_reserve(&prepare_action(request, expires), &world.snapshot(), 100)
            .is_err());
    }
    let before = world.snapshot();
    world.pool().next = u64::MAX;
    assert!(world.try_reserve(&action, &before, 100).is_err());
    assert_eq!(world.snapshot(), before);
    assert!(!world.has_tentative());
    assert_eq!(fs::read_dir(&world.pool().directory).unwrap().count(), 1);
}

struct ReapedChild(Child);
impl ReapedChild {
    fn finish(&mut self) -> std::process::ExitStatus {
        let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(5));
        seeddesk_wait::child_exit(&mut self.0, &|| {
            seeddesk_test_seal::hang_guard::remaining(deadline)
        })
        .unwrap()
        .expect("deferred executable child did not finish")
    }
}
impl Drop for ReapedChild {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

fn deferred_server(path: &Path) -> (ReapedChild, BufReader<UnixStream>) {
    let (host, server) = UnixStream::pair().unwrap();
    host.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
    host.set_write_timeout(Some(Duration::from_secs(5)))
        .unwrap();
    let server_input: OwnedFd = server.try_clone().unwrap().into();
    let server_output: OwnedFd = server.into();
    let child = Command::new("/bin/sh")
        .args([
            "-c",
            "IFS= read -r program; printf 'waiting\\n'; IFS= read -r go; exec \"$program\"",
        ])
        .stdin(Stdio::from(server_input))
        .stdout(Stdio::from(server_output))
        .stderr(Stdio::null())
        .spawn()
        .unwrap();
    let server = ReapedChild(child);
    // This caller is independent of the server and really exits before exec.
    // Only the exact pathname crosses; no caller environment or FD lease does.
    let output: OwnedFd = host.try_clone().unwrap().into();
    let mut caller = ReapedChild(
        Command::new("/bin/sh")
            .args(["-c", "printf '%s\\n' \"$1\"", "caller"])
            .arg(path)
            .stdin(Stdio::null())
            .stdout(Stdio::from(output))
            .spawn()
            .unwrap(),
    );
    assert!(caller.finish().success());
    let mut peer = BufReader::new(host);
    let mut ready = String::new();
    peer.read_line(&mut ready).unwrap();
    assert_eq!(ready, "waiting\n");
    (server, peer)
}

#[test]
fn independent_server_executes_retained_inode_after_caller_and_registry_are_gone() {
    let world = World::new();
    let record = world.admit();
    let path = prepared_path(&record);
    world.consume(&record.reference, 200).unwrap();
    let (mut server, mut peer) = deferred_server(&path);
    fs::remove_file(world.source_executable()).unwrap();
    peer.get_mut().write_all(b"go\n").unwrap();
    let mut output = String::new();
    peer.read_line(&mut output).unwrap();
    assert_eq!(output, "retained-source\n");
    assert!(server.finish().success());
    assert!(path.exists());
    world.release_and_retire(&record.reference, 400);
    assert!(!path.exists());
    assert!(world.directory.path().exists());
}

#[test]
fn independent_server_cannot_execute_expired_or_reused_allocation_path() {
    let world = World::new();
    let record = world.admit();
    let path = prepared_path(&record);
    world.consume(&record.reference, 200).unwrap();
    let (mut server, mut peer) = deferred_server(&path);
    world.maintain(1000);
    assert!(!path.exists());
    let next = world.admit();
    assert_ne!(prepared_path(&next), path);
    peer.get_mut().write_all(b"go\n").unwrap();
    let mut output = String::new();
    assert_eq!(peer.read_line(&mut output).unwrap(), 0);
    assert!(!server.finish().success());
    assert!(prepared_path(&next).exists());
}

#[test]
fn full_pool_can_adopt_a_failed_preparation_without_erasing_foreign_files() {
    let world = World::new();
    let (first, before) = world.full_with_one_released();
    let collision = {
        let pool = world.pool();
        pool.directory.join(pool.next.to_string())
    };
    fs::create_dir(&collision).unwrap();
    seeddesk_atomic_file::write(collision.join("unowned"), b"preserve").unwrap();
    let mut response = world.prepare(1000);
    assert_eq!(world.snapshot(), before);
    response.adopted(&world.pool);
    let after = world.snapshot();
    assert_eq!(after.len(), MAX_PREPARED_EXECUTABLES);
    assert!(matches!(
        after.last().unwrap().result,
        PreparedExecutableState::Failed { .. }
    ));
    assert!(!after.iter().any(|item| item.reference == first.reference));
    assert_eq!(fs::read(collision.join("unowned")).unwrap(), b"preserve");
    assert!(!collision.join("executable").exists());
    fs::remove_file(collision.join("unowned")).unwrap();
    fs::remove_dir(collision).unwrap();
}

#[test]
fn pending_duplicate_request_cannot_allocate_a_second_executable() {
    let world = World::new();
    let first = world.admit();
    let before = world.snapshot();
    assert!(world
        .try_reserve(&prepare_action(first.request, 1000), &before, 100)
        .is_err());
    assert_eq!(world.snapshot(), before);
    assert!(!world.has_tentative());
    assert_eq!(world.pool().next, 2);
}

#[test]
fn live_and_terminal_snapshot_changes_cannot_be_forged_or_dropped_by_generation() {
    let world = World::new();
    let record = world.admit();
    let mut before = crate::compositor::generation_tests::keyed_desktop();
    // Migration requires the broker display paired with this logical output.
    let mode = DisplayMode {
        width: before.outputs[0].width,
        height: before.outputs[0].height,
        refresh_mhz: 60_000,
    };
    before.displays = vec![DesktopDisplay {
        adaptive_sync: Default::default(),
        adaptive_sync_state: Default::default(),
        physical: None,
        output_color: None,
        name: "card0-DP-1".to_owned(),
        modes: vec![mode],
        mode,
        scale_percent: 100,
        primary: true,
        orientation: Default::default(),
        mirror_of: None,
    }];
    before.prepared_executables = world.snapshot();
    let wire = serde_json::to_vec(&before).unwrap();
    let restored: DesktopState = serde_json::from_slice(&wire).unwrap();
    crate::desktop_protocol::validate_migration(&before, &restored).unwrap();
    for change in 0..4 {
        let mut after = restored.clone();
        match change {
            0 => after.prepared_executables.clear(),
            1 => after.prepared_executables[0].source.inode += 1,
            2 => after.prepared_executables[0].expires_monotonic_micros += 1,
            _ => after.prepared_executables[0].result = PreparedExecutableState::Released,
        }
        assert!(crate::desktop_protocol::validate_migration(&before, &after).is_err());
    }
    world.release_and_retire(&record.reference, 200);
    before.prepared_executables = world.snapshot();
    let mut after = before.clone();
    after.prepared_executables.clear();
    assert!(crate::desktop_protocol::validate_migration(&before, &after).is_err());
}

#[test]
fn executable_directories_remain_traversable_under_a_private_broker_umask() {
    const CHILD: &str = "SEEDDESK_TEST_EXECUTABLE_DIRECTORY_UMASK";
    if let Some(marker) = std::env::var_os(CHILD) {
        let world = World::new();
        let record = world.admit();
        let directory = prepared_path(&record).parent().unwrap().to_path_buf();
        for path in [directory.as_path(), directory.parent().unwrap()] {
            assert_eq!(
                fs::metadata(path).unwrap().permissions().mode() & 0o777,
                0o711
            );
        }
        seeddesk_atomic_file::write(marker, b"mode-checked").unwrap();
        return;
    }
    let markers = tempfile::tempdir().unwrap();
    let marker = markers.path().join("checked");
    let mut command = Command::new(std::env::current_exe().unwrap());
    command.args([
        "--exact",
        "compositor::executable_leases::tests::executable_directories_remain_traversable_under_a_private_broker_umask",
    ])
    .env(CHILD, &marker);
    // SAFETY: this isolated child changes only its own process mask with one
    // async-signal-safe syscall; parallel parent tests keep their original mask.
    unsafe {
        command.pre_exec(|| {
            libc::umask(0o077);
            Ok(())
        });
    }
    let mut child = ReapedChild(command.spawn().unwrap());
    assert!(child.finish().success());
    assert_eq!(fs::read(marker).unwrap(), b"mode-checked");
}

fn session_dir() -> (tempfile::TempDir, PathBuf, CreatedExecutableDirectory) {
    let root = tempfile::tempdir().unwrap();
    let path = root.path().join("new-session");
    fs::create_dir(&path).unwrap();
    let metadata = fs::symlink_metadata(&path).unwrap();
    let owned = CreatedExecutableDirectory {
        path: path.clone(),
        identity: Some((metadata.dev(), metadata.ino())),
    };
    (root, path, owned)
}

fn finish_err(owned: CreatedExecutableDirectory, message: &str) -> String {
    format!(
        "{:#}",
        owned.finish(Err(anyhow::anyhow!("{message}"))).unwrap_err()
    )
}

#[test]
fn constructor_failure_removes_only_its_new_empty_directory() {
    let (root, path, owned) = session_dir();
    let unrelated = root.path().join("other-session");
    fs::create_dir(&unrelated).unwrap();
    assert_eq!(
        finish_err(owned, "controlled directory open failure"),
        "controlled directory open failure"
    );
    assert!(!path.exists());
    assert!(unrelated.is_dir());
}

#[test]
fn constructor_failure_preserves_cleanup_error_and_unowned_children() {
    let (_root, path, owned) = session_dir();
    let unexpected = path.join("unexpected");
    seeddesk_atomic_file::write(&unexpected, "retained").unwrap();
    let detail = finish_err(owned, "controlled directory chmod failure");
    assert!(detail.contains("controlled directory chmod failure"));
    assert!(detail.contains("remove empty uninitialized executable directory"));
    assert_eq!(fs::read_to_string(unexpected).unwrap(), "retained");
}

#[test]
fn constructor_cleanup_refuses_a_replaced_directory() {
    let (root, path, owned) = session_dir();
    let retained = root.path().join("retained-original");
    fs::rename(&path, &retained).unwrap();
    fs::create_dir(&path).unwrap();
    let detail = finish_err(owned, "controlled initialization failure");
    assert!(detail.contains("controlled initialization failure"));
    assert!(detail.contains("was replaced before cleanup"));
    assert!(path.is_dir());
    assert!(retained.is_dir());
}
