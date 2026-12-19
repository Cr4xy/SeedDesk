//! Real executable custody must not consume an unchanged native image fact.
use super::*;
use crate::compositor::runtime_events::ResponseActivationContext;
use seeddesk_core::launch_image::{AuthenticatedImage, ExpectedImage, LaunchImageDeclaration};
use seeddesk_core::process_facts::ProcessReference;
use std::os::unix::fs::MetadataExt;

fn declaration() -> LaunchImageDeclaration {
    LaunchImageDeclaration {
        source_key: "executable-lease-source".into(),
        expected: ExpectedImage::Registered {
            application_id: "native-app".into(),
            revision: None,
        },
    }
}

fn launch_action(declared: bool) -> DesktopAction {
    DesktopAction::LaunchApplication {
        application_id: "native-app".into(),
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
        activation_source: LaunchActivationSource::Background,
        clipboard_without_focus: false,
        desktop_tools: false,
        launch_context: 0,
        service_context: BTreeMap::new(),
        required_executable: None,
        image_declaration: declared.then(declaration),
    }
}

fn answer(session: &mut HeadlessSession, action: DesktopAction) -> bool {
    let state = session.runtime.wayland.desktop_snapshot();
    session.runtime.adopt_executable_test_answer(state, action)
}

fn prepare_action() -> (crate::desktop_protocol::ExecutableRequestId, DesktopAction) {
    let request = crate::desktop_protocol::ExecutableRequestId::allocate();
    let expires =
        u64::try_from(crate::clock::behaviour_monotonic().as_micros()).unwrap() + 10_000_000;
    (
        request,
        DesktopAction::PrepareExecutable {
            request,
            application_id: "native-app".into(),
            expires_monotonic_micros: expires,
        },
    )
}

fn path(record: &crate::desktop_protocol::PreparedExecutable) -> PathBuf {
    let crate::desktop_protocol::PreparedExecutableState::Prepared { path } = &record.result else {
        panic!("expected actual executable custody: {record:?}");
    };
    path.into()
}

struct World {
    session: HeadlessSession,
    launch: launches::StartedLaunch,
    image: Arc<launch_images::RetainedLaunchImage>,
    expected: AuthenticatedImage,
}

impl World {
    fn new() -> Self {
        let mut session = HeadlessSession::start_with(
            HeadlessStart::new(&[VirtualDisplay::new("Virtual-1", 800, 600)]).capture_logs(),
        );
        let directory = session
            .runtime
            .application_host
            .active_directory
            .join("lease-image");
        let _image = launch_images::tests::prepared_image_fixture(&directory);
        session.runtime.application_registry = ApplicationRegistry {
            applications: BTreeMap::from([(
                "native-app".into(),
                ActiveApplication {
                    launcher_executable: None,
                    launcher_registry_directory: None,
                    cooperation_host_launcher: None,
                    spec: ApplicationSpec {
                        id: "native-app".into(),
                        source: ApplicationSource::Bundled {
                            artifact: "native".into(),
                        },
                        launcher: None,
                        arguments: Vec::new(),
                        environment: BTreeMap::new(),
                        working_directory: ApplicationWorkingDirectory::ProjectRoot,
                        display_server: ApplicationDisplayServer::Wayland,
                        background: None,
                    },
                    executable: directory.join("native"),
                    registry_directory: Some(directory.clone()),
                    build_id: Some("lease-image-build".into()),
                    app_sandbox: None,
                },
            )]),
            directory,
            user_layer: RegistryUserLayer::default(),
        };
        assert!(answer(&mut session, launch_action(true)));
        session.settle();
        let launch = session
            .launches()
            .last()
            .unwrap()
            .started()
            .unwrap()
            .clone();
        session.keep_launch_running(&launch);
        let image = launch.image_declaration.clone().unwrap();
        let expected = fact(&image, &launch.executable).unwrap();
        Self {
            session,
            launch,
            image,
            expected,
        }
    }

