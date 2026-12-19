use super::*;
trait LaunchSettings {
    fn launch_settings(&self) -> std::vec::IntoIter<OsString>;
}
impl LaunchSettings for Command {
    fn launch_settings(&self) -> std::vec::IntoIter<OsString> {
        self.get_args()
            .map(OsStr::to_os_string)
            .chain(self.get_envs().filter_map(|(key, value)| {
                value.map(|value| environment_assignment(key.to_str().unwrap(), value))
            }))
            .collect::<Vec<_>>()
            .into_iter()
    }
}
use crate::desktop_protocol::SceneRect;
use std::io::BufRead as _;
use std::os::unix::process::ExitStatusExt;

#[test]
fn application_broker_declaration_and_priority_endpoint_follow_the_selected_layout() {
    let home = tempfile::tempdir().unwrap();
    let layout =
        crate::locations::RuntimeLocations::test_account(unsafe { libc::geteuid() }, home.path());
    let mut command = Command::new("/usr/bin/true");
    application_broker_environment(&mut command, &layout);
    let settings: BTreeMap<_, _> = command
        .get_envs()
        .map(|(name, value)| (name.to_owned(), value.unwrap().to_owned()))
        .collect();
    assert_eq!(
        settings[OsStr::new("SEEDDESK_RUNTIME_LAYOUT")],
        "account-v1"
    );
    assert_eq!(
        settings[OsStr::new("SEEDDESK_PERFORMANCE")],
        layout.resolve(crate::locations::PERFORMANCE_DIRECTORY)
    );
    assert_eq!(
        settings[OsStr::new(seeddesk_ui::text_layout::fonts::FONT_DIRECTORY_ENV)],
        layout
            .resolve(crate::locations::ARTIFACT_DIRECTORY)
            .join(seeddesk_ui::text_layout::fonts::FONT_DIRECTORY)
    );
    assert_eq!(
        settings[OsStr::new(crate::process_priority::PROCESS_PRIORITY_SOCKET_ENV)],
        layout.resolve(crate::process_priority::PROCESS_PRIORITY_SOCKET_PATH)
    );
}

#[test]
fn application_exit_statuses_become_closed_content_free_outcomes() {
    assert_eq!(
        application_exit_outcome(Some(ExitStatus::from_raw(0))),
        ApplicationExitOutcome::Success {}
    );
    assert_eq!(
        application_exit_outcome(Some(ExitStatus::from_raw(7 << 8))),
        ApplicationExitOutcome::ExitCode { code: 7 }
    );
    assert_eq!(
        application_exit_outcome(Some(ExitStatus::from_raw(143 << 8))),
        ApplicationExitOutcome::Signal {
            signal: libc::SIGTERM
        }
    );
    assert_eq!(
        application_exit_outcome(Some(ExitStatus::from_raw(libc::SIGSEGV))),
        ApplicationExitOutcome::Signal {
            signal: libc::SIGSEGV
        }
    );
    assert_eq!(
        application_exit_outcome(None),
        ApplicationExitOutcome::WaitFailed {}
    );
}

#[test]
fn application_crash_capsule_retention_is_bounded() {
    let root = tempfile::tempdir().unwrap();
    for index in 0..MAX_APPLICATION_CRASH_CAPSULES + 3 {
        fs::create_dir(root.path().join(format!("{index:032x}"))).unwrap();
    }
    fs::create_dir(root.path().join("not-an-incident")).unwrap();

    prune_application_crash_capsules(root.path()).unwrap();

    let retained = fs::read_dir(root.path())
        .unwrap()
        .filter_map(|entry| entry.ok())
        .filter(|entry| {
            entry
                .file_name()
                .to_str()
                .is_some_and(|name| crate::application_crash::validate_incident_id(name).is_ok())
        })
        .count();
    assert_eq!(retained, MAX_APPLICATION_CRASH_CAPSULES);
    assert!(root.path().join("not-an-incident").is_dir());
}

#[test]
fn broker_activates_an_unfamiliar_manifest_application_without_code_changes() {
    // Inside a workspace sandbox, a host-root file reads as an unmapped
    // UID. The shared ownership rule recognizes that identity, so this
    // check runs in both the initial namespace and the sandbox.
    let source = tempfile::tempdir().unwrap();
    write_mode(
        &source.path().join(REPOSITORY_CATALOG_ARTIFACT),
        b"catalog probe fixture",
        0o700,
    );
    let active = tempfile::tempdir().unwrap();
    let manifest = test_manifest(
        "future-build",
        vec![ApplicationSpec {
            working_directory: ApplicationWorkingDirectory::ProjectRoot,
            ..system_app_spec("future-panel")
        }],
    );
    let registry = prepare_application_registry(
        &manifest,
        &empty_repository_catalog("future-build"),
        source.path(),
        BundledApplicationOrigin::IndependentSource,
        active.path(),
        &test_session(),
        None,
    )
    .unwrap();
    assert_eq!(
        registry
            .applications
            .get("future-panel")
            .unwrap()
            .executable,
        PathBuf::from("/usr/bin/true")
    );
}

#[test]
fn activation_proof_reaches_only_the_launched_user_process() {
    seeddesk_test_seal::seal_test!();
    let application = active_system_app(system_app_spec("reader"));
    let command = registered_application_command(
        &application,
        &test_session(),
        &LaunchSurroundings {
            activation_token: Some("opaque-proof"),
            ..test_launch_surroundings(Path::new("/run/seeddesk/applications/1-reader"))
        },
        Path::new("/home/seedtest/project"),
        &BTreeMap::new(),
        ApplicationHalf::Window,
    )
    .unwrap();
    let arguments = command.launch_settings().collect::<Vec<_>>();
    assert!(arguments.contains(&OsString::from(
        "XDG_RUNTIME_DIR=/run/seeddesk/applications/1-reader"
    )));
    assert!(arguments.contains(&OsString::from(
        "WAYLAND_DISPLAY=/run/seeddesk/applications/1-reader/wayland-9"
    )));
    assert!(arguments.contains(&OsString::from(
        "XAUTHORITY=/run/seeddesk/applications/1-reader/Xauthority"
    )));
    assert!(arguments.contains(&OsString::from("XDG_ACTIVATION_TOKEN=opaque-proof")));
    assert!(arguments.contains(&OsString::from("DESKTOP_STARTUP_ID=opaque-proof")));
    assert!(command.get_envs().any(|(name, _)| matches!(
        name.to_str(),
        Some("XDG_ACTIVATION_TOKEN" | "DESKTOP_STARTUP_ID")
    )));
}

#[test]
fn cooperation_mount_inputs_require_immutable_declarations_and_separate_skips_them() {
    use seeddesk_core::application_cooperation::{
        CooperationRegistry, RuntimeEndpoint, DISABLED_ENVIRONMENT, REGISTRY_ENVIRONMENT,
    };
    let directory = tempfile::tempdir().unwrap();
    let path = directory.path().join("cooperation.json");
    let registry = CooperationRegistry {
        runtime_endpoints: vec![RuntimeEndpoint {
            relative_directory: "app/org.example.Native".to_owned(),
            socket_names: vec!["native.socket".to_owned()],
        }],
        ..CooperationRegistry::default()
    };
    let mut declaration = seeddesk_atomic_file::Replacing::create(&path).unwrap();
    std::io::Write::write_all(&mut declaration, &serde_json::to_vec(&registry).unwrap()).unwrap();
    declaration.commit().unwrap();
    let mut session = test_session();
    session.uid = unsafe { libc::getuid() };
    let mut application = active_system_app(ApplicationSpec {
        environment: BTreeMap::from([(
            REGISTRY_ENVIRONMENT.to_owned(),
            ApplicationValue::Literal {
                text: path.to_str().unwrap().to_owned(),
            },
        )]),
        ..system_app_spec("cooperation-fixture")
    });
    let endpoints = |application: &ActiveApplication| {
        declared_runtime_endpoints(application, &session, directory.path(), &BTreeMap::new())
    };
    assert!(
        endpoints(&application).is_err(),
        "a writable declaration is not immutable"
    );
    fs::set_permissions(&path, fs::Permissions::from_mode(0o400)).unwrap();
    assert_eq!(endpoints(&application).unwrap(), ["app/org.example.Native"]);
    assert!(read_cooperation_registry(&path, session.uid.wrapping_add(1)).is_err());
    let alias = directory.path().join("alias.json");
    std::os::unix::fs::symlink(&path, &alias).unwrap();
    assert!(read_cooperation_registry(&alias, session.uid).is_err());
    fs::remove_file(&path).unwrap();
    application.spec.environment.insert(
        DISABLED_ENVIRONMENT.to_owned(),
        ApplicationValue::Literal {
            text: "1".to_owned(),
        },
    );
    assert!(
        endpoints(&application).unwrap().is_empty(),
        "Separate does not consume even an unavailable declaration"
    );
    application.spec.environment.remove(DISABLED_ENVIRONMENT);
    assert!(
        endpoints(&application).is_err(),
        "ordinary launches refuse a missing declaration"
    );
}

/// Adds `~/.local/bin` to the app's `PATH` because direct exec and non-login terminal shells skip
/// login profiles; keeps it off privileged `runuser`'s `PATH` so root never resolves user-writable
/// binaries.
#[test]
fn an_application_can_run_a_program_the_user_installed_for_themselves() {
    seeddesk_test_seal::seal_test!();
    let session = test_session();
    assert_eq!(
        application_search_path(&session.home, None),
        OsString::from(format!("/home/seedtest/.local/bin:{APPLICATION_PATH}")),
        "the user's own directory comes first, in the order a profile writes it"
    );
    // A launch whose commands directory could not be made still starts, on
    // the same path without SeedDesk's own commands.
    let unmade = tempfile::tempdir().unwrap();
    let runtime_directory = unmade.path().join("2-terminal");

    let application = active_system_app(system_app_spec("terminal"));
    let command = registered_application_command(
        &application,
        &session,
        &test_launch_surroundings(&runtime_directory),
        Path::new("/home/seedtest/project"),
        &BTreeMap::new(),
        ApplicationHalf::Window,
    )
    .unwrap();

    let arguments = command.launch_settings().collect::<Vec<_>>();
    assert!(
        arguments.contains(&OsString::from(format!(
            "PATH=/home/seedtest/.local/bin:{APPLICATION_PATH}"
        ))),
        "an application resolves a program name against the user's own directory too:\n{arguments:?}"
    );
    assert_eq!(
        command
            .get_envs()
            .find_map(|(name, value)| (name == OsStr::new("PATH")).then_some(value)),
        Some(Some(
            application_search_path(&session.home, None).as_os_str()
        )),
        "the direct account command carries the application search path"
    );
}

/// Places the launch commands dir (linking `seeddesk-action`) after user bins, leaves pre-existing
/// conflicting files untouched rather than trusting them, and injects it even when the app declares
/// its own `PATH`.
#[test]
fn an_application_finds_seeddesk_action_on_its_path() {
    seeddesk_test_seal::seal_test!();
    const DECLARED_SUFFIX: &str =
        "/.local/bin:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin:/snap/bin";
    let session = test_session();
    let broker = session
        .layout
        .resolve(crate::locations::ARTIFACT_DIRECTORY)
        .join("seeddesk");
    let root = tempfile::tempdir().unwrap();
    let runtime_directory = root.path().join("3-terminal");
    fs::create_dir(&runtime_directory).unwrap();
    let declaring = |path: ApplicationValue| {
        let mut spec = system_app_spec("terminal");
        spec.environment = BTreeMap::from([("PATH".to_owned(), path)]);
        active_system_app(spec)
    };
    let application = declaring(ApplicationValue::SessionHome {
        prefix: String::new(),
        suffix: DECLARED_SUFFIX.to_owned(),
    });
    let path_of = |application: &ActiveApplication, runtime_directory: &Path| {
        registered_application_command(
            application,
            &session,
            &test_launch_surroundings(runtime_directory),
            Path::new("/home/seedtest/project"),
            &BTreeMap::new(),
            ApplicationHalf::Window,
        )
        .unwrap()
        .get_envs()
        .find_map(|(name, value)| (name == OsStr::new("PATH")).then(|| value.map(OsStr::to_owned)))
        .flatten()
    };
    let commands = runtime_directory.join(LAUNCH_COMMANDS_DIRECTORY);
    let expected = OsString::from(format!(
        "/home/seedtest/.local/bin:{}:/usr/local/sbin:/usr/local/bin:/usr/sbin:/usr/bin:/sbin:/bin:/snap/bin",
        commands.display()
    ));
    assert_eq!(
        path_of(&application, &runtime_directory),
        Some(expected.clone()),
        "the declared path keeps its own directories and gains SeedDesk's commands after the user's"
    );
    assert_eq!(
        fs::read_link(commands.join("seeddesk-action")).unwrap(),
        broker,
        "the command is the installed broker executable under the command's name"
    );
    assert_eq!(
        path_of(&application, &runtime_directory),
        Some(expected),
        "making the directory again for the same launch changes nothing"
    );
    assert_eq!(
        path_of(
            &active_system_app(system_app_spec("terminal")),
            &runtime_directory
        ),
        Some(application_search_path(&session.home, Some(&commands))),
        "an application declaring no path gets the default one with the commands"
    );
    assert_eq!(
        path_of(
            &declaring(ApplicationValue::Literal {
                text: "/opt/tool/bin:/usr/bin".to_owned(),
            }),
            &runtime_directory
        ),
        Some(OsString::from(format!(
            "{}:/opt/tool/bin:/usr/bin",
            commands.display()
        ))),
        "a declared path without the user's directory takes the commands first"
    );

    let other = root.path().join("4-terminal");
    fs::create_dir_all(other.join(LAUNCH_COMMANDS_DIRECTORY)).unwrap();
    std::os::unix::fs::symlink(
        "/usr/bin/true",
        other
            .join(LAUNCH_COMMANDS_DIRECTORY)
            .join("seeddesk-action"),
    )
    .unwrap();
    assert_eq!(
        path_of(&application, &other),
        Some(OsString::from(format!("/home/seedtest{DECLARED_SUFFIX}"))),
        "a directory naming something else is not put on the path"
    );
}

