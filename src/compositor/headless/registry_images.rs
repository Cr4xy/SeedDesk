//! Registry link bookkeeping changes no declared launch's selected image.
use super::*;
use seeddesk_core::launch_image::{AuthenticatedImage, ExpectedImage, LaunchImageDeclaration};
use seeddesk_core::process_facts::ProcessReference;
use std::os::unix::fs::MetadataExt;

fn declaration() -> LaunchImageDeclaration {
    LaunchImageDeclaration {
        source_key: "registry-image-source".into(),
        expected: ExpectedImage::Registered {
            application_id: "native-app".into(),
            revision: None,
        },
    }
}

fn start() -> HeadlessSession {
    let mut session = HeadlessSession::start_with(
        HeadlessStart::new(&[VirtualDisplay::new("Virtual-1", 800, 600)]).capture_logs(),
    );
    let directory = session
        .runtime
        .application_host
        .active_directory
        .join("declared-image");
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
                build_id: Some("declared-image-build".into()),
                app_sandbox: None,
            },
        )]),
        directory,
        user_layer: RegistryUserLayer::default(),
    };
    session
}

fn request_launch(runtime: &mut Runtime, declared: bool) {
    request_with_image(runtime, declared.then(declaration));
}

fn request_with_image(runtime: &mut Runtime, image: Option<LaunchImageDeclaration>) {
    runtime
        .spawn_application_with_executable(
            "native-app".into(),
            LaunchPlacement {
                rectangle: Rect {
                    x: 0,
                    y: 0,
                    width: 300,
                    height: 200,
                },
                size: LaunchSize::Program,
                desktop_initiated: false,
                person_input: false,
            },
            BTreeMap::new(),
            LaunchActivationTarget::RegisteredApplication,
            LaunchActivationSource::Background,
            0,
            BTreeMap::new(),
            false,
            false,
            None,
            image,
            Vec::new(),
        )
        .unwrap();
}

fn live_launch(session: &mut HeadlessSession) -> launches::StartedLaunch {
    request_launch(&mut session.runtime, true);
    session.settle();
    let launch = session
        .launches()
        .last()
        .unwrap()
        .started()
        .unwrap()
        .clone();
    session.keep_launch_running(&launch);
    launch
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

fn copy_registry(runtime: &Runtime) -> Result<ApplicationRegistry> {
    prepare_generation_registry_copy(
        &runtime.application_registry,
        &runtime.application_host.active_directory,
        &runtime.application_session,
        None,
    )
}

#[test]
fn registry_images_survive_real_success_rejection_and_retired_link_cleanup() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let launch = live_launch(&mut session);
    let image = launch.image_declaration.as_ref().unwrap().clone();
    let expected = fact(&image, &launch.executable).unwrap();
    let mut client = session.connect_launch(&launch);
    client.create_window(&mut session, "Image continuity", (300, 200), None);
    let windows = session
        .runtime
        .wayland
        .windows
        .iter()
        .map(|window| (window.id, window.client_connection))
        .collect::<Vec<_>>();
    let generation = session.generation_process_id();

    session
        .runtime
        .with_registry_image_transaction(|runtime| {
            let candidate = copy_registry(runtime).unwrap();
            assert!(fact(&image, &launch.executable).is_none());
            let previous = runtime.install_application_registry(candidate);
            runtime.retire_application_registry(previous);
        })
        .unwrap();
    session.settle();
    assert_eq!(fact(&image, &launch.executable), Some(expected.clone()));

    // Fail after the real preparation has already linked the first artifact.
    // The candidate guard removes that partial directory before reconciliation.
    let mut invalid = session.runtime.application_registry.applications["native-app"].clone();
    invalid.spec.id = "z-invalid".into();
    invalid.build_id = None;
    session
        .runtime
        .application_registry
        .applications
        .insert("z-invalid".into(), invalid);
    let before = fs::read_dir(&session.runtime.application_host.active_directory)
        .unwrap()
        .count();
    session
        .runtime
        .with_registry_image_transaction(|runtime| {
            assert!(copy_registry(runtime).is_err());
        })
        .unwrap();
    session.settle();
    session
        .runtime
        .application_registry
        .applications
        .remove("z-invalid");
    assert_eq!(
        fs::read_dir(&session.runtime.application_host.active_directory)
            .unwrap()
            .count(),
        before
    );
    assert_eq!(fact(&image, &launch.executable), Some(expected.clone()));

    // A prepared candidate rejected after construction uses the other guard.
    session
        .runtime
        .with_registry_image_transaction(|runtime| {
            drop(UnactivatedApplicationRegistry::new(
                copy_registry(runtime).unwrap(),
            ));
        })
        .unwrap();
    session.settle();
    assert_eq!(fact(&image, &launch.executable), Some(expected.clone()));

    let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        session
            .runtime
            .with_registry_image_transaction(|runtime| {
                let _candidate =
                    UnactivatedApplicationRegistry::new(copy_registry(runtime).unwrap());
                panic!("reject a registry transaction while unwinding its guard");
            })
            .unwrap();
    }));
    assert!(unwound.is_err());
    session.settle();
    assert_eq!(fact(&image, &launch.executable), Some(expected.clone()));

    // This unleased directory shares the current image. Retiring it must recheck
    // that current image after its unlink, even though the first launch ended.
    let newer = live_launch(&mut session);
    let newer_image = newer.image_declaration.as_ref().unwrap();
    let newer_fact = fact(newer_image, &newer.executable).unwrap();
    session.finish_launch(&launch);
    assert!(!launch.registry_directory.as_ref().unwrap().exists());
    assert_eq!(fact(newer_image, &newer.executable), Some(newer_fact));
    assert_eq!(session.generation_process_id(), generation);
    assert_eq!(
        session
            .runtime
            .wayland
            .windows
            .iter()
            .map(|window| (window.id, window.client_connection))
            .collect::<Vec<_>>(),
        windows
    );
    session.roundtrip(&mut client);
}