    fn prepare(&mut self) -> crate::desktop_protocol::PreparedExecutable {
        let (request, action) = prepare_action();
        assert!(answer(&mut self.session, action));
        let record = self
            .session
            .runtime
            .executable_leases
            .snapshot()
            .into_iter()
            .find(|record| record.request == request)
            .unwrap();
        assert!(path(&record).is_file());
        self.session.settle();
        self.unchanged();
        record
    }

    fn unchanged(&self) {
        assert_eq!(
            fact(&self.image, &self.launch.executable),
            Some(self.expected.clone())
        );
    }
}

fn fact(
    image: &launch_images::RetainedLaunchImage,
    executable: &Path,
) -> Option<AuthenticatedImage> {
    let metadata = fs::metadata(executable).unwrap();
    image.authenticated(
        ProcessReference {
            pid: 17,
            start_ticks: 23,
        },
        metadata.dev(),
        metadata.ino(),
    )
}

#[test]
fn executable_lease_images_preserve_facts_and_clients_through_terminal_cleanup() {
    seeddesk_test_seal::seal_test!();
    let mut world = World::new();
    let mut client = world.session.connect_launch(&world.launch);
    client.create_window(
        &mut world.session,
        "Lease image continuity",
        (300, 200),
        None,
    );
    let windows = world
        .session
        .runtime
        .wayland
        .windows
        .iter()
        .map(|window| (window.id, window.client_connection))
        .collect::<Vec<_>>();
    let generation = world.session.generation_process_id();
    for cause in ["release", "expiry", "failure"] {
        let record = world.prepare();
        let retained = path(&record);
        match cause {
            "release" => assert!(answer(
                &mut world.session,
                DesktopAction::ReleaseExecutable {
                    reference: record.reference.clone(),
                }
            )),
            "expiry" => world.session.clock.advance(Duration::from_secs(10)),
            _ => {
                world
                    .session
                    .runtime
                    .executable_leases
                    .consume(&record.reference)
                    .unwrap();
                world.session.runtime.failed_required_executable(
                    &record.reference,
                    &anyhow!("controlled dispatch refusal"),
                );
            }
        }
        world.unchanged();
        world.session.runtime.maintain_executable_leases();
        assert!(!retained.exists());
        let result = world
            .session
            .runtime
            .executable_leases
            .snapshot()
            .into_iter()
            .find(|item| item.reference == record.reference)
            .unwrap()
            .result;
        use crate::desktop_protocol::PreparedExecutableState as State;
        assert!(match cause {
            "release" => result == State::Released,
            "expiry" => result == State::Expired,
            _ =>
                matches!(result, State::Failed { reason } if reason.contains("controlled dispatch refusal")),
        });
        world.session.settle();
        world.unchanged();
    }
    assert_eq!(world.session.generation_process_id(), generation);
    assert_eq!(
        world
            .session
            .runtime
            .wayland
            .windows
            .iter()
            .map(|window| (window.id, window.client_connection))
            .collect::<Vec<_>>(),
        windows
    );
    world.session.roundtrip(&mut client);
}

#[test]
fn executable_lease_images_refuse_busy_preparation_and_defer_cleanup_before_inode_mutation() {
    seeddesk_test_seal::seal_test!();
    let mut world = World::new();
    let record = world.prepare();
    let retained = path(&record);
    let original = fs::metadata(&world.launch.executable).unwrap();
    let capacity = (0..16)
        .map(|_| BrokerLaunchSlot::claim().unwrap())
        .collect::<Vec<_>>();
    let (_, action) = prepare_action();
    assert!(!answer(&mut world.session, action));
    assert!(world.session.runtime.wayland.desktop_error.is_none());
    assert_eq!(world.session.runtime.executable_leases.snapshot().len(), 1);
    assert!(answer(
        &mut world.session,
        DesktopAction::ReleaseExecutable {
            reference: record.reference.clone()
        }
    ));
    world.session.runtime.maintain_executable_leases();
    assert!(retained.is_file());
    let stamp = fs::metadata(&world.launch.executable).unwrap();
    assert_eq!(
        (stamp.nlink(), stamp.ctime(), stamp.ctime_nsec()),
        (original.nlink(), original.ctime(), original.ctime_nsec())
    );
    world.unchanged();
    assert!(world
        .session
        .runtime
        .executable_leases
        .consume(&record.reference)
        .is_err());
    assert!(world
        .session
        .runtime
        .executable_leases
        .require_dispatched(&record.reference)
        .is_err());
    drop(capacity);
    world.session.runtime.maintain_executable_leases();
    assert!(!retained.exists());
    world.session.settle();
    world.unchanged();
}

