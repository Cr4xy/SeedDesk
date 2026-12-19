use super::*;
use std::io::{BufRead, BufReader};

#[test]
fn service_launch_admission_waits_for_the_exact_launch_and_kernel_birth() {
    use std::io::Read as _;
    let instance = DesktopApplicationInstance::Launch { serial: 71 };
    let process = seeddesk_wait::Process::pin(std::process::id())
        .unwrap()
        .unwrap();
    let (broker, mut launcher) = UnixStream::pair().unwrap();
    launcher.set_nonblocking(true).unwrap();
    let mut admission = LaunchAdmission::for_process(
        broker,
        instance,
        std::process::id(),
        process.as_fd().try_clone_to_owned().unwrap(),
    )
    .unwrap();
    let mut byte = [0];
    assert_eq!(
        launcher.read(&mut byte).unwrap_err().kind(),
        io::ErrorKind::WouldBlock,
        "the launch ran before its completion was admitted"
    );
    let subject = admission.subject;
    let metadata = fs::metadata("/proc/self/exe").unwrap();
    let image = (metadata.dev(), metadata.ino());
    assert!(admission
        .release_for(
            DesktopApplicationInstance::Launch { serial: 72 },
            subject,
            image
        )
        .is_err());
    let mut reused = subject;
    reused.start_ticks += 1;
    assert!(admission.release_for(instance, reused, image).is_err());
    assert!(admission.release_for(instance, subject, (0, 0)).is_err());
    assert_eq!(
        launcher.read(&mut byte).unwrap_err().kind(),
        io::ErrorKind::WouldBlock
    );
    admission.release_for(instance, subject, image).unwrap();
    launcher.read_exact(&mut byte).unwrap();
    assert_eq!(
        byte,
        [seeddesk_core::service_principal::SERVICE_LAUNCH_ADMITTED]
    );
    drop(admission);
    assert_eq!(launcher.read(&mut byte).unwrap(), 0);
}

#[test]
fn service_launch_admission_abort_ends_all_inherited_socket_copies() {
    use std::io::Read as _;
    let process = seeddesk_wait::Process::pin(std::process::id())
        .unwrap()
        .unwrap();
    let (broker, mut launcher) = UnixStream::pair().unwrap();
    launcher.set_nonblocking(true).unwrap();
    let _fork_copy = broker.try_clone().unwrap();
    let admission = LaunchAdmission::for_process(
        broker,
        DesktopApplicationInstance::Launch { serial: 71 },
        std::process::id(),
        process.as_fd().try_clone_to_owned().unwrap(),
    )
    .unwrap();
    drop(admission);
    assert_eq!(
        launcher.read(&mut [0]).unwrap(),
        0,
        "an abandoned startup remained callable through an inherited copy"
    );
}