#[test]
fn registry_images_hold_declared_startup_and_keep_legacy_startup_immediate() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let launch = live_launch(&mut session);
    let image = launch.image_declaration.as_ref().unwrap().clone();
    let expected = fact(&image, &launch.executable).unwrap();
    let directory = session
        .runtime
        .application_host
        .active_directory
        .join("silent-x");
    let (display, _socket) = session
        .runtime
        .hold_a_launch_on_a_silent_x_server(&directory)
        .unwrap();
    session
        .runtime
        .declare_silent_x_launch_image(display, image.clone());
    let before = session.launches().len();

    session
        .runtime
        .with_registry_image_transaction(|runtime| {
            let candidate = copy_registry(runtime).unwrap();
            assert!(fact(&image, &launch.executable).is_none());
            request_launch(runtime, true);
            assert_eq!(runtime.launch_stub.as_ref().unwrap().launches.len(), before);
            request_launch(runtime, false);
            assert_eq!(
                runtime.launch_stub.as_ref().unwrap().launches.len(),
                before + 1
            );
            runtime.release_silent_x_launch(display);
            assert_eq!(
                runtime.launch_stub.as_ref().unwrap().launches.len(),
                before + 1,
                "a held launch crossed the stale-stamp boundary"
            );
            let previous = runtime.install_application_registry(candidate);
            runtime.retire_application_registry(previous);
        })
        .unwrap();
    session.settle();
    assert_eq!(fact(&image, &launch.executable), Some(expected));
    let declared = session
        .launches()
        .iter()
        .filter_map(|launch| launch.started())
        .filter(|launch| launch.image_declaration.is_some())
        .count();
    assert_eq!(
        declared, 2,
        "the deferred declaration was lost or started twice"
    );
    // The silent fixture deliberately names no executable. Its expected failure
    // arrives only after reconciliation released the held launch.
    assert!(session.launches().iter().any(|launch| matches!(launch,
        launches::HeadlessLaunch::Refused { application_id, .. } if application_id == "silent-x-program")));
    let before = session.launches().len();
    let unprotected = session.runtime.application_registry.applications["native-app"]
        .executable
        .to_str()
        .unwrap()
        .to_owned();
    request_with_image(
        &mut session.runtime,
        Some(LaunchImageDeclaration {
            source_key: "optional-unprotected".into(),
            expected: ExpectedImage::System {
                executable: unprotected,
                revision: None,
            },
        }),
    );
    session.settle();
    assert_eq!(session.launches().len(), before + 1);
    assert!(
        session
            .launches()
            .last()
            .unwrap()
            .started()
            .unwrap()
            .image_declaration
            .is_none(),
        "an unsupported optional image does not block ordinary startup or supply identity"
    );
}