#[test]
fn executable_lease_images_rejected_response_and_failed_cleanup_keep_exact_retry_custody() {
    seeddesk_test_seal::seal_test!();
    let mut world = World::new();
    let (_, action) = prepare_action();
    let mut state = world.session.runtime.wayland.desktop_snapshot();
    state.appearance.held_desktop_frame = Some(HeldDesktopFrame {
        frame: 97,
        presented: true,
    });
    let budget = rendering::managed::process_budget();
    let limit = budget.limit_additional(1);
    let reservation = budget.charge(1).unwrap();
    assert!(!world
        .session
        .runtime
        .adopt_executable_test_answer(state, action));
    drop(reservation);
    drop(limit);
    assert!(!world.session.logged("held_desktop_frame_failed").is_empty());
    assert!(world
        .session
        .runtime
        .executable_leases
        .snapshot()
        .is_empty());
    world.session.settle();
    world.unchanged();
    // Drop without adoption queues the exact private owner; it never unlinks
    // outside Runtime's transaction. A new prepare proves that owner retired.
    let record = world.prepare();
    let retained = path(&record);
    let obstacle = retained.parent().unwrap().join("foreign-child");
    seeddesk_atomic_file::write(&obstacle, b"preserve").unwrap();
    assert!(answer(
        &mut world.session,
        DesktopAction::ReleaseExecutable {
            reference: record.reference.clone()
        }
    ));
    world.session.runtime.maintain_executable_leases();
    assert!(!retained.exists());
    assert!(retained.parent().unwrap().is_dir());
    assert!(matches!(
        world.session.runtime.executable_leases.snapshot()[0].result,
        crate::desktop_protocol::PreparedExecutableState::Retiring { .. }
    ));
    world.session.settle();
    world.unchanged();
    fs::remove_file(obstacle).unwrap();
    world.session.advance(Duration::from_secs(1));
    assert!(!retained.parent().unwrap().exists());
    world.unchanged();
}

#[test]
fn executable_lease_images_sequence_initial_hash_worker_expiry_and_declared_starts() {
    seeddesk_test_seal::seal_test!();
    let mut world = World::new();
    let record = world.prepare();
    let retained = path(&record);
    world
        .session
        .runtime
        .executable_leases
        .consume(&record.reference)
        .unwrap();
    let preparation = launch_images::LaunchImagePreparation::snapshot(
        Some(declaration()),
        &world.session.runtime.application_registry,
    )
    .unwrap()
    .unwrap()
    .with_launch_spec(
        world.session.runtime.application_registry.applications["native-app"]
            .spec
            .clone(),
    );
    let admitted = std::rc::Rc::new(std::cell::RefCell::new(None));
    let completed = admitted.clone();
    let executable = world.launch.executable.clone();
    let (sender, _) = world
        .session
        .hold_launch_completion(
            world.launch.registry_directory.clone(),
            move |_, image: Result<Arc<launch_images::RetainedLaunchImage>>| {
                let image = image.unwrap();
                *completed.borrow_mut() = fact(&image, &executable);
            },
        )
        .unwrap();
    let (_, action) = prepare_action();
    assert!(!answer(&mut world.session, action));
    world.session.clock.advance(Duration::from_secs(10));
    // This is the same pool check run on a process dispatch worker. It must
    // revoke without invalidating the unrelated retained strict snapshot.
    assert!(world
        .session
        .runtime
        .executable_leases
        .require_dispatched(&record.reference)
        .is_err());
    world
        .session
        .runtime
        .failed_required_executable(&record.reference, &anyhow!("late failure"));
    world.session.runtime.maintain_executable_leases();
    assert!(retained.exists());
    world.unchanged();
    sender
        .send((BrokerLaunchSlot::claim().unwrap(), preparation.prepare()))
        .unwrap();
    world.session.settle();
    assert!(!retained.exists());
    let prepared = admitted.borrow();
    assert_eq!(*prepared, Some(world.expected.clone()));
    world.unchanged();

    let (_, action) = prepare_action();
    let before = world.session.launches().len();
    assert!(answer(
        &mut world.session,
        DesktopAction::Batch {
            actions: vec![action, launch_action(true), launch_action(false),]
        }
    ));
    assert_eq!(
        world.session.launches().len(),
        before + 1,
        "legacy startup remains immediate"
    );
    world.session.settle();
    assert_eq!(
        world.session.launches().len(),
        before + 2,
        "declared startup resumes once after reconciliation"
    );
    world.unchanged();
}