/// The kernel's own spelling of "the process doing the writing", which is
/// what lets a launch join its session between fork and exec without
/// formatting a PID or allocating anything.
#[test]
fn a_launch_parameter_reaches_the_command_line_as_one_whole_argument() {
    seeddesk_test_seal::seal_test!();
    let application = active_system_app(ApplicationSpec {
        arguments: vec![
            ApplicationValue::Literal {
                text: "--open".to_owned(),
            },
            ApplicationValue::LaunchParameter {
                name: "path".to_owned(),
                prefix: String::new(),
                suffix: String::new(),
            },
        ],
        environment: BTreeMap::from([(
            "OPENED".to_owned(),
            ApplicationValue::LaunchParameter {
                name: "path".to_owned(),
                prefix: "file://".to_owned(),
                suffix: String::new(),
            },
        )]),
        ..system_app_spec("opener")
    });
    // A name no encoding explains is still a name, and the argument the
    // program receives has to be the one the filesystem holds.
    let path = b"/home/seedtest/Desktop/caf\xe9 notes.txt";
    let command = registered_application_command(
        &application,
        &test_session(),
        &test_launch_surroundings(Path::new("/run/seeddesk/applications/1-opener")),
        Path::new("/home/seedtest/project"),
        &BTreeMap::from([("path".to_owned(), path.to_vec())]),
        ApplicationHalf::Window,
    )
    .unwrap();
    let arguments = command.launch_settings().collect::<Vec<_>>();
    assert!(
        arguments.contains(&OsString::from(OsStr::from_bytes(path))),
        "the value is one argument of its own, not spliced into another"
    );
    let mut expected_environment = OsString::from("OPENED=file://");
    expected_environment.push(OsStr::from_bytes(path));
    assert!(
        arguments.contains(&expected_environment),
        "a slot in an environment value is filled exactly as one in an argument is"
    );
}

#[test]
fn service_principal_wrapper_preserves_open_background_activation_and_namespace() {
    seeddesk_test_seal::seal_test!();
    let mut application = active_system_app(ApplicationSpec {
        launcher: Some(crate::desktop_protocol::ApplicationLauncher {
            source: ApplicationSource::Bundled {
                artifact: "trusted-holder".into(),
            },
            arguments: vec!["--".into()],
        }),
        arguments: vec![
            ApplicationValue::Literal {
                text: "--open".to_owned(),
            },
            ApplicationValue::LaunchParameter {
                name: "path".to_owned(),
                prefix: String::new(),
                suffix: String::new(),
            },
        ],
        environment: BTreeMap::from([(
            "OPENED".to_owned(),
            ApplicationValue::LaunchParameter {
                name: "path".to_owned(),
                prefix: "file://".to_owned(),
                suffix: String::new(),
            },
        )]),
        background: Some(vec![ApplicationValue::Literal {
            text: "--background".into(),
        }]),
        ..system_app_spec("opener")
    });
    application.launcher_executable = Some(PathBuf::from("/registry/trusted-holder"));
    let path = b"/home/seedtest/Desktop/caf\xe9 notes.txt";
    let surrounding = LaunchSurroundings {
        x_display: Some(7),
        activation_token: Some("original-token"),
        ..test_launch_surroundings(Path::new("/run/seeddesk/applications/1-opener"))
    };
    let command = registered_application_command(
        &application,
        &test_session(),
        &surrounding,
        Path::new("/home/seedtest/project"),
        &BTreeMap::from([("path".to_owned(), path.to_vec())]),
        ApplicationHalf::Window,
    )
    .unwrap();
    let program = OsStr::new("/registry/trusted-holder");
    assert!(validate_application_argv(
        program,
        &[OsString::from("x".repeat(
            crate::desktop_protocol::MAX_LAUNCH_PARAMETER_BYTES + 1
        ))]
    )
    .is_err());
    assert!(validate_application_argv(
        program,
        &vec![OsString::from("argument"); crate::desktop_protocol::MAX_APPLICATION_ARGUMENTS + 1]
    )
    .is_err());
    assert!(validate_application_argv(program, &[OsString::from("bad\0argument")]).is_err());
    let nul = registered_application_command(
        &application,
        &test_session(),
        &surrounding,
        Path::new("/home/seedtest/project"),
        &BTreeMap::from([("path".to_owned(), b"bad\0argument".to_vec())]),
        ApplicationHalf::Window,
    );
    assert!(
        nul.is_err(),
        "NUL in an expanded argument is refused before Command construction"
    );
    assert_eq!(command.get_program(), Path::new("/registry/trusted-holder"));
    let argv = command.get_args().collect::<Vec<_>>();
    assert_eq!(argv[0], "--");
    assert_eq!(argv[1], "/usr/bin/true");
    assert_eq!(argv[2], "--open");
    let background = registered_application_command(
        &application,
        &test_session(),
        &surrounding,
        Path::new("/home/seedtest/project"),
        &BTreeMap::new(),
        ApplicationHalf::Background,
    )
    .unwrap();
    assert_eq!(
        background.get_args().collect::<Vec<_>>(),
        ["--", "/usr/bin/true", "--background"]
    );
    let environment = command.get_envs().collect::<BTreeMap<_, _>>();
    for (name, value) in [
        ("XDG_ACTIVATION_TOKEN", "original-token"),
        ("DISPLAY", ":0"),
        ("XDG_RUNTIME_DIR", "/run/seeddesk/applications/1-opener"),
        (
            "WAYLAND_DISPLAY",
            "/run/seeddesk/applications/1-opener/wayland-9",
        ),
        (
            "XAUTHORITY",
            "/run/seeddesk/applications/1-opener/Xauthority",
        ),
    ] {
        assert_eq!(environment[OsStr::new(name)], Some(OsStr::new(value)));
    }
    let arguments = command.launch_settings().collect::<Vec<_>>();
    assert!(
        arguments.contains(&OsString::from(OsStr::from_bytes(path))),
        "the value is one argument of its own, not spliced into another"
    );
    let mut expected_environment = OsString::from("OPENED=file://");
    expected_environment.push(OsStr::from_bytes(path));
    assert!(
        arguments.contains(&expected_environment),
        "a slot in an environment value is filled exactly as one in an argument is"
    );
}

#[test]
fn an_absent_optional_parameter_omits_its_whole_argument_and_environment_entry() {
    seeddesk_test_seal::seal_test!();
    let application = active_system_app(ApplicationSpec {
        arguments: vec![ApplicationValue::OptionalLaunchParameter {
            name: "path".to_owned(),
            prefix: String::new(),
            suffix: String::new(),
        }],
        environment: BTreeMap::from([(
            "OPENED".to_owned(),
            ApplicationValue::OptionalLaunchParameter {
                name: "path".to_owned(),
                prefix: "file://".to_owned(),
                suffix: String::new(),
            },
        )]),
        ..system_app_spec("opener")
    });
    let arguments_for = |parameters: &BTreeMap<String, Vec<u8>>| {
        registered_application_command(
            &application,
            &test_session(),
            &test_launch_surroundings(Path::new("/run/seeddesk/applications/1-opener")),
            Path::new("/home/seedtest/project"),
            parameters,
            ApplicationHalf::Window,
        )
        .unwrap()
        .launch_settings()
        .collect::<Vec<_>>()
    };

    let empty = arguments_for(&BTreeMap::new());
    assert!(!empty.iter().any(|argument| argument.is_empty()));
    assert!(!empty
        .iter()
        .any(|argument| argument.as_bytes().starts_with(b"OPENED=")));

    let path = b"/home/seedtest/notes.txt";
    let filled = arguments_for(&BTreeMap::from([("path".to_owned(), path.to_vec())]));
    assert!(filled.contains(&OsString::from(OsStr::from_bytes(path))));
    assert!(filled.contains(&OsString::from("OPENED=file:///home/seedtest/notes.txt")));
}

/// Only the shell's own composition is asked whether it claims the
/// pointer. The desktop's stands under every window, so nothing it draws
/// could take the pointer from one even if it said it did.
#[test]
fn only_the_shells_composition_is_asked_to_claim_the_pointer() {
    let claiming = SolidSceneElement {
        rectangle: SceneRect::from_logical(rect(0, 0, 200, 100)),
        rgba: [10, 20, 30, 255],
        pointer_opaque: true,
    };
    let inside = crate::model::Point { x: 10.0, y: 10.0 };
    assert!(point_claimed_by_shell(&[claiming], &[], inside));
    // Desktop elements are never queried here; pointer-opaque desktop background elements are
    // rejected at the protocol boundary (proved by
    // `a_pointer_opaque_desktop_background_element_is_refused`).
    assert!(!point_claimed_by_shell(&[], &[], inside));
}

fn run_socket_guard_filter(data: &libc::seccomp_data) -> u32 {
    let filter = application_socket_guard_filter();
    let bytes = unsafe {
        std::slice::from_raw_parts(
            std::ptr::from_ref(data).cast::<u8>(),
            std::mem::size_of_val(data),
        )
    };
    let mut accumulator = 0_u32;
    let mut instruction = 0_usize;
    loop {
        let current = filter
            .get(instruction)
            .expect("the filter must return before its instruction pointer leaves the program");
        match u32::from(current.code) & 0x07 {
            class if class == libc::BPF_LD => {
                let offset = usize::try_from(current.k).unwrap();
                accumulator = u32::from_ne_bytes(
                    bytes[offset..offset + std::mem::size_of::<u32>()]
                        .try_into()
                        .unwrap(),
                );
                instruction += 1;
            }
            class if class == libc::BPF_JMP => {
                let condition = match u32::from(current.code) & 0xf0 {
                    operation if operation == libc::BPF_JEQ => accumulator == current.k,
                    operation if operation == libc::BPF_JGE => accumulator >= current.k,
                    operation if operation == libc::BPF_JGT => accumulator > current.k,
                    operation => {
                        panic!("unexpected socket-guard jump operation {operation:#x}")
                    }
                };
                instruction += 1 + usize::from(if condition { current.jt } else { current.jf });
            }
            class if class == libc::BPF_RET => return current.k,
            class => panic!("unexpected socket-guard instruction class {class:#x}"),
        }
    }
}