fn pending(directory: &Path) -> PendingLaunch {
    let executable = directory.join("program");
    seeddesk_atomic_file::write(
        &executable,
        b"#!/bin/sh\nprintf 'ready\\n'\nIFS= read -r go\n",
    )
    .unwrap();
    fs::set_permissions(&executable, fs::Permissions::from_mode(0o755)).unwrap();
    PendingLaunch {
        image_declaration: None,
        service_relay_image: Arc::new(File::open("/proc/self/exe").unwrap()),
        relay_launcher: false,
        listener: None,
        required_executable: None,
        service_context: BTreeMap::new(),
        application_id: "retained-target".to_owned(),
        instance: DesktopApplicationInstance::Launch { serial: 1 },
        launch_context: 0,
        clipboard_without_focus: false,
        desktop_tools: false,
        application: ActiveApplication {
            launcher_executable: None,
            launcher_registry_directory: None,
            cooperation_host_launcher: None,
            spec: ApplicationSpec {
                launcher: None,
                id: "retained-target".to_owned(),
                source: ApplicationSource::Bundled {
                    artifact: "program".to_owned(),
                },
                arguments: Vec::new(),
                working_directory: ApplicationWorkingDirectory::ProjectRoot,
                environment: BTreeMap::new(),
                display_server: ApplicationDisplayServer::XWayland,
                background: None,
            },
            executable,
            registry_directory: Some(directory.to_path_buf()),
            build_id: Some("retained-target-build".to_owned()),
            app_sandbox: None,
        },
        parameters: BTreeMap::new(),
        activation: None,
        placement: LaunchPlacement {
            rectangle: Rect {
                x: 0,
                y: 0,
                width: 800,
                height: 600,
            },
            size: LaunchSize::Program,
            desktop_initiated: true,
            person_input: false,
        },
        runtime_directory: directory.join("runtime"),
        // This contract exercises registry retention. It never enters or
        // changes the real namespace whose handle the pending owner retains.
        workspace: LaunchWorkspace {
            runtime_directory: directory.join("runtime"),
            namespace: Arc::new(File::open("/proc/self/ns/mnt").unwrap().into()),
            wayland_socket: directory.join("wayland"),
            wayland_source: None,
            control_group: None,
            network_launch: None,
        },
        requested: crate::clock::measurement(),
        measurement_key: "retained-target".into(),
        sandbox: None,
    }
}

struct ReapedLaunch(Child);
impl Drop for ReapedLaunch {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}
impl ReapedLaunch {
    fn finish(&mut self) {
        let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(5));
        let status = seeddesk_wait::child_exit(&mut self.0, &|| {
            seeddesk_test_seal::hang_guard::remaining(deadline)
        })
        .unwrap()
        .expect("retained target did not finish");
        assert!(status.success());
    }
}

#[test]
fn held_target_registry_survives_reload_until_spawn_transfer_or_cancellation() {
    for spawn in [false, true] {
        let root = tempfile::tempdir().unwrap();
        let original = root.path().join("old-registry");
        let current = root.path().join("new-registry");
        fs::create_dir(&original).unwrap();
        fs::create_dir(&current).unwrap();
        let mut launch = pending(&original);
        let mut retired = vec![original.clone()];
        let leased = application_registry_directories_in_custody(
            std::iter::empty(),
            std::iter::once(&launch),
        );
        cleanup_retired_application_directories(&mut retired, &current, &leased);
        assert_eq!(retired, vec![original.clone()]);
        assert!(launch.application.executable.is_file());
        if spawn {
            let (host, program) = UnixStream::pair().unwrap();
            host.set_read_timeout(Some(Duration::from_secs(5))).unwrap();
            host.set_write_timeout(Some(Duration::from_secs(5)))
                .unwrap();
            let input: OwnedFd = program.try_clone().unwrap().into();
            let output: OwnedFd = program.into();
            let mut child = ReapedLaunch(
                Command::new(&launch.application.executable)
                    .stdin(Stdio::from(input))
                    .stdout(Stdio::from(output))
                    .spawn()
                    .unwrap(),
            );
            let mut peer = BufReader::new(host);
            let mut ready = String::new();
            peer.read_line(&mut ready).unwrap();
            assert_eq!(ready, "ready\n");
            assert!(child.0.try_wait().unwrap().is_none());
            // The real spawn-to-child path transfers this same Option, while
            // the pending owner and its X-readiness queue entry are consumed.
            let running = launch.application.registry_directory.take();
            drop(launch);
            let leased = application_registry_directories_in_custody(
                std::iter::once(&running),
                std::iter::empty(),
            );
            cleanup_retired_application_directories(&mut retired, &current, &leased);
            assert!(original.join("program").is_file());
            peer.get_mut().write_all(b"finish\n").unwrap();
            child.finish();
            drop(running);
        } else {
            drop(launch);
        }
        let leased =
            application_registry_directories_in_custody(std::iter::empty(), std::iter::empty());
        cleanup_retired_application_directories(&mut retired, &current, &leased);
        assert!(retired.is_empty());
        assert!(!original.exists());
        assert!(current.is_dir());
    }
}