fn refuse_changed_image(changed_bytes: bool) {
    let mut world = World::new();
    let record = world.prepare();
    if changed_bytes {
        let original = fs::metadata(&world.launch.executable).unwrap();
        let mut bytes = fs::read(&world.launch.executable).unwrap();
        *bytes.last_mut().unwrap() ^= 1;
        #[allow(clippy::disallowed_methods)]
        // atomic-write: exempt this fixture mutates retained bytes on the same inode, preserving size and mtime to test byte-revision refusal
        fs::write(&world.launch.executable, bytes).unwrap();
        // Same size, inode and restored mtime still require the original
        // revision. Only the worker's hash can reject this byte change.
        File::open(&world.launch.executable)
            .unwrap()
            .set_times(fs::FileTimes::new().set_modified(original.modified().unwrap()))
            .unwrap();
    } else {
        fs::set_permissions(&world.launch.executable, fs::Permissions::from_mode(0o700)).unwrap();
    }
    assert!(answer(
        &mut world.session,
        DesktopAction::ReleaseExecutable {
            reference: record.reference
        }
    ));
    world.session.runtime.maintain_executable_leases();
    world.session.settle();
    assert!(fact(&world.image, &world.launch.executable).is_none());
    assert!(!world
        .session
        .logged("retained_launch_image_reconciliation_failed")
        .is_empty());
}

#[test]
fn executable_lease_images_never_bless_changed_bytes() {
    seeddesk_test_seal::seal_test!();
    refuse_changed_image(true);
}

#[test]
fn executable_lease_images_never_bless_changed_security_metadata() {
    seeddesk_test_seal::seal_test!();
    refuse_changed_image(false);
}