/// A reparented helper can outlive the launch leader holding its seccomp filter: dropping the
/// leader's record must leave the notification listener served, while cancelling the launch must
/// close it.
#[test]
fn a_socket_guard_follows_the_filtered_lineage_after_its_leader_exits() {
    let listener_hung_up_before = |peer: &UnixStream, deadline: Instant| {
        loop {
            let remaining =
                deadline.saturating_duration_since(seeddesk_test_seal::hang_guard::now());
            let timeout_ms =
                i32::try_from(remaining.as_nanos().div_ceil(1_000_000)).unwrap_or(i32::MAX);
            let mut watched = libc::pollfd {
                fd: peer.as_raw_fd(),
                events: libc::POLLIN,
                revents: 0,
            };
            let ready = unsafe { libc::poll(&raw mut watched, 1, timeout_ms) };
            if ready < 0 {
                let error = io::Error::last_os_error();
                if error.kind() == io::ErrorKind::Interrupted {
                    continue;
                }
                panic!("polling the test listener failed: {error}");
            }
            if watched.revents & libc::POLLHUP != 0 {
                return true;
            }
            if watched.revents & libc::POLLIN != 0 {
                let mut byte = [0_u8; 1];
                let received = unsafe {
                    // SAFETY: `peer` owns this live descriptor and `byte`
                    // is writable for the one byte `recv` may inspect.
                    libc::recv(
                        peer.as_raw_fd(),
                        byte.as_mut_ptr().cast(),
                        byte.len(),
                        libc::MSG_PEEK | libc::MSG_DONTWAIT,
                    )
                };
                if received == 0 {
                    return true;
                }
                if received < 0 {
                    let error = io::Error::last_os_error();
                    if error.kind() == io::ErrorKind::Interrupted {
                        continue;
                    }
                    if error.kind() != io::ErrorKind::WouldBlock {
                        panic!("inspecting the test listener failed: {error}");
                    }
                }
            }
            if ready == 0 || seeddesk_test_seal::hang_guard::passed(deadline) {
                return false;
            }
        }
    };

    let (cancelled_listener, cancelled_peer) = UnixStream::pair().unwrap();
    let cancelled =
        ApplicationSocketGuard::start(OwnedFd::from(cancelled_listener), "cancelled-launch", None)
            .unwrap();
    drop(cancelled);
    // The whole test suite starts processes on other threads. One can
    // briefly inherit this close-on-exec listener between fork and exec,
    // so allow that bounded handoff to finish before requiring hang-up.
    assert!(
        listener_hung_up_before(
            &cancelled_peer,
            seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(5))
        ),
        "explicit launch cancellation left its listener worker running"
    );

    let (inherited_listener, inherited_peer) = UnixStream::pair().unwrap();
    let mut inherited =
        ApplicationSocketGuard::start(OwnedFd::from(inherited_listener), "persistent-helper", None)
            .unwrap();
    inherited.outlive_launch_leader();
    drop(inherited);
    assert!(
        !listener_hung_up_before(&inherited_peer, seeddesk_test_seal::hang_guard::now()),
        "leader exit closed the listener while a filtered descendant remained"
    );
    // This is the fake listener's equivalent of the kernel's POLLHUP
    // after the last filtered descendant exits. The detached worker then
    // has no remaining resource or request to serve.
    drop(inherited_peer);
}

#[test]
fn the_socket_guard_sends_only_possible_numeric_x11_connections_to_userspace() {
    let answer =
        |architecture: u32, system_call: u32, first_argument: u64, address_length: usize| {
            let mut data = unsafe { std::mem::zeroed::<libc::seccomp_data>() };
            data.arch = architecture;
            data.nr = i32::try_from(system_call).unwrap();
            data.args[0] = first_argument;
            data.args[2] = u64::try_from(address_length).unwrap();
            run_socket_guard_filter(&data)
        };
    let native = |system_call: libc::c_long, address_length: usize| {
        answer(
            APPLICATION_SOCKET_GUARD_AUDIT_ARCH,
            u32::try_from(system_call).unwrap(),
            0,
            address_length,
        )
    };

    assert_eq!(native(libc::SYS_connect, 16), libc::SECCOMP_RET_ALLOW);
    assert_eq!(
        native(libc::SYS_connect, std::mem::size_of::<libc::sockaddr_in6>()),
        libc::SECCOMP_RET_ALLOW,
        "ordinary IPv6 must never pay a broker round trip"
    );
    for length in 19..=27 {
        assert_eq!(
            native(libc::SYS_connect, length),
            libc::SECCOMP_RET_USER_NOTIF
        );
    }
    assert_eq!(native(libc::SYS_connect, 29), libc::SECCOMP_RET_USER_NOTIF);
    assert_eq!(
        native(libc::SYS_connect, std::mem::size_of::<libc::sockaddr_un>()),
        libc::SECCOMP_RET_USER_NOTIF,
        "libxcb uses a full sockaddr_un for its filesystem fallback"
    );
    assert_eq!(native(libc::SYS_connect, 30), libc::SECCOMP_RET_ALLOW);
    assert_eq!(native(libc::SYS_write, 20), libc::SECCOMP_RET_ALLOW);
    assert_eq!(
        answer(
            APPLICATION_SOCKET_GUARD_AUDIT_ARCH,
            APPLICATION_SOCKET_GUARD_ALTERNATE_CONNECT,
            0,
            20,
        ),
        libc::SECCOMP_RET_USER_NOTIF
    );
    assert_eq!(
        answer(
            APPLICATION_SOCKET_GUARD_COMPAT_AUDIT_ARCH,
            APPLICATION_SOCKET_GUARD_COMPAT_CONNECT,
            0,
            20,
        ),
        libc::SECCOMP_RET_USER_NOTIF
    );
    assert_eq!(
        answer(
            APPLICATION_SOCKET_GUARD_COMPAT_AUDIT_ARCH,
            APPLICATION_SOCKET_GUARD_COMPAT_CONNECT,
            0,
            16,
        ),
        libc::SECCOMP_RET_ALLOW
    );
    #[cfg(target_arch = "x86_64")]
    {
        assert_eq!(
            answer(
                APPLICATION_SOCKET_GUARD_COMPAT_AUDIT_ARCH,
                APPLICATION_SOCKET_GUARD_COMPAT_SOCKETCALL,
                u64::from(APPLICATION_SOCKET_GUARD_SOCKETCALL_CONNECT),
                0,
            ),
            libc::SECCOMP_RET_USER_NOTIF
        );
        assert_eq!(
            answer(
                APPLICATION_SOCKET_GUARD_COMPAT_AUDIT_ARCH,
                APPLICATION_SOCKET_GUARD_COMPAT_SOCKETCALL,
                1,
                0,
            ),
            libc::SECCOMP_RET_ALLOW
        );
    }

    let mut wrong_architecture = unsafe { std::mem::zeroed::<libc::seccomp_data>() };
    wrong_architecture.arch = APPLICATION_SOCKET_GUARD_AUDIT_ARCH ^ 1;
    assert_eq!(
        run_socket_guard_filter(&wrong_architecture),
        libc::SECCOMP_RET_KILL_PROCESS
    );
}

#[cfg(target_arch = "x86_64")]
#[test]
fn an_i386_socketcall_connection_has_its_indirect_arguments_recovered() {
    let arguments = [7_u32, 0x1234_5678, 21];
    let mapping = unsafe {
        libc::mmap(
            std::ptr::null_mut(),
            4096,
            libc::PROT_READ | libc::PROT_WRITE,
            libc::MAP_PRIVATE | libc::MAP_ANONYMOUS | libc::MAP_32BIT,
            -1,
            0,
        )
    };
    assert_ne!(mapping, libc::MAP_FAILED);
    unsafe {
        std::ptr::copy_nonoverlapping(arguments.as_ptr(), mapping.cast::<u32>(), arguments.len());
    }
    let mut request = unsafe { std::mem::zeroed::<libc::seccomp_notif>() };
    request.pid = std::process::id();
    request.data.arch = APPLICATION_SOCKET_GUARD_COMPAT_AUDIT_ARCH;
    request.data.nr = i32::try_from(APPLICATION_SOCKET_GUARD_COMPAT_SOCKETCALL).unwrap();
    request.data.args[0] = u64::from(APPLICATION_SOCKET_GUARD_SOCKETCALL_CONNECT);
    request.data.args[1] = u64::try_from(mapping as usize).unwrap();

    let connection = application_socket_connect(&request).unwrap();
    assert_eq!(unsafe { libc::munmap(mapping, 4096) }, 0);
    assert_eq!(
        connection,
        Some(ApplicationSocketConnect {
            descriptor: 7,
            address: 0x1234_5678,
            address_length: 21,
        })
    );
}

#[test]
fn numeric_x11_addresses_name_both_the_display_and_socket_namespace() {
    let address = |family: libc::c_int, path: &[u8]| {
        let mut address = (family as libc::sa_family_t).to_ne_bytes().to_vec();
        address.extend_from_slice(path);
        address
    };
    let abstract_x0 = address(libc::AF_UNIX, b"\0/tmp/.X11-unix/X0");
    assert_eq!(
        numeric_x11_socket(&abstract_x0, abstract_x0.len()),
        Some(NumericX11Socket {
            display_number: 0,
            abstract_socket: true,
        })
    );
    let abstract_x27 = address(libc::AF_UNIX, b"\0/tmp/.X11-unix/X27");
    assert_eq!(
        numeric_x11_socket(&abstract_x27, abstract_x27.len()),
        Some(NumericX11Socket {
            display_number: 27,
            abstract_socket: true,
        })
    );

    let mut filesystem = address(libc::AF_UNIX, b"/tmp/.X11-unix/X8\0not-part-of-the-path");
    filesystem.resize(std::mem::size_of::<libc::sockaddr_un>(), 0);
    assert_eq!(
        numeric_x11_socket(&filesystem, filesystem.len()),
        Some(NumericX11Socket {
            display_number: 8,
            abstract_socket: false,
        })
    );

    for rejected in [
        address(libc::AF_INET, b"\0/tmp/.X11-unix/X0"),
        address(libc::AF_UNIX, b"\0/tmp/another-socket"),
        address(libc::AF_UNIX, b"\0/tmp/.X11-unix/X"),
        address(libc::AF_UNIX, b"\0/tmp/.X11-unix/X1.0"),
        address(libc::AF_UNIX, b"\0/tmp/.X11-unix/X4294967296"),
        address(libc::AF_UNIX, b"\0/tmp/.X11-unix/X0\0"),
    ] {
        assert_eq!(numeric_x11_socket(&rejected, rejected.len()), None);
    }
    assert_eq!(
        numeric_x11_socket(&abstract_x0, std::mem::size_of::<libc::sockaddr_un>() + 1),
        None
    );
}

#[test]
fn an_abstract_x_socket_falls_back_and_a_filesystem_one_reaches_the_kernel() {
    let mut report = X11FallbackReport::new(crate::clock::behaviour());
    let mut response_for = |path: &[u8]| {
        let mut address = (libc::AF_UNIX as libc::sa_family_t).to_ne_bytes().to_vec();
        address.extend_from_slice(path);
        let mut request = unsafe { std::mem::zeroed::<libc::seccomp_notif>() };
        request.id = 42;
        request.pid = std::process::id();
        request.data.arch = APPLICATION_SOCKET_GUARD_AUDIT_ARCH;
        request.data.nr = i32::try_from(libc::SYS_connect).unwrap();
        request.data.args[1] = u64::try_from(address.as_ptr() as usize).unwrap();
        request.data.args[2] = u64::try_from(address.len()).unwrap();
        answer_application_socket_request(&request, "terminal", Some(7), &mut report)
    };

    // Recording a fallback is only reporting: the one the report has stopped
    // writing a line for is refused exactly like the first.
    for _ in 0..2 {
        let abstract_response = response_for(b"\0/tmp/.X11-unix/X0");
        assert_eq!(abstract_response.id, 42);
        assert_eq!(abstract_response.error, -libc::ECONNREFUSED);
        assert_eq!(abstract_response.val, 0);
        assert_eq!(abstract_response.flags, 0);
    }

    let filesystem_response = response_for(b"/tmp/.X11-unix/X0\0");
    assert_eq!(filesystem_response.id, 42);
    assert_eq!(filesystem_response.error, 0);
    assert_eq!(filesystem_response.val, 0);
    assert_eq!(
        filesystem_response.flags,
        u32::try_from(libc::SECCOMP_USER_NOTIF_FLAG_CONTINUE).unwrap()
    );
}

#[test]
fn a_launch_records_each_clients_first_abstract_x_fallback_and_counts_the_rest() {
    let start = crate::clock::behaviour();
    let mut report = X11FallbackReport::new(start);
    let recorded =
        |decision: X11FallbackDecision| decision.record && decision.ended_interval_unrecorded == 0;
    let counted =
        |decision: X11FallbackDecision| !decision.record && decision.ended_interval_unrecorded == 0;

    // A client that keeps reconnecting is recorded once; a new one is still
    // recorded, because a new client being redirected is the evidence.
    assert!(recorded(report.observe(100, start)));
    assert!(counted(report.observe(100, start)));
    assert!(counted(report.observe(100, start)));
    assert!(recorded(report.observe(101, start)));

    // A launch starting a new client every second is bounded as well.
    let per_interval = u32::try_from(X11_FALLBACK_RECORDS_PER_INTERVAL).unwrap();
    for task in 102..100 + per_interval {
        assert!(recorded(report.observe(task, start)));
    }
    assert!(counted(report.observe(100 + per_interval, start)));
    assert!(counted(report.observe(100 + per_interval + 1, start)));

    // The count is said once the interval is over, and a client not yet
    // recorded is recorded again after it.
    let later = start + X11_FALLBACK_REPORT_INTERVAL;
    assert_eq!(
        report.observe(100 + per_interval, later),
        X11FallbackDecision {
            record: true,
            ended_interval_unrecorded: 4,
        }
    );
    assert!(counted(report.observe(100, later)));
    assert_eq!(report.finish(), 1);
    assert_eq!(report.finish(), 0);
}