#[test]
fn registry_images_do_not_bless_replacement_bytes_or_changed_security_metadata() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let launch = live_launch(&mut session);
    let image = launch.image_declaration.as_ref().unwrap().clone();
    let expected = fact(&image, &launch.executable).unwrap();
    let capacity = (0..16)
        .map(|_| BrokerLaunchSlot::claim().unwrap())
        .collect::<Vec<_>>();
    assert!(session
        .runtime
        .with_registry_image_transaction(|_| {
            panic!("a capacity refusal must precede registry mutation");
        })
        .is_err());
    assert_eq!(fact(&image, &launch.executable), Some(expected.clone()));
    assert!(session.runtime.registry_images_ready_for_change());
    drop(capacity);

    let replacement_directory = session
        .runtime
        .application_host
        .active_directory
        .join("replacement");
    let replacement = launch_images::tests::prepared_image_fixture(&replacement_directory);
    let replacement_path = replacement_directory.join("native");
    assert!(fact(&replacement, &replacement_path).is_some());
    session
        .runtime
        .with_registry_image_transaction(|runtime| {
            let mut candidate = copy_registry(runtime).unwrap();
            let application = candidate.applications.get_mut("native-app").unwrap();
            application.executable = replacement_path.clone();
            application.registry_directory = Some(replacement_directory.clone());
            let previous = runtime.install_application_registry(candidate);
            runtime.retire_application_registry(previous);
        })
        .unwrap();
    session.settle();
    assert_eq!(fact(&image, &launch.executable), Some(expected));
    assert!(
        fact(&image, &replacement_path).is_none(),
        "same bytes on a new inode gained the old fact"
    );

    session
        .runtime
        .with_registry_image_transaction(|runtime| {
            fs::set_permissions(&launch.executable, fs::Permissions::from_mode(0o700)).unwrap();
            drop(UnactivatedApplicationRegistry::new(
                copy_registry(runtime).unwrap(),
            ));
        })
        .unwrap();
    session.settle();
    assert!(fact(&image, &launch.executable).is_none());
}

#[test]
fn registry_images_wait_for_strict_initial_preparation_before_generation_mutation() {
    seeddesk_test_seal::seal_test!();
    let mut session = start();
    let launch = live_launch(&mut session);
    let image = launch.image_declaration.as_ref().unwrap();
    let expected = fact(image, &launch.executable).unwrap();
    let preparation = launch_images::LaunchImagePreparation::snapshot(
        Some(declaration()),
        &session.runtime.application_registry,
    )
    .unwrap()
    .unwrap()
    .with_launch_spec(
        session.runtime.application_registry.applications["native-app"]
            .spec
            .clone(),
    );
    let admitted = std::rc::Rc::new(std::cell::RefCell::new(None));
    let result_image = admitted.clone();
    // The normal completion source holds this exact snapshot's directory.
    // The test supplies completion explicitly, so host scheduling cannot decide
    // whether hashing happens before or after the registry wants to mutate it.
    let (sender, _token) = session
        .hold_launch_completion(
            Some(launch.registry_directory.clone().unwrap()),
            move |_runtime, image: Result<Arc<launch_images::RetainedLaunchImage>>| {
                let image = image.unwrap();
                image.ensure_consistent().unwrap();
                *result_image.borrow_mut() = Some(image);
            },
        )
        .unwrap();
    let candidate = session.stage_generation(super::generations::Bundle {
        desktop: "canonical",
        applications: "first",
    });
    let generation = session.generation_process_id();
    let registry = session.runtime.application_registry.directory.clone();
    let replies = session.request_activation(&candidate);
    session.wait_for(
        "a generation snapshot waiting for initial image preparation",
        |session| {
            session
                .runtime
                .reload_preparing
                .as_ref()
                .is_some_and(|pending| pending.snapshot.is_some())
        },
    );
    assert_eq!(session.generation_process_id(), generation);
    assert_eq!(session.runtime.application_registry.directory, registry);
    assert!(matches!(replies.try_recv(), Err(mpsc::TryRecvError::Empty)));
    assert!(!session.runtime.registry_images_ready_for_change());
    image.ensure_consistent().unwrap();

    assert!(sender
        .send((BrokerLaunchSlot::claim().unwrap(), preparation.prepare()))
        .is_ok());
    let mut response = None;
    session.wait_for(
        "the generation commit after exact image preparation",
        |_| {
            response = replies.try_recv().ok();
            response.is_some()
        },
    );
    assert!(matches!(
        response,
        Some(GenerationControlResponse::Activated { .. })
    ));
    let admitted = admitted.borrow();
    let prepared = admitted.as_ref().unwrap();
    assert_eq!(fact(prepared, &launch.executable), Some(expected.clone()));
    assert_eq!(fact(image, &launch.executable), Some(expected.clone()));

    let rejected = session.stage_generation(super::generations::Bundle {
        desktop: "preview",
        applications: "second",
    });
    session.damage_bundle(&rejected, "desktop");
    let generation = session.generation_process_id();
    let response = session.activate_bundle(&rejected);
    assert_eq!(response["status"], "rejected");
    assert_eq!(session.generation_process_id(), generation);
    assert_eq!(fact(image, &launch.executable), Some(expected));
}