#[test]
fn executable_lease_images_reconcile_partial_stage_failure_and_abandoned_receipt() {
    seeddesk_test_seal::seal_test!();
    let mut world = World::new();
    let (request, action) = prepare_action();
    let DesktopAction::PrepareExecutable {
        expires_monotonic_micros: expires,
        ..
    } = &action
    else {
        unreachable!()
    };
    let expires = *expires;
    let now = expires - 10_000_000;
    let source = world.launch.executable.clone();
    let links = fs::metadata(&source).unwrap().nlink();
    world
        .session
        .runtime
        .with_registry_image_transaction(|runtime| {
            let mut failed = PreparedExecutableResponse::prepare(&action, &[]).unwrap();
            // Expire only after the real linkat/open/identity check. stage's error
            // path must unlink its exact partial allocation before reconciliation.
            failed
                .reserve_at_steps(
                    &runtime.executable_leases,
                    &runtime.application_registry,
                    [now, now, now, expires],
                )
                .unwrap();
            assert_eq!(fs::metadata(&source).unwrap().nlink(), links);
            failed.adopted(&runtime.executable_leases);
        })
        .unwrap();
    let record = world
        .session
        .runtime
        .executable_leases
        .snapshot()
        .into_iter()
        .find(|record| record.request == request)
        .unwrap();
    assert!(matches!(
        record.result,
        crate::desktop_protocol::PreparedExecutableState::Failed { .. }
    ));
    world.session.settle();
    world.unchanged();

    let (_, action) = prepare_action();
    world
        .session
        .runtime
        .with_registry_image_transaction(|runtime| {
            let mut abandoned =
                PreparedExecutableResponse::prepare(&action, &runtime.executable_leases.snapshot())
                    .unwrap();
            abandoned
                .reserve(&runtime.executable_leases, &runtime.application_registry)
                .unwrap();
            assert_eq!(fs::metadata(&source).unwrap().nlink(), links + 1);
            drop(abandoned);
            assert_eq!(
                fs::metadata(&source).unwrap().nlink(),
                links + 1,
                "an abandoned receipt must retain its exact link until guarded maintenance"
            );
        })
        .unwrap();
    world.session.settle();
    assert_eq!(fs::metadata(&source).unwrap().nlink(), links);
    world.unchanged();
    world.prepare(); // the single tentative credit was returned by cleanup
}

fn finish_preparing_key(session: &mut HeadlessSession, action: DesktopAction) -> bool {
    let code = Keycode::new(38); // physical A, whose real Down the caller delivered
    for keys in session.runtime.pressed_keys.values_mut() {
        keys.remove(&code);
    }
    assert!(session
        .runtime
        .input_routing
        .physical_transition(code, KeyState::Released));
    let keyboard = session.runtime.wayland.keyboard.clone();
    let modifiers_before = keyboard.modifier_state();
    let (_, mods_changed) = keyboard.input_intercept(
        &mut session.runtime.wayland,
        code,
        KeyState::Released,
        |_, _, _| (),
    );
    let decision = hardware_input::KeyDecision::headless_release(
        code,
        modifiers_before,
        keyboard.modifier_state(),
        mods_changed,
        session.runtime.desktop_work.key_epoch,
    );
    let before = session.runtime.wayland.desktop_snapshot();
    session.runtime.finish_key_decision(
        &before,
        decision,
        Ok(GenerationAnswer::Key {
            state: before.clone(),
            action,
            consumed: true,
        }),
        &mut ResponseActivationContext::default(),
    )
}

#[test]
fn executable_lease_images_key_preparation_and_busy_refusal_both_finish_native_key_delivery() {
    seeddesk_test_seal::seal_test!();
    let mut world = World::new();
    let mut client = world.session.connect_launch(&world.launch);
    client.create_window(&mut world.session, "Preparing key", (300, 200), None);
    let rect = world
        .session
        .client_rectangle(world.session.window_id("Preparing key"));
    world.session.click(super::probe::middle(rect));
    for busy in [false, true] {
        client.forget_events(&mut world.session);
        world.session.key(30, true);
        world.session.roundtrip(&mut client);
        assert_eq!(client.keys(), [(30, true)]);
        let capacity = if busy {
            (0..16)
                .map(|_| BrokerLaunchSlot::claim().unwrap())
                .collect::<Vec<_>>()
        } else {
            Vec::new()
        };
        let (request, action) = prepare_action();
        assert_eq!(finish_preparing_key(&mut world.session, action), !busy);
        assert!(!world
            .session
            .runtime
            .wayland
            .intercepted_keys
            .contains_key(&Keycode::new(38)));
        assert_eq!(
            world
                .session
                .runtime
                .executable_leases
                .snapshot()
                .iter()
                .any(|record| record.request == request),
            !busy
        );
        world.session.roundtrip(&mut client);
        assert_eq!(
            client.keys(),
            [(30, true), (30, false)],
            "busy admission stranded a physical key"
        );
        drop(capacity);
        world.session.settle();
        world.unchanged();
        assert!(world.session.runtime.wayland.desktop_error.is_none());
    }
}