#[test]
fn only_an_application_that_asked_for_an_x_server_is_given_a_display() {
    seeddesk_test_seal::seal_test!();
    let application = active_system_app(ApplicationSpec {
        working_directory: ApplicationWorkingDirectory::ProjectRoot,
        display_server: ApplicationDisplayServer::XWayland,
        ..system_app_spec("terminal")
    });
    let display_of = |x_display| {
        registered_application_command(
            &application,
            &test_session(),
            &LaunchSurroundings {
                x_display,
                ..test_launch_surroundings(Path::new("/run/seeddesk/applications/1-terminal"))
            },
            Path::new("/home/seedtest/project"),
            &BTreeMap::new(),
            ApplicationHalf::Window,
        )
        .unwrap()
        .launch_settings()
        .find(|argument| argument.as_bytes().starts_with(b"DISPLAY="))
        .expect("every application is told what DISPLAY it has, including that it has none")
    };
    assert_eq!(display_of(Some(7)), OsString::from("DISPLAY=:0"));
    // An empty DISPLAY is what makes an X11 client fail to connect rather
    // than reach whatever server happens to be at another number.
    assert_eq!(display_of(None), OsString::from("DISPLAY="));
}

/// Sets `XMODIFIERS` only when an input method is chosen (otherwise Xlib composes keys itself);
/// chosen IM vars (like Qt's Fcitx5 module) reach both Wayland and X11 unless overridden by the
/// app.
#[test]
fn a_launch_is_pointed_at_its_input_method_only_while_one_is_chosen() {
    seeddesk_test_seal::seal_test!();
    let application = |environment: BTreeMap<String, ApplicationValue>| {
        active_system_app(ApplicationSpec {
            working_directory: ApplicationWorkingDirectory::ProjectRoot,
            environment,
            display_server: ApplicationDisplayServer::XWayland,
            ..system_app_spec("terminal")
        })
    };
    let plain = application(BTreeMap::new());
    let settings_of = |application: &ActiveApplication,
                       x_display,
                       x_input_method,
                       input_method_environment: &[(String, String)]| {
        registered_application_command(
            application,
            &test_session(),
            &LaunchSurroundings {
                x_display,
                x_input_method,
                input_method_environment,
                ..test_launch_surroundings(Path::new("/run/seeddesk/applications/1-terminal"))
            },
            Path::new("/home/seedtest/project"),
            &BTreeMap::new(),
            ApplicationHalf::Window,
        )
        .unwrap()
        .launch_settings()
        .collect::<Vec<_>>()
    };
    let setting = |settings: &[OsString], name: &str| {
        let prefix = format!("{name}=");
        let mut found = settings
            .iter()
            .filter(|argument| argument.as_bytes().starts_with(prefix.as_bytes()));
        let value = found.next().cloned();
        assert!(found.next().is_none(), "{name} is set once");
        value
    };
    assert_eq!(
        setting(&settings_of(&plain, Some(7), true, &[]), "XMODIFIERS"),
        Some(OsString::from("XMODIFIERS=@im=SeedDesk"))
    );
    assert_eq!(
        setting(&settings_of(&plain, Some(7), false, &[]), "XMODIFIERS"),
        None
    );
    assert_eq!(
        setting(&settings_of(&plain, None, true, &[]), "XMODIFIERS"),
        None
    );

    let qt = [
        ("QT_IM_MODULE".to_owned(), "fcitx".to_owned()),
        ("QT_IM_MODULES".to_owned(), "wayland;fcitx".to_owned()),
    ];
    for x_display in [Some(7), None] {
        let settings = settings_of(&plain, x_display, true, &qt);
        assert_eq!(
            setting(&settings, "QT_IM_MODULE"),
            Some(OsString::from("QT_IM_MODULE=fcitx"))
        );
        assert_eq!(
            setting(&settings, "QT_IM_MODULES"),
            Some(OsString::from("QT_IM_MODULES=wayland;fcitx"))
        );
    }
    assert_eq!(
        setting(&settings_of(&plain, Some(7), false, &[]), "QT_IM_MODULE"),
        None
    );
    let own = application(BTreeMap::from([(
        "QT_IM_MODULE".to_owned(),
        ApplicationValue::Literal {
            text: "ibus".to_owned(),
        },
    )]));
    assert_eq!(
        setting(&settings_of(&own, None, true, &qt), "QT_IM_MODULE"),
        Some(OsString::from("QT_IM_MODULE=ibus"))
    );
}

/// Gives each app its own `XDG_RUNTIME_DIR` so D-Bus-activated services (like a keyring) do not
/// defer to another login session's daemon, fail to claim their bus name, and stall apps for the
/// full activation timeout.
#[test]
fn an_application_is_given_a_runtime_directory_of_its_own() {
    seeddesk_test_seal::seal_test!();
    let application = active_system_app(ApplicationSpec {
        display_server: ApplicationDisplayServer::XWayland,
        ..system_app_spec("terminal")
    });
    let session = test_session();
    let runtime_directory = Path::new("/run/seeddesk/applications/4-terminal");
    let arguments = registered_application_command(
        &application,
        &session,
        &LaunchSurroundings {
            wayland_display: Path::new("/run/seeddesk/wayland-1"),
            x_display: Some(1),
            ..test_launch_surroundings(runtime_directory)
        },
        Path::new("/home/seedtest/project"),
        &BTreeMap::new(),
        ApplicationHalf::Window,
    )
    .unwrap()
    .launch_settings()
    .collect::<Vec<_>>();

    assert!(arguments.contains(&OsString::from(
        "XDG_RUNTIME_DIR=/run/seeddesk/applications/4-terminal"
    )));
    assert!(arguments.contains(&OsString::from(
        "XAUTHORITY=/run/seeddesk/applications/4-terminal/Xauthority"
    )));
    assert!(
        !arguments.iter().any(|argument| argument
            == &OsString::from("XDG_RUNTIME_DIR=/run/user/1000")),
        "the login session's runtime directory belongs to whatever session of this user is running, not to this one"
    );
    // The sound server is the machine's rather than this desktop's, and is
    // what an application would otherwise lose by being moved off the
    // login session's runtime directory.
    assert!(arguments.contains(&OsString::from(
        "PULSE_SERVER=unix:/run/user/1000/pulse/native"
    )));
    assert!(arguments.contains(&OsString::from("PIPEWIRE_RUNTIME_DIR=/run/user/1000")));
    // The session identity the broker's performance record is filed under
    // travels with every launch, so a program's own measurement can be read
    // against that record for exactly this session.
    assert!(arguments.contains(&OsString::from(
        "SEEDDESK_RUN_ID=6f1d2c3b-4a59-4e6f-8d7c-1b2a3c4d5e6f"
    )));
}

/// Isolates `XDG_RUNTIME_DIR` per launch (not just per app) so a second launch's D-Bus-activated
/// keyring does not defer to the first launch's daemon and hang.
#[test]
fn every_launch_of_one_application_owns_a_different_runtime_directory() {
    assert_eq!(
        application_runtime_directory_name("terminal", 1),
        "1-terminal"
    );
    assert_ne!(
        application_runtime_directory_name("terminal", 1),
        application_runtime_directory_name("terminal", 2)
    );
    // The name is one path component, so a launch reaches its own
    // directory and nothing above it. Application identifiers are already
    // validated as safe lowercase names; this is what depends on that.
    for identifier in ["terminal", "file-manager", "a.b", "x_9"] {
        let name = application_runtime_directory_name(identifier, 7);
        assert_eq!(
            Path::new(&name).components().count(),
            1,
            "{name:?} must name exactly one directory"
        );
    }
}

struct XDisplayFixture {
    root: OwnedFd,
    held: OwnedFd,
    sockets: PathBuf,
    machine: tempfile::TempDir,
    _sockets_dir: Option<tempfile::TempDir>,
}

impl XDisplayFixture {
    #[track_caller]
    fn new() -> Self {
        let machine = tempfile::tempdir().unwrap();
        fs::create_dir(machine.path().join("tmp")).unwrap();
        let root = OwnedFd::from(File::open(machine.path()).unwrap());
        let sockets_dir = tempfile::tempdir().unwrap();
        let sockets = sockets_dir.path().to_path_buf();
        let held = OwnedFd::from(File::open(&sockets).unwrap());
        Self {
            root,
            held,
            sockets,
            machine,
            _sockets_dir: Some(sockets_dir),
        }
    }

    #[track_caller]
    fn under_machine() -> Self {
        let machine = tempfile::tempdir().unwrap();
        let sockets = machine.path().join("tmp/.X11-unix");
        fs::create_dir_all(&sockets).unwrap();
        let root = OwnedFd::from(File::open(machine.path()).unwrap());
        let held = OwnedFd::from(File::open(&sockets).unwrap());
        Self {
            root,
            held,
            sockets,
            machine,
            _sockets_dir: None,
        }
    }

    fn socket(&self, number: u32) -> PathBuf {
        self.sockets.join(format!("X{number}"))
    }

    #[track_caller]
    fn bind(&self, number: u32) -> UnixListener {
        UnixListener::bind(self.socket(number)).unwrap()
    }

    fn free(&self, in_use: impl IntoIterator<Item = u32>) -> anyhow::Result<u32> {
        free_x_display_number(&self.root, &self.held, in_use)
    }

    fn release(&self, number: u32) {
        release_x_display_number(&self.root, &self.held, number);
    }
}

#[test]
fn a_display_number_another_x_server_is_listening_on_is_never_chosen() {
    let fixture = XDisplayFixture::new();
    assert_eq!(
        fixture.free([]).unwrap(),
        0,
        "a machine running no X server at all has no free display number"
    );
    // The compositor library unlinks whatever stands at the number it is
    // given, so a number another graphical login is *listening* on must
    // never reach it: that unlink would take away that login's own server.
    let listening = (0..3)
        .map(|number| fixture.bind(number))
        .collect::<Vec<_>>();
    assert_eq!(
        fixture.free([]).unwrap(),
        3,
        "a display number another X server on this machine is listening on was offered"
    );
    // A lock file is deliberately not consulted: inside the namespace a
    // launch's server is started in, the directory holding those belongs to
    // this session and says nothing about the machine.
    seeddesk_atomic_file::write(fixture.sockets.join(".X3-lock"), b"").unwrap();
    assert_eq!(
        fixture.free([]).unwrap(),
        3,
        "a free display number was refused because of a file that says nothing about the machine"
    );
    drop(listening);
}

#[test]
fn a_full_x_listener_backlog_is_skipped_without_disturbing_its_socket() {
    seeddesk_test_seal::seal_test!();
    let _guard = seeddesk_test_seal::hang_guard::StallGuard::start(
        "probe a full X listener backlog",
        Duration::from_secs(120),
    );
    let fixture = XDisplayFixture::under_machine();
    let path = fixture.socket(0);
    let listener = crate::socket_end::EndOnDrop::new(UnixListener::bind(&path).unwrap());
    // Linux's Unix listener admits backlog + 1 connections. Retain both
    // without accepting either, and confirm the next connect cannot enter.
    assert_eq!(unsafe { libc::listen(listener.as_raw_fd(), 1) }, 0);
    let _queued =
        [0, 1].map(|_| crate::socket_end::EndOnDrop::new(UnixStream::connect(&path).unwrap()));
    assert_eq!(
        crate::unix_socket::probe_listener(&path)
            .unwrap_err()
            .kind(),
        io::ErrorKind::WouldBlock,
    );
    let inode = fs::symlink_metadata(&path).unwrap().ino();
    let lock = fixture.machine.path().join("tmp/.X0-lock");
    seeddesk_atomic_file::write(&lock, b"the other server's claim").unwrap();
    assert_eq!(fixture.free([]).unwrap(), 1);
    assert_eq!(fs::symlink_metadata(path).unwrap().ino(), inode);
    assert_eq!(fs::read(lock).unwrap(), b"the other server's claim");
}

#[test]
fn a_display_number_only_a_dead_server_left_behind_is_taken_back() {
    let fixture = XDisplayFixture::new();
    // Reclaims sockets left by killed X servers because refusing stale names would exhaust display
    // numbers in long sessions and shift `DISPLAY` between launches (which apps and the acceptance
    // harness read).
    let socket = fixture.socket(0);
    let abandoned = UnixListener::bind(&socket).unwrap();
    // Calls `shutdown()` rather than merely dropping the listener so any copy briefly inherited by
    // a parallel test fork stops listening too, leaving an abandoned socket path like a killed
    // server.
    assert_eq!(
        unsafe {
            // SAFETY: the listener owns this live socket descriptor and
            // shutdown does not take ownership of it.
            libc::shutdown(abandoned.as_raw_fd(), libc::SHUT_RDWR)
        },
        0,
        "could not abandon the test socket: {}",
        io::Error::last_os_error()
    );
    drop(abandoned);
    assert!(socket.exists());

    if x_display_number_listener(&fixture.held, 0) == XDisplayNumber::Listening {
        // Restricted build sandboxes can reject `connect()`; production conservatively leaves an
        // unprovable socket untouched, so verify the OS error rather than masking a
        // misclassification.
        let error = UnixStream::connect(&socket)
            .expect_err("an abandoned socket was reported as a live listener");
        assert_eq!(
            error.raw_os_error(),
            Some(libc::ENOSYS),
            "an abandoned socket was mistaken for a live listener: {error}"
        );
        assert_eq!(
            fixture.free([]).unwrap(),
            1,
            "an unprobeable socket name was removed without proof that it was abandoned"
        );
        assert!(socket.exists());
        return;
    }

    assert_eq!(
        fixture.free([]).unwrap(),
        0,
        "a display number nothing is listening on was refused to a launch"
    );
    assert!(
        !socket.exists(),
        "the name a dead server left behind was not taken back with its number"
    );
}

#[test]
fn every_x_display_number_being_in_use_is_reported_rather_than_guessed() {
    let fixture = XDisplayFixture::new();
    let listening = (0..MAX_X_DISPLAY_NUMBER)
        .map(|number| fixture.bind(number))
        .collect::<Vec<_>>();
    assert!(
        fixture.free([]).is_err(),
        "a launch would be started on a display number that is already listening"
    );
    drop(listening);
}

#[test]
fn a_retiring_x_server_keeps_its_number_until_its_instance_is_removed() {
    let fixture = XDisplayFixture::new();
    let retiring = fixture.bind(0);
    // stop_xwayland removes the socket immediately, but retains the instance
    // until the old manager delivers its final disconnected event.
    fixture.release(0);
    drop(retiring);
    assert_eq!(
        x_display_number_listener(&fixture.held, 0),
        XDisplayNumber::Free
    );
    let next = fixture.free([0]).unwrap();
    assert_eq!(next, 1, "a new launch could be held on the retiring server");
    let replacement = fixture.bind(next);
    assert_eq!(fixture.free([0, next]).unwrap(), 2);
    // Retirement frees only the old identity. The replacement's socket and
    // number remain its own, and the old number can now serve a later launch.
    assert_eq!(fixture.free([next]).unwrap(), 0);
    assert!(fixture.socket(next).exists());
    drop(replacement);
    assert!(fixture.free(0..MAX_X_DISPLAY_NUMBER).is_err());
}

#[test]
fn a_stopped_servers_display_number_becomes_available_again() {
    let fixture = XDisplayFixture::new();
    let listening = fixture.bind(0);
    assert_eq!(fixture.free([]).unwrap(), 1);
    // The number is also claimed where every other X server on this machine
    // looks, so one starting later cannot take it and unlink the socket.
    reserve_x_display_number(&fixture.root, 1);
    assert!(fixture.machine.path().join("tmp/.X1-lock").exists());
    // Giving the number back is what this session does when it stops a
    // server of its own, rather than leaving the name for the reclaim above
    // to notice later.
    drop(listening);
    fixture.release(1);
    assert!(!fixture.machine.path().join("tmp/.X1-lock").exists());
    fixture.release(0);
    assert_eq!(
        fixture.free([]).unwrap(),
        0,
        "the display number of a server that has stopped is still being refused"
    );
    // A name that is already gone is the ordinary case for a server that
    // shut down cleanly, and is not a fault.
    fixture.release(0);
    assert!(!fixture.socket(0).exists());
}

fn x_server_version_stub(directory: &Path, banner: &str, status: i32) -> PathBuf {
    let launcher = directory.join(XWAYLAND_LAUNCHER_NAME);
    seeddesk_test_seal::descriptors::write_executable(
        &launcher,
        format!("#!/bin/sh\nprintf '%s\\n' {banner}\nexit {status}\n").as_bytes(),
    )
    .unwrap();
    launcher
}

#[test]
fn the_installed_x_server_must_state_the_release_this_repository_pinned() {
    let directory = tempfile::tempdir().unwrap();
    let launcher = x_server_version_stub(
        directory.path(),
        &format!(
            "'The X.Org Foundation Xwayland Version {MANAGED_X_SERVER_VERSION} (12401013)\n{MANAGED_X_SERVER_BUILD}'"
        ),
        0,
    );
    require_managed_x_server_release(&launcher)
        .expect("the pinned release is accepted through its own launcher");
}

#[test]
fn the_x_server_launcher_runs_while_a_fork_taken_as_it_was_written_holds_everything() {
    // Avoids Linux `ETXTBSY` ("Text file busy"): if the broker wrote the launcher itself, a
    // concurrent thread's `fork()` could inherit the write fd and block exec until that fork execs;
    // a child writer holds nothing.
    let directory = tempfile::tempdir().unwrap();
    let launcher = directory.path().join(XWAYLAND_LAUNCHER_NAME);
    let holder = fork_when_a_copy_is_written();
    let written = write_executable_from_child(
        &launcher,
        format!(
            "#!/bin/sh\nprintf '%s\\n' 'Xwayland Version {MANAGED_X_SERVER_VERSION}\n{MANAGED_X_SERVER_BUILD}'\n"
        )
        .as_bytes(),
        "write a test X server launcher",
    );
    COPIED_FILE_WRITTEN.set(None);
    written.unwrap();
    let holder = holder.take();
    assert!(holder.is_some(), "the launcher was never written by a copy");
    assert_eq!(
        fs::metadata(&launcher).unwrap().permissions().mode() & 0o777,
        0o755
    );
    assert_eq!(
        fs::read_dir(directory.path()).unwrap().count(),
        1,
        "nothing staged is left beside the launcher"
    );

    require_managed_x_server_release(&launcher).expect(
        "a fork taken while the launcher was written holds nothing that keeps it from running",
    );
    drop(holder);
}

#[test]
fn an_unmodified_x_server_of_the_same_release_is_refused() {
    // Upstream Xwayland of `MANAGED_X_SERVER_VERSION` has explicit sync but still turns every X
    // cursor into an anonymous pixel surface, so version alone cannot prove the patched cursor
    // behavior the desktop relies on.
    let directory = tempfile::tempdir().unwrap();
    let launcher = x_server_version_stub(
        directory.path(),
        &format!("'Xwayland Version {MANAGED_X_SERVER_VERSION}'"),
        0,
    );
    let error = format!(
        "{:#}",
        require_managed_x_server_release(&launcher)
            .expect_err("the unmodified upstream server lacks cursor-name forwarding")
    );
    assert!(
        error.contains("X11 cursor support"),
        "the refusal must name the missing behavior in plain language: {error}"
    );
}

#[test]
fn an_x_server_of_another_release_is_refused_by_name() {
    // Older distro Xwayland works but lacks the explicit-sync protocol X11 clients need to signal
    // frame completion, which would silently reintroduce flicker if accepted.
    let directory = tempfile::tempdir().unwrap();
    let launcher = x_server_version_stub(
        directory.path(),
        "'The X.Org Foundation Xwayland Version 23.2.6 (12301006)'",
        0,
    );
    let error = format!(
        "{:#}",
        require_managed_x_server_release(&launcher)
            .expect_err("an older X server is not the pinned one")
    );
    assert!(
        error.contains(MANAGED_X_SERVER_VERSION) && error.contains("23.2.6"),
        "the refusal must name both the release found and the one required: {error}"
    );
}

#[test]
fn an_x_server_that_says_nothing_is_refused_rather_than_assumed() {
    // What a truncated, replaced, or wrong artifact looks like: something
    // that runs and is not an X server. It must not pass for one.
    let directory = tempfile::tempdir().unwrap();
    let silent = x_server_version_stub(directory.path(), "''", 0);
    assert!(
        require_managed_x_server_release(&silent).is_err(),
        "an executable that reports no release is not the pinned X server"
    );
    let failing = tempfile::tempdir().unwrap();
    let broken = x_server_version_stub(failing.path(), "'cannot start'", 3);
    let error = format!(
        "{:#}",
        require_managed_x_server_release(&broken)
            .expect_err("a server that will not run is not usable")
    );
    assert!(
        error.contains("cannot start"),
        "the refusal must carry what the server said: {error}"
    );
}

#[test]
fn what_the_x_server_said_is_reported_bounded_and_on_one_line() {
    // This text reaches the journal, so it is bounded and single-line by
    // construction rather than by whatever the server chose to print.
    let long = "x".repeat(1000);
    let summary = summarize_x_server_report(&format!("\n  {long}\nsecond line\n"));
    assert_eq!(summary.chars().count(), 200);
    assert!(!summary.contains('\n'));
    assert_eq!(
        summarize_x_server_report("   \n\n"),
        "(the X server said nothing)"
    );
}

#[test]
fn an_x_server_is_resolved_against_the_launchers_directory_alone() {
    // Security: Smithay spawns bare `Xwayland` (as root before privilege drop) using the child's
    // `PATH`, so the broker appends `launcher_dir` alone last; the launcher then drops privileges
    // and sets the server's `PATH`.
    let root = tempfile::tempdir().unwrap();
    let host = ApplicationHost {
        active_directory: root.path().join("active"),
        initial_directory: root.path().join("initial"),
        project_root: root.path().to_path_buf(),
    };
    let launcher_directory = x_server_search_path(&host);
    let machine_directory = root.path().join("machine");
    for (directory, says) in [
        (&launcher_directory, "launcher"),
        (&machine_directory, "machine"),
    ] {
        fs::create_dir_all(directory).unwrap();
        write_mode(
            &directory.join("Xwayland"),
            format!("#!/bin/sh\necho {says}\n"),
            0o755,
        );
    }
    let environment = x_server_environment(
        &host,
        &test_session(),
        &root.path().join("runtime"),
        // A GPU policy naming a search path of its own cannot move the
        // resolution either.
        &[("PATH".to_owned(), machine_directory.display().to_string())],
    );
    let paths = environment
        .iter()
        .filter(|(name, _)| name == "PATH")
        .collect::<Vec<_>>();
    assert_eq!(
        paths.last().map(|(_, value)| PathBuf::from(value)),
        Some(launcher_directory.clone()),
        "the last search path an X server is told is not the launcher's directory: {environment:?}"
    );

    // Exactly what Smithay does with it: the broker's own search path first,
    // here the machine's server, then what the broker states.
    let mut command = Command::new("Xwayland");
    command
        .env_clear()
        .env("PATH", &machine_directory)
        .envs(environment);
    let output = command.output().expect("resolve and start Xwayland");
    assert_eq!(
        String::from_utf8_lossy(&output.stdout),
        "launcher\n",
        "Xwayland was resolved against a search path other than the launcher's directory"
    );

    // And a launcher that is missing is a server that does not start, never
    // the machine's.
    fs::remove_file(launcher_directory.join("Xwayland")).unwrap();
    let mut command = Command::new("Xwayland");
    command
        .env_clear()
        .env("PATH", &machine_directory)
        .envs(x_server_environment(
            &host,
            &test_session(),
            &root.path().join("runtime"),
            &[],
        ));
    assert_eq!(
        command.output().map_err(|error| error.kind()).err(),
        Some(io::ErrorKind::NotFound),
        "with no launcher, something else was found and started"
    );
}

#[test]
fn an_x_server_draws_at_least_as_densely_as_the_finest_display() {
    // One X server serves all displays, so scale takes the max and rounds fractional scales up
    // (175% -> 2, never down to 1) to avoid magnified X windows.
    assert_eq!(x_device_scale([100]), 1);
    assert_eq!(x_device_scale([175]), 2);
    assert_eq!(x_device_scale([200]), 2);
    assert_eq!(x_device_scale([201]), 3);
    assert_eq!(x_device_scale([100, 175, 200]), 2);
    // A desktop with no display at all still answers, because an
    // application may be started before one is connected.
    assert_eq!(x_device_scale([]), 1);
    // Neither a nonsensical scale nor one far beyond any usable desktop
    // may make a client render a buffer nothing can draw from.
    assert_eq!(x_device_scale([0]), 1);
    assert_eq!(x_device_scale([100_000]), MAX_X_DEVICE_SCALE);
}

#[test]
fn an_x_server_states_its_scale_the_way_x11_toolkits_read_one() {
    let settings = x_device_scale_settings(2)
        .into_iter()
        .collect::<BTreeMap<_, _>>();
    let integer = |name: &str| match settings.get(name) {
        Some(XSettingValue::Integer(value)) => *value,
        other => panic!("{name} is {other:?} rather than an integer"),
    };
    // A toolkit that scales its whole interface by a resolution reads
    // this one, and 96 is the resolution X states an unscaled screen at.
    assert_eq!(integer("Xft/DPI"), 192 * 1024);
    // GDK scales the window instead, and measures its fonts against the
    // unscaled resolution so that it never applies both.
    assert_eq!(integer("Gdk/WindowScalingFactor"), 2);
    assert_eq!(integer("Gdk/UnscaledDPI"), 96 * 1024);

    // An unscaled desktop states exactly what an X server that was told
    // nothing would have assumed, so nothing about it is disturbed.
    let unscaled = x_device_scale_settings(1)
        .into_iter()
        .collect::<BTreeMap<_, _>>();
    assert_eq!(
        unscaled.get("Xft/DPI").map(|value| format!("{value:?}")),
        unscaled
            .get("Gdk/UnscaledDPI")
            .map(|value| format!("{value:?}"))
    );
}

#[test]
fn system_application_paths_reject_user_owned_files_and_symlink_components() {
    let root = tempfile::tempdir().unwrap();
    let executable = root.path().join("tool");
    write_mode(&executable, b"#!/bin/sh\nexit 0\n", 0o755);
    assert!(verify_stable_system_executable(&executable, "user-tool").is_err());

    let link = root.path().join("linked-tool");
    std::os::unix::fs::symlink("/usr/bin/true", &link).unwrap();
    assert!(verify_stable_system_executable(&link, "linked-tool").is_err());
}

#[test]
fn generation_control_reads_kernel_peer_credentials_and_caches_the_process_instance() {
    let _socket_guard = LOCAL_SOCKET_TEST_LOCK
        .lock()
        .expect("local socket test lock");
    let (left, right) = UnixStream::pair().unwrap();
    let expected_uid = unsafe { libc::geteuid() };
    let expected_pid = std::process::id();
    let expected_start = process_start_ticks(expected_pid).expect("read this process");
    assert_eq!(unix_peer_uid(&left).unwrap(), expected_uid);
    assert_eq!(unix_peer_uid(&right).unwrap(), expected_uid);
    assert_eq!(unix_peer_pid(&left).unwrap(), expected_pid);
    assert_eq!(unix_peer_pid(&right).unwrap(), expected_pid);

    let peer = SocketPeerProcess::capture(&left).expect("socket-bound process identity");
    let state = ClientState::with_peer(None, Some(expected_pid), Some(peer));
    assert_eq!(state.peer_pid, Some(expected_pid));
    assert_eq!(
        state.observed_peer_process(),
        Some(ObservedProcess {
            pid: expected_pid,
            start_ticks: expected_start,
        })
    );
}

#[test]
fn observed_client_process_refuses_missing_or_reused_peer_identity() {
    let pid = std::process::id();
    let mut state = ClientState::for_application(None);
    assert_eq!(state.observed_peer_process(), None);
    // A real live numeric PID is still no authority without its socket-bound
    // handle. Changing that diagnostic field cannot manufacture an identity.
    state.peer_pid = Some(pid);
    assert_eq!(state.observed_peer_process(), None);
    state.peer_pid = Some(u32::MAX);
    assert_eq!(state.observed_peer_process(), None);
}

// External supervisor owns/reaps both children (avoiding process-global subreaper state in the test
// runner); tests that an inherited socket stays usable after the credential peer exits and is
// reaped.
const SOCKET_PEER_FIXTURE: &str = r#"
import array, os, signal, socket, sys
def interrupted(signum, frame): raise RuntimeError('socket peer fixture interrupted')
signal.signal(signal.SIGTERM, interrupted)
signal.signal(signal.SIGALRM, interrupted)
signal.alarm(45)
children = set()
control, sender = socket.socketpair()
try:
    origin = os.fork()
    if origin == 0:
        children.clear()
        control.close()
        stream = socket.socket(socket.AF_UNIX)
        stream.connect(sys.argv[1])
        sender.sendmsg([b'H'], [(socket.SOL_SOCKET, socket.SCM_RIGHTS, array.array('i', [stream.fileno()]))])
        sender.recv(1)
        os._exit(0)
    children.add(origin)
    sender.close()
    _, ancillary, _, _ = control.recvmsg(1, socket.CMSG_SPACE(4))
    descriptors = array.array('i')
    descriptors.frombytes(ancillary[0][2])
    stream = socket.socket(fileno=descriptors[0])
    holder = os.fork()
    if holder == 0:
        children.clear()
        control.close()
        while stream.recv(1): stream.sendall(b'H')
        os._exit(0)
    children.add(holder)
    stream.close()
    print(origin, flush=True)
    origin_exited = False
    origin_status = 0
    for command in sys.stdin:
        if origin in children:
            if command.strip() == 'killed':
                os.waitid(os.P_PID, origin, os.WEXITED | os.WNOWAIT)
                origin_exited = True
                origin_status = signal.SIGKILL
            if not origin_exited:
                control.sendall(b'X')
                os.waitid(os.P_PID, origin, os.WEXITED | os.WNOWAIT)
                origin_exited = True
            if command.strip() == 'zombie':
                print('exited', flush=True)
                continue
            assert os.waitpid(origin, 0) == (origin, origin_status)
            children.remove(origin)
        if command.strip() == 'finish':
            assert os.waitpid(holder, 0) == (holder, 0)
            children.remove(holder)
            print('finished', flush=True)
            break
        print('reaped', flush=True)
finally:
    for child in children:
        try: os.kill(child, signal.SIGKILL)
        except ProcessLookupError: pass
        os.waitpid(child, 0)
"#;

struct SocketPeerFixture {
    supervisor: Child,
    output: io::BufReader<ChildStdout>,
    stream: Option<UnixStream>,
    origin: u32,
    _directory: tempfile::TempDir,
}

impl SocketPeerFixture {
    fn start() -> Self {
        let directory = tempfile::tempdir().unwrap();
        let path = directory.path().join("peer");
        let listener = UnixListener::bind(&path).unwrap();
        let mut supervisor = Command::new("python3")
            .args(["-c", SOCKET_PEER_FIXTURE])
            .arg(&path)
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .process_group(0)
            .spawn()
            .unwrap();
        let output = io::BufReader::new(supervisor.stdout.take().unwrap());
        let mut fixture = Self {
            supervisor,
            output,
            stream: None,
            origin: 0,
            _directory: directory,
        };
        fixture.origin = fixture.line().parse().expect("credential origin PID");
        let (stream, _) = listener.accept().unwrap();
        stream
            .set_read_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        stream
            .set_write_timeout(Some(Duration::from_secs(10)))
            .unwrap();
        fixture.stream = Some(stream);
        fixture
    }

    #[track_caller]
    fn line(&mut self) -> String {
        let mut line = String::new();
        self.output.read_line(&mut line).unwrap();
        line.trim().to_owned()
    }

    #[track_caller]
    fn send_command(&mut self, command: &[u8], expected_reply: &str) {
        self.supervisor
            .stdin
            .as_mut()
            .unwrap()
            .write_all(command)
            .unwrap();
        assert_eq!(self.line(), expected_reply);
    }

    #[track_caller]
    fn reap_origin(&mut self) {
        self.send_command(b"exit\n", "reaped");
    }

    #[track_caller]
    fn exit_origin_without_reaping(&mut self) {
        self.send_command(b"zombie\n", "exited");
        assert_eq!(process_state_and_start_ticks(self.origin).unwrap().0, 'Z');
    }

    #[track_caller]
    fn require_inherited_connection(&mut self) {
        let stream = self.stream.as_mut().unwrap();
        stream.write_all(b"H").unwrap();
        let mut reply = [0];
        stream.read_exact(&mut reply).unwrap();
        assert_eq!(&reply, b"H");
        assert_eq!(unix_peer_pid(stream).unwrap(), self.origin);
    }

    #[track_caller]
    fn finish(&mut self) {
        drop(self.stream.take());
        self.send_command(b"finish\n", "finished");
        assert!(self.supervisor.wait().unwrap().success());
    }
}

impl Drop for SocketPeerFixture {
    fn drop(&mut self) {
        drop(self.stream.take());
        if let Some(input) = self.supervisor.stdin.as_mut() {
            let _ = input.write_all(b"finish\n");
        }
        // Its watchdog and finally block bound startup failures and reap its
        // own children too; normal teardown receives EOF and finishes at once.
        let _ = self.supervisor.wait();
    }
}

#[test]
fn force_quit_uses_only_the_original_socket_peer_and_leaves_an_inherited_holder_alive() {
    let mut fixture = SocketPeerFixture::start();
    let peer = SocketPeerProcess::capture(fixture.stream.as_ref().unwrap()).expect("live peer");
    assert!(peer.can_terminate());
    peer.force_quit()
        .expect("SIGKILL through the socket peer pidfd");
    fixture.send_command(b"killed\n", "reaped");
    assert_eq!(peer.observe(), None);
    assert_eq!(
        peer.force_quit().unwrap_err().raw_os_error(),
        Some(libc::ESRCH)
    );
    // The live sibling inherited the connection, but never became its peer.
    // It still answers, so the signal neither followed the descriptor nor
    // widened to the launch/process group.
    fixture.require_inherited_connection();
    fixture.finish();
}

#[test]
fn observed_client_process_does_not_recover_an_identity_after_peer_exit() {
    let mut fixture = SocketPeerFixture::start();
    let stream = fixture.stream.as_ref().unwrap();
    let peer = SocketPeerProcess::capture(stream).expect("live socket peer");
    let identity = peer.observe().unwrap();
    assert_eq!(identity.pid, fixture.origin);
    let state = ClientState::with_peer(None, Some(fixture.origin), Some(peer));
    assert_eq!(state.observed_peer_process(), Some(identity));
    fixture.exit_origin_without_reaping();
    assert_eq!(state.observed_peer_process(), None);
    fixture.reap_origin();
    fixture.require_inherited_connection();
    assert_eq!(state.observed_peer_process(), None);
    assert!(SocketPeerProcess::capture(fixture.stream.as_ref().unwrap()).is_none());
    fixture.finish();
}

#[test]
fn socket_peer_process_rejects_exit_during_application_attribution() {
    let mut fixture = SocketPeerFixture::start();
    let peer = SocketPeerProcess::capture(fixture.stream.as_ref().unwrap()).unwrap();
    let result = peer.inspect_while_live(|identity| {
        assert_eq!(identity.pid, fixture.origin);
        fixture.reap_origin();
        "an ancestry result collected while the peer exited"
    });
    assert_eq!(result, None);
    fixture.require_inherited_connection();
    fixture.finish();
}

#[test]
fn socket_peer_process_keeps_numeric_diagnostics_separate_from_authority() {
    let _socket_guard = LOCAL_SOCKET_TEST_LOCK.lock().unwrap();
    let (stream, _other) = UnixStream::pair().unwrap();
    let peer = SocketPeerProcess::capture(&stream).unwrap();
    let identity = peer.observe().unwrap();
    let state = ClientState::with_peer(None, Some(u32::MAX), Some(peer));
    assert_eq!(state.observed_peer_process(), Some(identity));
}

#[test]
fn process_ancestry_association_walks_parents_and_rejects_descendants() {
    let this_process = std::process::id();
    let parent = process_parent_id(this_process).expect("read the test runner parent");
    assert!(process_descends_from(this_process, this_process));
    assert!(process_descends_from(this_process, parent));
    assert!(!process_descends_from(parent, this_process));
    assert!(!process_descends_from(0, parent));
    assert!(!process_descends_from(this_process, 0));

    if let Ok(grandparent) = process_parent_id(parent) {
        if grandparent > 0 {
            assert!(process_descends_from(this_process, grandparent));
        }
    }
}

#[test]
fn application_role_reporter_must_remain_in_the_original_launch_group() {
    let mut launch = Command::new("/bin/sh")
        .args(["-c", "/usr/bin/sleep 30 & printf '%s\\n' \"$!\"; wait"])
        .stdout(Stdio::piped())
        .process_group(0)
        .spawn()
        .unwrap();
    let launch_pid = launch.id();
    let mut output = io::BufReader::new(launch.stdout.take().unwrap());
    let mut descendant = String::new();
    output.read_line(&mut descendant).unwrap();
    let descendant = descendant.trim().parse::<u32>().unwrap();
    drop(output);

    assert!(process_is_launch_group_member(launch_pid, launch_pid));
    assert!(process_is_launch_group_member(descendant, launch_pid));

    let separate = Command::new("/usr/bin/sleep")
        .arg("infinity")
        .process_group(0)
        .spawn()
        .unwrap();
    let separate_pid = separate.id();
    assert!(!process_is_launch_group_member(separate_pid, launch_pid));

    terminate_child_process_group(separate, "separate role-reporter test group");
    terminate_child_process_group(launch, "application role-reporter test group");
}

#[test]
fn delegated_service_identity_must_match_the_relay_launch() {
    let alpha = application_identity("alpha", 101);
    let beta = application_identity("beta", 202);
    assert_eq!(
        desktop_service_identity(301, Some(302), Some(alpha.clone()), Some(alpha.clone())).unwrap(),
        alpha
    );
    assert_eq!(
        desktop_service_identity(301, Some(302), Some(alpha.clone()), Some(beta)).unwrap_err(),
        "delegated_origin_mismatch"
    );
    assert_eq!(
        desktop_service_identity(301, None, Some(alpha.clone()), None).unwrap(),
        alpha
    );

    let unknown = desktop_service_identity(301, Some(302), None, None).unwrap();
    assert_eq!(unknown.application_id, "Unknown application");
    assert!(matches!(
        unknown.instance,
        DesktopApplicationInstance::Process { pid: 301, .. }
    ));

    let forged = desktop_service_identity(301, Some(302), None, Some(alpha.clone())).unwrap();
    assert_eq!(forged.application_id, "Unknown application");
    assert!(matches!(
        forged.instance,
        DesktopApplicationInstance::Process { pid: 301, .. }
    ));

    let bus_scoped = desktop_service_identity(301, Some(302), Some(alpha.clone()), None)
        .expect("an untracked sender can still ask with fresh consent");
    assert_eq!(bus_scoped.application_id, "Unknown application");
    assert_eq!(bus_scoped.instance, alpha.instance);
}

#[test]
fn an_active_desktop_relay_uses_only_the_brokers_process_identity() {
    let tracked = application_identity("seedterm", 101);
    assert_eq!(
        active_desktop_service_identity(301, Some(tracked.clone()), u32::MAX).unwrap(),
        tracked,
        "a broker-tracked launch already carries its immutable identity"
    );

    let pid = std::process::id();
    let uid = unsafe { libc::geteuid() };
    let unknown = active_desktop_service_identity(pid, None, uid)
        .expect("this exact same-user process is still safely describable");
    assert_eq!(unknown.application_id, UNNAMED_APPLICATION);
    assert_eq!(unknown.launch_pid, pid);
    assert_eq!(
        unknown.instance,
        DesktopApplicationInstance::Process {
            pid,
            start_ticks: process_start_ticks(pid).unwrap(),
        }
    );
    assert_eq!(
        active_desktop_service_identity(pid, None, uid ^ 1).unwrap_err(),
        "active_desktop_origin_user_mismatch"
    );
    assert_eq!(
        active_desktop_service_identity(u32::MAX, None, uid).unwrap_err(),
        "active_desktop_origin_disappeared"
    );
}

#[test]
fn an_unnamed_process_is_reported_by_the_file_it_runs() {
    let program = process_program(std::process::id());
    assert!(
        program.starts_with('/'),
        "a live process is named by the file it runs, not by {program}"
    );
    assert_eq!(process_program(u32::MAX), "unreadable");
}

/// An installed program is attested only for a live process running a file
/// root owns outright, found at the same path outside any sandbox. A build of
/// the account's own, a vanished process and a reused PID never are.
#[test]
fn only_a_protected_system_file_is_attested_as_an_installed_program() {
    use std::os::unix::fs::MetadataExt;
    let own = described_process(std::process::id());
    assert_eq!(installed_program_file(&own), None, "{own:?}");
    assert_eq!(installed_program_file(&described_process(u32::MAX)), None);

    let mut child = std::process::Command::new("/usr/bin/sleep")
        .arg("infinity")
        .spawn()
        .expect("start a system program");
    let described = described_process(child.id());
    let attested = installed_program_file(&described);
    let reused = installed_program_file(&DesktopServiceProcess {
        start_ticks: described.start_ticks + 1,
        ..described.clone()
    });
    child.kill().expect("end the system program");
    child.wait().expect("reap the system program");

    let file = std::fs::canonicalize("/usr/bin/sleep").unwrap();
    // A sealed test can see root's files under the overflow owner, where the
    // broker would rightly attest nothing.
    let protected = file.ancestors().all(|path| {
        std::fs::metadata(path)
            .is_ok_and(|metadata| metadata.uid() == 0 && metadata.mode() & 0o022 == 0)
    });
    // A test sandbox may hold `/usr` on any filesystem; only a local one is
    // asked.
    let local = !nonlocal_mount_on_path(
        &std::fs::read_to_string("/proc/self/mountinfo").unwrap(),
        &file,
    );
    assert_eq!(
        attested,
        (protected && local).then(|| file.display().to_string()),
        "{described:?}"
    );
    assert_eq!(reused, None, "another process at the same PID");
}

const MOUNT_TABLE: &str = "\
22 1 8:2 / / rw,relatime shared:1 - ext4 /dev/sda2 rw
30 22 0:40 / /run/seeddesk-filesystems/1000 rw,nosuid shared:5 - tmpfs tmpfs rw,mode=700
31 30 0:41 / /run/seeddesk-filesystems/1000/0123456789abcdef0123456789abcdef rw,nosuid shared:6 - fuse.sshfs host: rw
40 22 0:50 / /srv/nas rw shared:7 - nfs4 nas:/export rw
41 22 0:51 / /mnt/a rw shared:8 - fuse thing rw
42 41 0:52 / /mnt/a/inner rw shared:9 - tmpfs tmpfs rw
43 22 0:53 / /mnt/with\\040space rw shared:10 - fuseblk /dev/sdb1 rw
44 22 0:54 / /mnt/b rw shared:11 - fuse.gvfs gvfsd-fuse rw
45 22 7:1 / /snap/tool/1 ro shared:12 - squashfs /dev/loop1 ro
46 22 0:55 / /opt/odd rw shared:13 - weirdfs odd rw
47 22 0:56 / /live rw shared:14 - overlay overlay rw
";

/// On the broker's loop, nothing is asked of a filesystem whose type is not
/// a listed local one: a path is local only when no mount at it or above it
/// is of another type, whichever mount is nested inside which.
#[test]
fn a_program_path_is_local_only_when_no_mount_at_or_above_it_is_nonlocal() {
    for local in ["/usr/bin/sleep", "/mnt/bx/tool", "/snap/tool/1/bin/tool"] {
        assert!(
            !nonlocal_mount_on_path(MOUNT_TABLE, Path::new(local)),
            "{local}"
        );
    }
    for nonlocal in [
        "/run/seeddesk-filesystems/1000/0123456789abcdef0123456789abcdef/bin/tool",
        "/srv/nas",
        "/srv/nas/bin/tool",
        "/mnt/a/inner/tool",
        "/mnt/with space/tool",
        "/opt/odd/tool",
        "/live/usr/bin/tool",
    ] {
        assert!(
            nonlocal_mount_on_path(MOUNT_TABLE, Path::new(nonlocal)),
            "{nonlocal}"
        );
    }
    let malformed = format!("{MOUNT_TABLE}not a mount\n");
    assert!(nonlocal_mount_on_path(
        &malformed,
        Path::new("/usr/bin/sleep")
    ));
}

/// A caller's `/.flatpak-info` is read through its root only when both its
/// visible root (the last mount at `/`) and every mount at `/.flatpak-info`
/// are of a local filesystem type.
#[test]
fn a_callers_root_is_local_only_when_its_last_root_mount_is() {
    let rooted = |filesystem: &str| {
        format!("{MOUNT_TABLE}60 47 0:60 / / rw shared:20 - {filesystem} root rw\n")
    };
    let with_info_mount = |filesystem: &str| {
        format!(
            "{}61 60 0:61 / /.flatpak-info ro - {filesystem} info ro\n",
            rooted("tmpfs")
        )
    };
    assert!(!flatpak_identity_not_local(&rooted("tmpfs")));
    assert!(!flatpak_identity_not_local(MOUNT_TABLE));
    for nonlocal in ["fuse.fuse-overlayfs", "overlay", "weirdfs"] {
        assert!(flatpak_identity_not_local(&rooted(nonlocal)), "{nonlocal}");
    }
    assert!(flatpak_identity_not_local(
        "41 22 0:51 / /mnt/a rw shared:8 - ext4 /dev/sda3 rw\n"
    ));
    // Mounts on `/.flatpak-info` itself: local tmpfs is accepted, while
    // non-local mounts (even underneath a tmpfs overmount) are refused.
    assert!(!flatpak_identity_not_local(&with_info_mount("tmpfs")));
    for nonlocal in ["fuse", "nfs4", "overlay"] {
        assert!(
            flatpak_identity_not_local(&with_info_mount(nonlocal)),
            "{nonlocal}"
        );
    }
    let fuse_under_tmpfs = format!(
        "{}62 61 0:62 / /.flatpak-info ro - tmpfs over ro\n",
        with_info_mount("fuse")
    );
    assert!(flatpak_identity_not_local(&fuse_under_tmpfs));
    let fuse_elsewhere = format!(
        "{}61 60 0:61 / /mnt/remote ro - fuse remote ro\n",
        rooted("tmpfs")
    );
    assert!(!flatpak_identity_not_local(&fuse_elsewhere));
}

#[test]
fn only_listed_types_are_local_filesystems() {
    for local in [
        "ext2", "ext3", "ext4", "xfs", "btrfs", "f2fs", "jfs", "nilfs2", "zfs", "bcachefs", "vfat",
        "msdos", "exfat", "ntfs3", "ntfs", "hfsplus", "iso9660", "udf", "squashfs", "erofs",
        "cramfs", "romfs", "tmpfs", "ramfs", "rootfs",
    ] {
        assert!(local_filesystem(local), "{local}");
    }
    for other in [
        "fuse",
        "fuse.sshfs",
        "fuseblk",
        "fuseblk.ntfs-3g",
        "nfs4",
        "9p",
        "virtiofs",
        "vboxsf",
        "gfs2",
        "autofs",
        "overlay",
        "ecryptfs",
        "weirdfs",
        "",
    ] {
        assert!(!local_filesystem(other), "{other}");
    }
}

/// The folders above a program file are looked at from `/` downward, and
/// the walk stops at the first one the account owns: nothing below it, where
/// the account could have mounted anything, is asked.
#[test]
fn the_folder_walk_goes_down_from_the_root_and_stops_at_an_account_folder() {
    let mut asked = Vec::new();
    let protected = protected_folders(
        Path::new("/run/seeddesk-filesystems/1000/0123456789abcdef0123456789abcdef/bin/tool"),
        |folder| {
            asked.push(folder.to_path_buf());
            let owner = if folder == Path::new("/run/seeddesk-filesystems/1000") {
                1000
            } else {
                0
            };
            Some((owner, 0o755, true))
        },
    );
    assert!(!protected);
    assert_eq!(
        asked,
        [
            "/",
            "/run",
            "/run/seeddesk-filesystems",
            "/run/seeddesk-filesystems/1000"
        ]
        .map(PathBuf::from)
    );
}

/// Untrusted `/proc` paths can be arbitrarily long/weird; bounds them to fit the protocol while
/// keeping the identifying tail for consent prompts.
#[test]
fn a_described_program_is_bounded_and_keeps_the_name_that_identifies_it() {
    let described = described_process(std::process::id());
    assert_eq!(described.pid, std::process::id());
    assert!(
        described.program.contains("seeddesk") || described.program.starts_with('['),
        "this test process is described by the file it runs: {described:?}"
    );

    // A process that has already gone is still described, because the
    // question it asked outlives it.
    let vanished = described_process(u32::MAX);
    assert!(!vanished.program.is_empty());

    let origin = DesktopServiceOrigin {
        installed_program: Default::default(),
        confined_application: None,
        service_context: BTreeMap::new(),
        peer: described,
        delegated: Some(vanished),
        bus_application_id: Some("desktop-entry".to_owned()),
    };
    assert!(origin.is_bounded());
    assert_eq!(
        origin.delegated.as_ref().map(|process| process.pid),
        Some(u32::MAX),
        "the relay header names the program that asked; the peer only carried it"
    );
}

#[test]
fn a_long_or_control_laden_program_path_is_cut_to_its_own_name() {
    let bounded = |program: &str| {
        let described = DesktopServiceProcess {
            pid: 1,
            start_ticks: 10,
            program: program.to_owned(),
        };
        DesktopServiceOrigin {
            installed_program: Default::default(),
            confined_application: None,
            service_context: BTreeMap::new(),
            peer: described,
            delegated: None,
            bus_application_id: None,
        }
        .is_bounded()
    };
    assert!(bounded("/usr/bin/example"));
    assert!(!bounded("/usr/bin/two\nlines"));
    assert!(!bounded(&"x".repeat(MAX_DESKTOP_SERVICE_PROGRAM_BYTES + 1)));
    assert!(!bounded(""));

    // What the broker actually writes always passes that check, and a path
    // too long to carry keeps the end a person reads.
    let long = format!("/usr/lib/{}/quiet-helper", "vendor/".repeat(64));
    let cut = bounded_program(long);
    assert!(bounded(&cut), "the broker's own output is inside the bound");
    assert!(
        cut.ends_with("/quiet-helper"),
        "a cut path keeps the program's own name: {cut}"
    );
    assert!(cut.starts_with('…'), "and says that it was cut: {cut}");
    assert_eq!(
        bounded_program("/usr/bin/two\nlines".to_owned()),
        "/usr/bin/twolines",
        "a control character never reaches a drawn line"
    );
    assert_eq!(bounded_program("\u{1}\u{2}".to_owned()), "unreadable");
}

#[test]
fn application_probes_share_the_preparation_deadline() {
    let deadline = OperationDeadline::after(MAX_GENERATION_SNAPSHOT_DURATION, "test preparation");
    // Model executable startup delayed beyond the standalone probe allowance.
    // This is a positive completion check, not a speed assertion: the existing
    // preparation budget still bounds a child that never answers.
    let delay = (BUILD_ID_PROBE_TIMEOUT + Duration::from_millis(100)).as_secs_f64();
    let output = bounded_application_probe_output(
        Command::new("/bin/sh").args([
            "-c",
            "sleep \"$1\"; printf 'delayed-build\\n'",
            "delayed-build-probe",
            &delay.to_string(),
        ]),
        Some(&deadline),
        MAX_BUILD_ID_OUTPUT_BYTES,
        "delayed application identity",
    )
    .unwrap();
    assert!(output.status.success());
    assert_eq!(
        probed_build_identity("delayed application", &output.stdout).unwrap(),
        "delayed-build"
    );
}

#[test]
fn a_copied_application_runs_while_a_fork_taken_during_its_copy_holds_everything() {
    // A child process writes the replacement copy so a concurrent broker fork never inherits the
    // write fd and triggers `ETXTBSY` during build-ID probing.
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("replacement");
    seeddesk_atomic_file::write(&source, "#!/bin/sh\nprintf 'written-build\\n'\n").unwrap();
    let target = directory.path().join("active");
    let holder = fork_when_a_copy_is_written();
    let copied = copy_active_application(
        &source,
        &target,
        BundledApplicationOrigin::IndependentSource,
        None,
    );
    COPIED_FILE_WRITTEN.set(None);
    copied.unwrap();
    let holder = holder.take();
    assert!(
        holder.is_some(),
        "the application was never written by a copy"
    );

    let deadline = OperationDeadline::after(MAX_GENERATION_SNAPSHOT_DURATION, "test preparation");
    let output = bounded_application_probe_output(
        &mut Command::new(&target),
        Some(&deadline),
        MAX_BUILD_ID_OUTPUT_BYTES,
        "copied application identity",
    )
    .expect("a fork taken during the copy holds nothing that keeps it from running");
    drop(holder);
    assert_eq!(
        probed_build_identity("copied application", &output.stdout).unwrap(),
        "written-build"
    );
}

#[test]
fn a_copy_made_by_a_child_is_exclusive_and_stops_past_its_limit() {
    let directory = tempfile::tempdir().unwrap();
    let source = directory.path().join("source");
    seeddesk_atomic_file::write(&source, b"0123456789").unwrap();
    let open_source = || File::open(&source).unwrap();

    let whole = directory.path().join("whole");
    assert_eq!(
        copy_into_new_file_from_child(open_source(), &whole, 10, None, "copy the whole file")
            .unwrap(),
        10
    );
    assert_eq!(fs::read(&whole).unwrap(), b"0123456789");
    assert_eq!(
        fs::metadata(&whole).unwrap().permissions().mode() & 0o777,
        0o600
    );

    let cut = directory.path().join("cut");
    assert_eq!(
        copy_into_new_file_from_child(open_source(), &cut, 4, None, "copy past the limit").unwrap(),
        5,
        "a copy stops one byte past its limit, so the caller sees it was exceeded"
    );

    let error = copy_into_new_file_from_child(open_source(), &whole, 10, None, "copy over a file")
        .unwrap_err();
    assert!(
        format!("{error:#}").contains("copy over a file exited with"),
        "{error:#}"
    );
    assert_eq!(
        fs::read(&whole).unwrap(),
        b"0123456789",
        "nothing is overwritten"
    );
}

#[test]
fn application_probes_do_not_renew_an_expired_preparation_deadline() {
    let deadline = OperationDeadline::after(Duration::ZERO, "spent preparation");
    let error = bounded_application_probe_output(
        &mut Command::new("/nonexistent-seeddesk-probe-must-not-start"),
        Some(&deadline),
        MAX_BUILD_ID_OUTPUT_BYTES,
        "expired application identity",
    )
    .unwrap_err();
    assert!(format!("{error:#}").contains("exceeded the spent preparation deadline"));
}

#[test]
fn application_probes_cannot_wait_past_preparation() {
    let deadline = OperationDeadline::after(Duration::from_millis(100), "test preparation");
    let error = bounded_application_probe_output(
        Command::new("/bin/sh").args(["-c", "while :; do :; done"]),
        Some(&deadline),
        MAX_BUILD_ID_OUTPUT_BYTES,
        "hanging application identity",
    )
    .unwrap_err();
    let detail = format!("{error:#}");
    assert!(detail.contains("exceeded the test preparation deadline"));
}

#[test]
fn application_probes_keep_standalone_time_and_output_bounds() {
    let timeout = bounded_application_probe_output(
        Command::new("/bin/sh").args(["-c", "while :; do :; done"]),
        None,
        MAX_BUILD_ID_OUTPUT_BYTES,
        "standalone application identity",
    )
    .unwrap_err();
    assert!(format!("{timeout:#}").contains("exceeded the application probe deadline"));

    let deadline = OperationDeadline::after(MAX_GENERATION_SNAPSHOT_DURATION, "test preparation");
    let oversized = bounded_application_probe_output(
        Command::new("/bin/sh").args(["-c", "printf 12345"]),
        Some(&deadline),
        4,
        "noisy application identity",
    )
    .unwrap_err();
    assert!(format!("{oversized:#}").contains("output limit"));
}

#[test]
fn build_identity_processes_have_time_and_output_bounds() {
    let timeout = bounded_command_output(
        Command::new("/bin/sh").args(["-c", "while :; do :; done"]),
        Duration::from_millis(25),
        64,
        "hanging test command",
    )
    .unwrap_err();
    assert!(format!("{timeout:#}").contains("timed out"));

    let oversized = bounded_command_output(
        Command::new("/bin/sh").args(["-c", "printf 12345"]),
        Duration::from_secs(1),
        4,
        "noisy test command",
    )
    .unwrap_err();
    assert!(format!("{oversized:#}").contains("output limit"));
}

#[test]
fn stopping_a_desktop_process_group_kills_descendants_after_its_leader_exits() {
    let mut child = Command::new("/bin/sh")
        .args(["-c", "/usr/bin/sleep infinity & printf '%s\\n' \"$!\""])
        .stdout(Stdio::piped())
        .process_group(0)
        .spawn()
        .unwrap();
    let process_group = child.id();
    let mut output = io::BufReader::new(child.stdout.take().unwrap());
    let mut descendant = String::new();
    output.read_line(&mut descendant).unwrap();
    let descendant = descendant.trim().parse::<u32>().unwrap();
    drop(output);

    let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(10));
    // The leader's end, observed without reaping it.
    let _ = seeddesk_wait::Process::of_child(&child)
        .unwrap()
        .wait(&|| seeddesk_test_seal::hang_guard::remaining(deadline));
    if child.try_wait().unwrap().is_none() {
        terminate_child_process_group(child, "desktop process-group test");
        panic!("desktop process-group leader did not exit");
    }
    assert_eq!(
        unsafe { libc::getpgid(i32::try_from(descendant).unwrap()) },
        i32::try_from(process_group).unwrap()
    );
    assert!(process_is_live(descendant));
    assert!(
        !process_ancestry(descendant).contains(&process_group),
        "the exited leader must no longer be an ancestor of its orphaned helper"
    );
    assert!(
        process_belongs_to_launch(descendant, process_group),
        "the inherited kernel group must retain launch attribution after reparenting"
    );

    let helper = seeddesk_wait::Process::pin(descendant)
        .unwrap()
        .expect("the orphaned helper still runs");
    stop_child_process_group(
        child,
        process_group,
        Duration::from_millis(50),
        "desktop process-group test",
    );
    let deadline = seeddesk_test_seal::hang_guard::deadline(Duration::from_secs(10));
    assert!(helper
        .wait(&|| seeddesk_test_seal::hang_guard::remaining(deadline))
        .unwrap());
    assert!(!process_is_live(descendant));
}

#[test]
fn an_x_window_can_name_only_a_process_in_its_authenticated_launch() {
    let launch = std::process::id();
    assert_eq!(
        authenticated_x11_window_pid(Some(launch), launch),
        launch,
        "the launch itself is an authenticated claim"
    );
    assert_eq!(
        authenticated_x11_window_pid(None, launch),
        launch,
        "a missing X property falls back to the broker's launch"
    );
    assert_eq!(
        authenticated_x11_window_pid(Some(1), launch),
        launch,
        "a client-owned property cannot point Task Manager at an unrelated process"
    );
}

#[test]
fn a_reparented_service_keeps_the_launch_identity_of_its_live_group_leader() {
    let lineage = ProcessLaunchLineage {
        // The activated service has detached from both the launcher and
        // the daemon which started it.
        ancestry: vec![71, 1],
        process_group: Some(53),
        // Its group leader is the still-live daemon beneath launch 29.
        process_group_ancestry: vec![53, 29, 1],
    };
    assert!(
        lineage.belongs_to(29),
        "a detached bus service lost the authenticated launch of its live group leader"
    );
    assert!(
        !lineage.belongs_to(31),
        "a child process group was attributed to an unrelated launch"
    );
}

#[test]
fn retired_application_directories_wait_for_live_child_leases() {
    let root = tempfile::tempdir().unwrap();
    let current = root.path().join("current");
    let leased = root.path().join("leased");
    let unused = root.path().join("unused");
    for directory in [&current, &leased, &unused] {
        fs::create_dir(directory).unwrap();
    }
    let mut retired = vec![current.clone(), leased.clone(), unused.clone()];
    cleanup_retired_application_directories(
        &mut retired,
        &current,
        &BTreeSet::from([leased.clone()]),
    );
    assert!(current.is_dir());
    assert!(leased.is_dir());
    assert!(!unused.exists());

    cleanup_retired_application_directories(&mut retired, &current, &BTreeSet::new());
    assert!(current.is_dir());
    assert!(!leased.exists());
    assert_eq!(retired, vec![current]);
}

#[test]
fn generation_x_resources_are_one_line_each_in_each_private_servers_device_pixels() {
    use crate::desktop_protocol::DesktopXResource;
    let resources = BTreeMap::from([
        (
            "Xcursor.size".into(),
            DesktopXResource::DeviceScaledInteger(24),
        ),
        (
            "Xcursor.theme".into(),
            DesktopXResource::String("Example".into()),
        ),
        ("Xft.antialias".into(), DesktopXResource::Integer(1)),
    ]);
    for scale in [1, 2, 3] {
        assert_eq!(
            resolved_x_resources(scale, &resources),
            format!(
                "Xcursor.size:\t{}\nXcursor.theme:\tExample\nXft.antialias:\t1\n",
                24 * scale
            )
        );
    }
    assert_eq!(resolved_x_resources(2, &BTreeMap::new()), "");
}

#[test]
fn generation_x_settings_combine_text_scale_with_each_private_servers_device_scale() {
    use crate::desktop_protocol::DesktopXSetting;
    let settings = BTreeMap::from([
        (
            "Gtk/FontName".into(),
            DesktopXSetting::String("DejaVu Serif 10".into()),
        ),
        ("Gdk/UnscaledDPI".into(), DesktopXSetting::Integer(128_000)),
        (
            "Xft/DPI".into(),
            DesktopXSetting::DeviceScaledInteger(128_000),
        ),
    ]);
    for scale in [1, 2, 3] {
        let resolved = resolved_x_settings(scale, &settings);
        assert!(
            matches!(resolved["Gdk/WindowScalingFactor"], XSettingValue::Integer(value) if value == scale as i32)
        );
        assert!(matches!(
            resolved["Gdk/UnscaledDPI"],
            XSettingValue::Integer(128_000)
        ));
        assert!(
            matches!(resolved["Xft/DPI"], XSettingValue::Integer(value) if value == 128_000 * scale as i32)
        );
        assert!(
            matches!(&resolved["Gtk/FontName"], XSettingValue::String(value) if value == "DejaVu Serif 10")
        );
    }
}
